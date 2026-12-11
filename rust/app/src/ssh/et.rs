use std::io::{self, Write};
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use portable_pty::CommandBuilder;
use ring::rand::{SecureRandom, SystemRandom};
use russh::ChannelMsg;
use serde::Deserialize;
use tauri::{Manager, WebviewWindow, ipc::Channel as RendererChannel};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    RemoteInput, SshConnection, SshOptions, agent, authenticate, exec, message, proxy,
    register_terminal,
};
use crate::terminal::{self, StartedPty, TerminalEvent};

mod arguments;
use arguments::{DEFAULT_PORT, endpoint_arguments};

const DESTINATION_REPLY: &str = "NETCATTY_ET_DESTINATION_REPLY";
const JUMP_REPLY: &str = "NETCATTY_ET_JUMP_REPLY";
const MARKER: &str = "IDPASSKEY:";
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EtOptions {
    #[serde(flatten)]
    ssh: SshOptions,
    et_port: Option<u16>,
}

struct Jump {
    host: String,
    username: String,
    port: u16,
}

fn port(value: Option<u16>) -> u16 {
    value.filter(|value| *value != 0).unwrap_or(DEFAULT_PORT)
}

fn et_host(host: &str) -> Result<String, String> {
    let host = host.trim();
    if host.is_empty()
        || host.starts_with('-')
        || host.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        || host.contains(['@', '/', '\\'])
    {
        return Err("Invalid Eternal Terminal hostname".into());
    }
    if host.parse::<Ipv6Addr>().is_ok() {
        return Ok(format!("[{host}]"));
    }
    Ok(host.into())
}

fn username(value: &str) -> Result<String, String> {
    let mut value = value.trim().to_owned();
    if value.is_empty() {
        let variable = if cfg!(windows) { "USERNAME" } else { "USER" };
        value = std::env::var(variable).unwrap_or_else(|_| "root".into());
    }
    if value.starts_with('-')
        || value.contains('@')
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err("Invalid Eternal Terminal username".into());
    }
    Ok(value)
}

fn bundled_client(window: &WebviewWindow) -> Result<PathBuf, String> {
    let (target, executable) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("win32-x64", "et.exe"),
        ("linux", "x86_64") => ("linux-x64", "et"),
        ("linux", "aarch64") => ("linux-arm64", "et"),
        ("macos", _) => ("darwin-universal", "et"),
        _ => return Err("Eternal Terminal is unavailable for this architecture".into()),
    };
    if let Ok(directory) = window.path().resource_dir() {
        let resources = directory.join("et");
        for path in [
            resources.join(executable),
            resources.join(target).join(executable),
        ] {
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    if cfg!(debug_assertions) {
        let local = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/et")
            .join(target)
            .join(executable);
        if local.is_file() {
            return local.canonicalize().map_err(message);
        }
    }
    Err("Bundled et was not found. Run npm run fetch:et:dev for a development build.".into())
}

fn credentials() -> Result<Zeroizing<String>, String> {
    let mut bytes = Zeroizing::new([0; 23]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .map_err(|_| "Could not generate Eternal Terminal session credentials")?;
    let key = Zeroizing::new(
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
    );
    Ok(Zeroizing::new(format!("XXX{}/{}", &key[..13], &key[14..])))
}

fn credential_line(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        let value = line.strip_prefix(MARKER)?.trim_end();
        let (id, key) = value.split_once('/')?;
        let valid = |text: &str| text.bytes().all(|byte| byte.is_ascii_alphanumeric());
        (id.len() == 16 && key.len() == 32 && valid(id) && valid(key)).then_some(value)
    })
}

fn bootstrap_command(credential: &str, target: Option<(&str, u16)>) -> Zeroizing<String> {
    let mut command = Zeroizing::new(format!(
        "printf '%s\\n' {} | etterminal --verbose=0",
        exec::quote_path(&format!("{credential}_xterm-256color"), false)
    ));
    if let Some((host, port)) = target {
        command.push_str(&format!(
            " --jump --dsthost={} --dstport={port}",
            exec::quote_path(host, false)
        ));
    }
    command
}

