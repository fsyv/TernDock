use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rand::RngExt;
use russh::keys::{Algorithm, PrivateKey, load_secret_key, ssh_key::LineEnding};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::app_lock::AppLock;
use crate::ssh::editor_bridge::{RegisteredTarget, Target};

use super::config_text;
use super::proxy::{self, Discovery, Reply, Request};

struct Paths {
    config: PathBuf,
    executable: PathBuf,
    discovery: PathBuf,
}

impl Paths {
    fn new(app: &AppHandle) -> io::Result<Self> {
        #[cfg(debug_assertions)]
        let config = std::env::var_os("NETCATTY_TEST_SSH_CONFIG_FILE").map(PathBuf::from);
        #[cfg(not(debug_assertions))]
        let config = None;
        let config = config
            .or_else(|| dirs::home_dir().map(|home| home.join(".ssh/config")))
            .ok_or_else(|| io::Error::other("Home directory unavailable"))?;
        let discovery = if let Some(path) =
            std::env::var_os("NETCATTY_SSH_BRIDGE_DISCOVERY_FILE").filter(|path| !path.is_empty())
        {
            PathBuf::from(path)
        } else {
            app.path()
                .app_data_dir()
                .map_err(io::Error::other)?
                .join("ssh-bridge/discovery.json")
        };
        Ok(Self {
            config,
            discovery,
            executable: std::env::current_exe()?,
        })
    }

    fn known_hosts(&self) -> PathBuf {
        self.discovery.with_file_name("known_hosts")
    }

    fn config_block(&self) -> io::Result<String> {
        fn quoted(path: &Path) -> io::Result<String> {
            let path = path
                .to_str()
                .ok_or_else(|| io::Error::other("Invalid OpenSSH configuration path"))?;
            if path.contains(['\r', '\n', '\0', '"']) {
                return Err(io::Error::other("Invalid OpenSSH configuration path"));
            }
            Ok(format!(
                "\"{}\"",
                path.replace('\\', "/").replace('%', "%%")
            ))
        }

        Ok([
            config_text::MARKER_START.to_owned(),
            "Host *.netcatty".into(),
            format!(
                "    ProxyCommand {} {} %h {}",
                quoted(&self.executable)?,
                proxy::ARGUMENT,
                quoted(&self.discovery)?
            ),
            format!("    UserKnownHostsFile {}", quoted(&self.known_hosts())?),
            "    StrictHostKeyChecking yes".into(),
            "    IdentitiesOnly yes".into(),
            "    BatchMode yes".into(),
            config_text::MARKER_END.to_owned(),
        ]
        .join("\n"))
    }

    fn status(&self) -> io::Result<Value> {
        let config = fs::read_to_string(&self.config).unwrap_or_default();
        let marker = config_text::presence(&config);
        let up_to_date = match marker.as_ref() {
            Some(marker) => {
                config_text::first_matching_line(&config[..marker.start]).is_none()
                    && config.replace("\r\n", "\n").contains(&self.config_block()?)
            }
            None => false,
        };
        Ok(json!({
            "installed": marker.is_some(), "upToDate": up_to_date, "configExists": self.config.exists(),
            "sshConfigPath": self.config, "proxyLauncherPath": self.executable,
            "knownHostsPath": self.known_hosts(), "discoveryPath": self.discovery,
        }))
    }

    fn install(&self) -> io::Result<Value> {
        self.host_key()?;
        let current = read_if_exists(&self.config)?;
        let wanted = config_text::upsert(&current, &self.config_block()?);
        if wanted != current {
            write_config(&self.config, wanted.as_bytes())?;
        }
        self.status()
    }

    fn remove(&self) -> io::Result<Value> {
        let current = read_if_exists(&self.config)?;
        let wanted = config_text::remove(&current);
        if wanted != current {
            write_config(&self.config, wanted.as_bytes())?;
        }
        self.status()
    }