async fn bootstrap(
    ssh: &SshConnection,
    credential: &str,
    target: Option<(&str, u16)>,
) -> Result<Zeroizing<String>, String> {
    let output = timeout(BOOTSTRAP_TIMEOUT, async {
        let mut channel = ssh.channel_open_session().await.map_err(message)?;
        channel
            .exec(true, bootstrap_command(credential, target).as_bytes())
            .await
            .map_err(message)?;
        let mut output = Zeroizing::new(Vec::new());
        while let Some(event) = channel.wait().await {
            match event {
                ChannelMsg::Data { data } => exec::capture(&mut output, &data),
                ChannelMsg::ExitStatus { exit_status: 127 } => {
                    return Err("The remote etterminal executable was not found".to_owned());
                }
                ChannelMsg::Failure => {
                    return Err("The SSH server refused Eternal Terminal startup".into());
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok(output)
    })
    .await
    .map_err(|_| "Remote Eternal Terminal startup timed out")??;
    let output = String::from_utf8_lossy(&output);
    credential_line(&output)
        .map(|value| Zeroizing::new(value.into()))
        .ok_or_else(|| "The remote etterminal did not report a session".into())
}

const fn helper_name() -> &'static str {
    if cfg!(windows) { "ssh.exe" } else { "ssh" }
}

fn install_helper(path: &Path) -> io::Result<()> {
    let executable = std::env::current_exe()?;
    if std::fs::hard_link(&executable, path).is_err() {
        std::fs::copy(executable, path)?;
    }
    Ok(())
}

fn helper_directory() -> io::Result<tempfile::TempDir> {
    let mut directory = tempfile::Builder::new();
    directory.prefix("netcatty-et-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        directory.permissions(std::fs::Permissions::from_mode(0o700));
    }
    directory.tempdir()
}

async fn forwarding_socket(ssh: &SshOptions) -> Option<PathBuf> {
    let routes = agent::forwarding::requested(ssh);
    let (address, _, _) = agent::connect_agent(&routes, None, false).await?;
    match address {
        #[cfg(unix)]
        agent::Address::Unix(path) => Some(path),
        #[cfg(windows)]
        agent::Address::NamedPipe(path) => Some(path),
        #[cfg(windows)]
        _ => None,
    }
}

// The bundled ET client expects to obtain a credential from a short-lived
// `ssh` subprocess. SSH ran in Rust already, so the helper only returns the
// resulting ID and key. It never evaluates the subprocess arguments.
pub(crate) fn bootstrap_helper() -> Option<i32> {
    if std::env::current_exe().ok()?.file_name()? != helper_name()
        || std::env::var_os(DESTINATION_REPLY).is_none()
    {
        return None;
    }
    let key = if std::env::args_os()
        .any(|arg| arg == "--jump" || arg.to_string_lossy().contains(" --jump --dsthost="))
    {
        JUMP_REPLY
    } else {
        DESTINATION_REPLY
    };
    let Ok(reply) = std::env::var(key).map(Zeroizing::new) else {
        return Some(1);
    };
    Some(
        if writeln!(io::stdout().lock(), "{MARKER}{}", reply.as_str()).is_ok() {
            0
        } else {
            1
        },
    )
}

#[tauri::command]
pub async fn start_et(
    window: WebviewWindow,
    options: EtOptions,
    output: RendererChannel<TerminalEvent>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let mut ssh = options.ssh;
    if ssh.session_id.is_empty() {
        ssh.session_id = Uuid::new_v4().to_string();
    }
    ssh.username = username(&ssh.username)?;
    ssh.validate()?;
    let host = et_host(&ssh.hostname)?;
    let user_host = format!("{}@{host}", ssh.username);
    let destination_port = port(options.et_port);
    let dimensions = terminal::size(ssh.cols.unwrap_or(80), ssh.rows.unwrap_or(24))?;
    if ssh.jump_hosts.len() > 1 {
        return Err("EternalTerminal currently supports at most one jump host in TernDock.".into());
    }
    let jump = ssh
        .jump_hosts
        .first()
        .map(|hop| {
            Ok::<_, String>(Jump {
                host: et_host(hop["hostname"].as_str().unwrap_or_default())?,
                username: username(hop["username"].as_str().unwrap_or_default())?,
                port: port(
                    hop["etPort"]
                        .as_u64()
                        .and_then(|value| u16::try_from(value).ok()),
                ),
            })
        })
        .transpose()?;
    if let Some(jump) = &jump {
        ssh.jump_hosts[0]["username"] = serde_json::Value::String(jump.username.clone());
    }
    let client = bundled_client(&window)?;
    let env = std::mem::take(&mut ssh.env);
    let (registration, mut writes, mut closing) =
        register_terminal(&window, &ssh, output.clone(), "start_et")?;
    let session = Arc::clone(&registration.session);
    let id = registration.id.clone();
    let (transport, destination, jump_reply, agent_socket) = tokio::select! {
        ready = async {
            let agent_socket = forwarding_socket(&ssh).await;
            let transport = authenticate(window.clone(), ssh, output, "terminal").await?;
            let destination = bootstrap(&transport.connection, &credentials()?, None).await?;
            let jump_reply = match transport._jump_connections.first() {
                Some(ssh) => Some(bootstrap(ssh, &destination, Some((proxy::unbracket(&host), destination_port))).await?),
                None => None,
            };
            Ok::<_, String>((transport, destination, jump_reply, agent_socket))
        } => ready?,
        _ = closing.wait_for(|stop| *stop) => return Err("Eternal Terminal connection cancelled".into()),
    };
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let _ = session.transport.set(transport);
    let owner = window.label().to_owned();
    let epoch = session.epoch;
    let flow = Arc::clone(&session.output);
    let (terminal, helper_dir) = tauri::async_runtime::spawn_blocking(move || {
        let helper_dir = helper_directory().map_err(message)?;
        install_helper(&helper_dir.path().join(helper_name())).map_err(message)?;
        let mut command = CommandBuilder::new(client);
        for (name, value) in env {
            command.env(name, value);
        }
        let path = command.get_env("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(helper_dir.path().to_owned()).chain(std::env::split_paths(path)),
        )
        .map_err(message)?;
        command.env("PATH", path);
        command.env("TERM", "xterm-256color");
        command.env("ET_NO_TELEMETRY", "1");
        command.env(DESTINATION_REPLY, destination.as_str());
        command.env_remove(JUMP_REPLY);
        if let Some(jump_reply) = jump_reply {
            command.env(JUMP_REPLY, jump_reply.as_str());
        }
        if let Some(socket) = agent_socket {
            command.args(["-f", "--ssh-socket"]);
            command.arg(socket);
        }
        let jump = jump.map(|jump| {
            let host = format!("{}@{}", jump.username, proxy::unbracket(&jump.host));
            (host, jump.port)
        });
        command.args(endpoint_arguments(user_host, destination_port, jump));
        command.cwd(helper_dir.path());
        let terminal = StartedPty::spawn(command, dimensions, &owner, epoch, flow)?;
        Ok::<_, String>((terminal, helper_dir))
    })
    .await
    .map_err(message)??;

    let client = Arc::clone(&terminal.session);
    let (finished, mut exited) = oneshot::channel();
    terminal.run(window.app_handle(), id.clone(), None, None, move || {
        drop(helper_dir);
        drop(registration);
        let _ = finished.send(());
    });
    tauri::async_runtime::spawn(async move {
        let input = async {
            while let Some(input) = writes.recv().await {
                let result = match input {
                    RemoteInput::Write(bytes) => client.write(bytes).await,
                    RemoteInput::Resize(cols, rows) => match terminal::size(cols, rows) {
                        Ok(dimensions) => client.resize(dimensions).await,
                        Err(error) => Err(error),
                    },
                };
                if result.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            _ = &mut exited => (),
            _ = closing.wait_for(|stop| *stop) => client.request_close(),
            _ = input => client.request_close(),
        }
        session.stop.send_replace(true);
    });
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_complete_credentials_only_on_their_own_line() {
        let credential = credentials().unwrap();
        let line = format!("Welcome\r\n{MARKER}{}\r\n", credential.as_str());
        assert_eq!(credential_line(&line), Some(credential.as_str()));
        let joined = format!("debug: {line}").replace("Welcome\r\n", "");
        assert!(credential_line(&joined).is_none());
        assert!(credential_line(&line.replace('/', " ")).is_none());
        assert!(credential_line(&line.replace('/', "//")).is_none());
    }
}