    fn host_key(&self) -> io::Result<PrivateKey> {
        let path = self.discovery.with_file_name("host_ed25519_key");
        let key = match load_secret_key(&path, None) {
            Ok(key) if key.algorithm() == Algorithm::Ed25519 => key,
            _ => {
                let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
                    .map_err(io::Error::other)?;
                let pem = key.to_openssh(LineEnding::LF).map_err(io::Error::other)?;
                write_atomic(&path, pem.as_bytes())?;
                key
            }
        };
        let known_hosts = self.known_hosts();
        let expected = format!(
            "*.netcatty {}\n",
            key.public_key().to_openssh().map_err(io::Error::other)?
        );
        if read_if_exists(&known_hosts)? != expected {
            write_atomic(&known_hosts, expected.as_bytes())?;
        }
        Ok(key)
    }
}

fn read_if_exists(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("Missing parent directory"))?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn write_config(path: &Path, content: &[u8]) -> io::Result<()> {
    if !fs::symlink_metadata(path).is_ok_and(|info| info.is_symlink()) {
        return write_atomic(path, content);
    }
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let target = fs::read_link(path)?;
            path.with_file_name(target)
        }
        Err(error) => return Err(error),
    };
    write_atomic(&target, content)
}

type Targets = Arc<Mutex<HashMap<String, RegisteredTarget>>>;

#[derive(Default)]
pub(crate) struct Bridge {
    config: Mutex<()>,
    running: Mutex<Option<Running>>,
}

struct Running {
    discovery: PathBuf,
    token: String,
    targets: Targets,
    stop: CancellationToken,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Ok(bytes) = fs::read(&self.discovery)
            && let Ok(current) = serde_json::from_slice::<Discovery>(&bytes)
            && current.pid == std::process::id()
            && current.token == self.token
        {
            let _ = fs::remove_file(&self.discovery);
        }
    }
}

impl Bridge {
    pub(crate) fn stop(&self) {
        self.running.lock().unwrap().take();
    }

    fn start(&self, app: &AppHandle, paths: &Paths, key: PrivateKey) -> io::Result<Running> {
        let pid = std::process::id();
        let endpoint = format!("{}{pid}-{}", proxy::PIPE_PREFIX, uuid::Uuid::new_v4());
        let pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&endpoint)?;
        let mut token = String::with_capacity(64);
        for byte in rand::rng().random::<[u8; 32]>() {
            use std::fmt::Write;
            let _ = write!(&mut token, "{byte:02x}");
        }
        let discovery = Discovery {
            endpoint,
            token: token.clone(),
            pid,
        };
        write_atomic(&paths.discovery, &serde_json::to_vec(&discovery)?)?;
        let targets: Targets = Default::default();
        let stop = CancellationToken::new();
        let config = Arc::new(russh::server::Config {
            keys: vec![key],
            ..Default::default()
        });
        tauri::async_runtime::spawn(serve(
            app.clone(),
            pipe,
            discovery,
            targets.clone(),
            config,
            stop.clone(),
        ));
        Ok(Running {
            discovery: paths.discovery.clone(),
            token,
            targets,
            stop,
        })
    }

    pub(super) fn register(
        &self,
        window: &WebviewWindow,
        payload: &Value,
    ) -> Result<String, String> {
        let alias = payload["bridgeHost"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !proxy::valid_bridge_host(&alias) {
            return Err(format!("Invalid TernDock SSH bridge host: {alias}"));
        }
        let target: Target = serde_json::from_value(payload.clone()).map_err(message)?;
        let (alias, target) = target
            .register(&alias, window)
            .ok_or("No active SSH connection is available for this host.")?;
        let app = window.app_handle();
        let _config_guard = self.config.lock().map_err(message)?;
        app.state::<AppLock>().require_unlocked()?;
        let paths = Paths::new(app).map_err(message)?;
        let status = paths.status().map_err(message)?;
        if status["upToDate"] != true {
            paths.install().map_err(message)?;
        }
        let mut running = self.running.lock().map_err(message)?;
        if running
            .as_ref()
            .is_some_and(|instance| instance.stop.is_cancelled())
        {
            running.take();
        }
        if running.is_none() {
            let key = paths.host_key().map_err(message)?;
            *running = Some(self.start(app, &paths, key).map_err(message)?);
        }
        let running = running
            .as_ref()
            .ok_or("Could not start TernDock SSH bridge")?;
        let mut targets = running.targets.lock().map_err(message)?;
        targets.insert(alias.clone(), target);
        Ok(alias)
    }
}

async fn serve(
    app: AppHandle,
    mut pipe: NamedPipeServer,
    discovery: Discovery,
    targets: Targets,
    config: Arc<russh::server::Config>,
    stop: CancellationToken,
) {
    loop {
        let new_client =
            tokio::select! { _ = stop.cancelled() => break, result = pipe.connect() => result };
        if new_client.is_err() {
            break;
        }
        let replacement = ServerOptions::new()
            .reject_remote_clients(true)
            .create(&discovery.endpoint);
        let Ok(next) = replacement else { break };
        let connected = std::mem::replace(&mut pipe, next);
        let app = app.clone();
        let token = discovery.token.clone();
        let targets = targets.clone();
        let config = config.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let _ = accept(&app, connected, &token, &targets, config, stop).await;
        });
    }
    stop.cancel();
}

async fn accept(
    app: &AppHandle,
    pipe: NamedPipeServer,
    token: &str,
    targets: &Targets,
    config: Arc<russh::server::Config>,
    stop: CancellationToken,
) -> io::Result<()> {
    let mut pipe = BufReader::new(pipe);
    let request: Request =
        timeout(proxy::HANDSHAKE_TIMEOUT, proxy::read_frame(&mut pipe)).await??;
    let connection = if request.token.as_bytes().ct_eq(token.as_bytes()).into()
        && proxy::valid_bridge_host(&request.host)
        && app.state::<AppLock>().require_unlocked().is_ok()
    {
        targets
            .lock()
            .ok()
            .and_then(|targets| targets.get(&request.host)?.connect(app))
    } else {
        None
    };
    let reply = Reply {
        ok: connection.is_some(),
        error: connection.is_none().then(|| {
            "No authorized active TernDock SSH connection is available for this host".into()
        }),
    };
    let mut frame = serde_json::to_vec(&reply)?;
    frame.push(b'\n');
    timeout(proxy::HANDSHAKE_TIMEOUT, pipe.get_mut().write_all(&frame)).await??;
    if let Some(connection) = connection {
        let running = timeout(
            proxy::HANDSHAKE_TIMEOUT,
            russh::server::run_stream(config, pipe, connection),
        )
        .await?
        .map_err(io::Error::other)?;
        let handle = running.handle();
        tokio::select! {
            _ = running => {},
            _ = stop.cancelled() => { let _ = handle.disconnect(russh::Disconnect::ByApplication, String::new(), "en".into()).await; }
        }
    }
    Ok(())
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

async fn config_command(
    window: WebviewWindow,
    operation: fn(&Paths) -> io::Result<Value>,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    tokio::task::spawn_blocking(move || {
        let bridge = window.state::<Bridge>();
        let _guard = bridge.config.lock().map_err(message)?;
        window.state::<AppLock>().require_unlocked()?;
        operation(&Paths::new(window.app_handle()).map_err(message)?).map_err(message)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
pub(crate) async fn remote_editor_bridge_status(window: WebviewWindow) -> Result<Value, String> {
    config_command(window, Paths::status).await
}

#[tauri::command]
pub(crate) async fn install_remote_editor_bridge(window: WebviewWindow) -> Result<Value, String> {
    config_command(window, Paths::install).await
}

#[tauri::command]
pub(crate) async fn remove_remote_editor_bridge(window: WebviewWindow) -> Result<Value, String> {
    config_command(window, Paths::remove).await
}
