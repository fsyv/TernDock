use std::{collections::HashMap, path::PathBuf, sync::Mutex};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tempfile::TempDir;
use uuid::Uuid;

use super::{Config, display};
use crate::{
    app_lock::AppLock,
    ssh::port_forward::{start_port_forward, stop_port_forward},
    terminal::TerminalEvent,
};

const LOOPBACK: &str = "127.0.0.1";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    #[serde(flatten)]
    connection: Config,
    domain: Option<String>,
    label: Option<String>,
    rdp_content: Option<String>,
    alternate_shell: Option<String>,
    shell_working_dir: Option<String>,
    audio_enabled: Option<bool>,
    clipboard_sync: Option<bool>,
}

#[derive(Default)]
struct Resources {
    closed: bool,
    files: Vec<TempDir>,
    tunnels: HashMap<String, String>,
    #[cfg(windows)]
    credentials: HashMap<Uuid, netcatty_windows_credentials::SessionCredential>,
}

#[derive(Default)]
pub struct SystemClients(Mutex<Resources>);

impl SystemClients {
    pub fn close(&self) {
        let mut resources = self.0.lock().unwrap();
        resources.closed = true;
        resources.tunnels.clear();
        #[cfg(windows)]
        resources.credentials.clear();
        resources.files.clear();
    }

    fn keep_file(&self, temp: TempDir) -> Result<(), String> {
        let mut resources = self.0.lock().map_err(display)?;
        if resources.closed {
            return Err("Netcatty is closing".into());
        }
        resources.files.push(temp);
        Ok(())
    }

    fn keep_tunnel(&self, owner: &str, id: &str) -> Result<(), String> {
        let mut resources = self.0.lock().map_err(display)?;
        if resources.closed {
            return Err("Netcatty is closing".into());
        }
        resources.tunnels.insert(id.into(), owner.into());
        Ok(())
    }

    #[cfg(windows)]
    fn create_credential(
        &self,
        id: Uuid,
        address: &Address,
        options: &Options,
        content: &str,
    ) -> bool {
        let Some(password) = options
            .connection
            .password
            .as_deref()
            .filter(|password| !password.is_empty())
        else {
            return false;
        };
        let target = if address.port == 3389 {
            format!("TERMSRV/{}", address.host)
        } else {
            format!("TERMSRV/{}", address.endpoint())
        };
        let username = credential_username(
            configured_or_file(options.connection.username.as_deref(), content, "username"),
            configured_or_file(options.domain.as_deref(), content, "domain"),
        );
        let mut resources = self.0.lock().unwrap();
        if resources.closed {
            return false;
        }
        let credential = netcatty_windows_credentials::SessionCredential::try_create(
            &target,
            &username,
            password,
            &id.to_string(),
        );
        if let Ok(Some(credential)) = credential {
            resources.credentials.insert(id, credential);
            return true;
        }
        false
    }

    #[cfg(windows)]
    fn release_credential(&self, id: Uuid) {
        let mut resources = self.0.lock().unwrap();
        if resources
            .credentials
            .get(&id)
            .is_some_and(|credential| credential.remove().is_ok())
        {
            resources.credentials.remove(&id);
        }
    }
}

struct Address {
    host: String,
    port: u16,
}

impl Address {
    fn new(host: &str, port: u16) -> Result<Self, String> {
        let host = host.trim();
        if host.is_empty()
            || host
                .chars()
                .any(|char| char.is_control() || char.is_whitespace())
            || host.contains(['/', '\\', '#', '?', '@'])
        {
            return Err("Invalid remote desktop hostname".into());
        }
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        url::Host::parse(&host).map_err(|_| "Invalid remote desktop hostname")?;
        Ok(Self { host, port })
    }

    fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn vnc_url(&self, username: Option<&str>) -> Result<String, String> {
        let mut url = url::Url::parse(&format!("vnc://{}", self.endpoint())).map_err(display)?;
        if let Some(username) = username.map(str::trim).filter(|name| !name.is_empty()) {
            url.set_username(username)
                .map_err(|()| "Invalid VNC username")?;
        }
        Ok(url.into())
    }
}

fn one_line(text: &str) -> String {
    text.trim().replace(['\r', '\n', '\0'], "")
}

fn default_rdp_content(options: &Options, address: &Address) -> String {
    let audio = if options.audio_enabled == Some(false) {
        2
    } else {
        0
    };
    let clipboard = u8::from(options.clipboard_sync != Some(false));
    let mut lines = vec![
        format!("full address:s:{}", address.endpoint()),
        "prompt for credentials:i:1".into(),
        "use redirection server name:i:1".into(),
        format!("audiomode:i:{audio}"),
        format!("redirectclipboard:i:{clipboard}"),
        "screen mode id:i:2".into(),
        "smart sizing:i:1".into(),
        "dynamic resolution:i:1".into(),
    ];
    for (field, value) in [
        ("username", &options.connection.username),
        ("domain", &options.domain),
        ("loadbalanceinfo", &options.connection.load_balance_info),
        ("alternate shell", &options.alternate_shell),
        ("shell working directory", &options.shell_working_dir),
    ] {
        if let Some(value) = value
            .as_deref()
            .map(one_line)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("{field}:s:{value}"));
        }
    }
    lines.join("\r\n") + "\r\n"
}

fn value_for<'a>(line: &'a str, property: &str) -> Option<&'a str> {
    let line = line.trim_start_matches('\u{feff}');
    line.get(..property.len())
        .filter(|name| name.eq_ignore_ascii_case(property))?;
    line.get(property.len()..)
}

fn replace_rdp_property(content: &str, property: &str, value: &str, prepend: bool) -> String {
    let mut found = false;
    let mut output = String::with_capacity(content.len() + property.len() + value.len() + 2);
    for line in content.split_inclusive('\n') {
        if value_for(line, property).is_some() {
            found = true;
            if line.starts_with('\u{feff}') {
                output.push('\u{feff}');
            }
            output.push_str(property);
            output.push_str(value);
            if line.ends_with("\r\n") {
                output.push_str("\r\n");
            } else if line.ends_with('\n') {
                output.push('\n');
            }
        } else {
            output.push_str(line);
        }
    }
    if found {
        return output;
    }
    if prepend {
        if let Some(content) = content.strip_prefix('\u{feff}') {
            return format!("\u{feff}{property}{value}\r\n{content}");
        }
        return format!("{property}{value}\r\n{content}");
    }
    if !output.ends_with('\n') && !output.is_empty() {
        output.push_str("\r\n");
    }
    output.push_str(property);
    output.push_str(value);
    output.push_str("\r\n");
    output
}

#[cfg(any(windows, test))]
fn configured_or_file<'a>(configured: Option<&'a str>, content: &'a str, name: &str) -> &'a str {
    configured
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            content
                .lines()
                .find_map(|line| value_for(line, &format!("{name}:s:")))
                .unwrap_or_default()
                .trim()
        })
}

#[cfg(any(windows, test))]
fn credential_username(username: &str, domain: &str) -> String {
    let username = one_line(username);
    let domain = one_line(domain);
    let (parsed_domain, user) = username.split_once('\\').unwrap_or(("", &username));
    let user = user.trim();
    let domain = if domain.is_empty() {
        parsed_domain.trim()
    } else {
        &domain
    };
    if domain.is_empty() || user.is_empty() {
        user.to_owned()
    } else {
        format!("{domain}\\{user}")
    }
}

fn safe_rdp_name(label: Option<&str>, host: &str) -> String {
    let mut name = String::new();
    let mut replaced = false;
    for character in label
        .filter(|label| !label.is_empty())
        .unwrap_or(host)
        .chars()
    {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            name.push(character);
            replaced = false;
        } else if !replaced {
            name.push('_');
            replaced = true;
        }
        if name.len() >= 64 {
            break;
        }
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if name.is_empty()
        || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        })
    {
        name.insert_str(0, "remote-");
    }
    format!("{name}.rdp")
}

async fn launch_default(
    target: impl AsRef<std::ffi::OsStr> + Send + 'static,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || open::that_detached(target))
        .await
        .map_err(display)?
        .map_err(display)
}

#[cfg(windows)]
fn launch_mstsc(path: &std::path::Path) -> std::io::Result<tokio::process::Child> {
    use std::process::Stdio;
    let exe = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)
        .map_or_else(
            || PathBuf::from("mstsc.exe"),
            |root| root.join("System32").join("mstsc.exe"),
        );
    tokio::process::Command::new(exe)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

async fn launch_rdp(
    window: &WebviewWindow,
    options: &Options,
    address: &Address,
    tunnel: bool,
) -> Result<PathBuf, String> {
    let mut content = options
        .rdp_content
        .as_deref()
        .filter(|content| !content.trim().is_empty())
        .map_or_else(|| default_rdp_content(options, address), str::to_owned);
    if tunnel {
        content = replace_rdp_property(&content, "full address:s:", &address.endpoint(), true);
    }
    let directory = tempfile::Builder::new()
        .prefix("netcatty-rdp-")
        .tempdir()
        .map_err(display)?;
    let path = directory.path().join(safe_rdp_name(
        options.label.as_deref(),
        &options.connection.hostname,
    ));
    let state = window.state::<SystemClients>();
    state.keep_file(directory)?;
    #[cfg(windows)]
    {
        let id = Uuid::new_v4();
        if state.create_credential(id, address, options, &content) {
            let auto_login =
                replace_rdp_property(&content, "prompt for credentials:i:", "0", false);
            if let Err(error) = tokio::fs::write(&path, auto_login).await {
                state.release_credential(id);
                return Err(display(error));
            }
            if let Ok(mut child) = launch_mstsc(&path) {
                let window = window.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = child.wait().await;
                    window.state::<SystemClients>().release_credential(id);
                });
                return Ok(path);
            }
            state.release_credential(id);
        }
        content = replace_rdp_property(&content, "prompt for credentials:i:", "1", false);
    }
    tokio::fs::write(&path, content).await.map_err(display)?;
    launch_default(path.clone()).await?;
    Ok(path)
}

async fn open_client(
    window: &WebviewWindow,
    mut options: Options,
    output: Channel<TerminalEvent>,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    options.connection.protocol.make_ascii_lowercase();
    let config = &options.connection;
    let protocol = config.protocol.as_str();
    if !matches!(protocol, "rdp" | "vnc") {
        return Err(format!(
            "Unsupported protocol for system client: {protocol}"
        ));
    }
    let port = config.port();
    let mut address = Address::new(&config.hostname, port)?;
    let id = format!("rd-sys-{}", Uuid::new_v4());
    let state = window.state::<SystemClients>();
    let tunnel = if let Some(forward) =
        config
            .route
            .system_forward(id.clone(), config.hostname.trim(), port)?
    {
        state.keep_tunnel(window.label(), &id)?;
        let result = start_port_forward(window.clone(), forward, output).await;
        let local = result["localPort"]
            .as_u64()
            .and_then(|port| u16::try_from(port).ok());
        if let Some(local) = local.filter(|_| result["success"].as_bool() == Some(true)) {
            address = Address {
                host: LOOPBACK.into(),
                port: local,
            };
            Some(id)
        } else {
            state.0.lock().unwrap().tunnels.remove(&id);
            return Err(result["error"]
                .as_str()
                .unwrap_or("Failed to start SSH tunnel for system client")
                .to_owned());
        }
    } else {
        None
    };
    let launched = async {
        if protocol == "rdp" {
            let path = launch_rdp(window, &options, &address, tunnel.is_some()).await?;
            return Ok(json!({ "ok": true, "filePath": path, "tunnelId": tunnel }));
        }
        let url = address.vnc_url(config.username.as_deref())?;
        launch_default(url.clone()).await?;
        Ok(json!({ "ok": true, "url": url, "tunnelId": tunnel }))
    }
    .await;
    if launched.is_err()
        && let Some(id) = tunnel
    {
        state.0.lock().unwrap().tunnels.remove(&id);
        let _ = stop_port_forward(window.clone(), id).await;
    }
    launched
}

#[tauri::command]
pub async fn open_system_remote_desktop(
    window: WebviewWindow,
    config: Options,
    output: Channel<TerminalEvent>,
) -> Value {
    open_client(&window, config, output)
        .await
        .unwrap_or_else(|error| {
            json!({
                "ok": false, "error": error,
            })
        })
}

#[tauri::command]
pub async fn stop_system_remote_desktop_tunnel(window: WebviewWindow, tunnel_id: String) -> Value {
    let state = window.state::<SystemClients>();
    {
        let mut resources = state.0.lock().unwrap();
        if resources
            .tunnels
            .get(&tunnel_id)
            .is_none_or(|owner| owner != window.label())
        {
            return json!({ "ok": false });
        }
        resources.tunnels.remove(&tunnel_id);
    }
    stop_port_forward(window, tunnel_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_client_rdp_file_and_vnc_uri_follow_the_original_format() {
        let options: Options = serde_json::from_value(json!({
            "protocol": "rdp", "host": "2001:db8::1", "username": "  alice  ", "domain": "LAB",
            "password": "not-for-the-file", "audioEnabled": false, "clipboardSync": false,
            "loadBalanceInfo": "Cookie: mstshash=test", "alternateShell": "app",
            "shellWorkingDir": "C:/tools", "jumpHosts": [{"hostname": "jump.example.com", "username": "jump-user"}],
        })).unwrap();
        let address =
            Address::new(&options.connection.hostname, options.connection.port()).unwrap();
        let expected = [
            "full address:s:[2001:db8::1]:3389",
            "prompt for credentials:i:1",
            "use redirection server name:i:1",
            "audiomode:i:2",
            "redirectclipboard:i:0",
            "screen mode id:i:2",
            "smart sizing:i:1",
            "dynamic resolution:i:1",
            "username:s:alice",
            "domain:s:LAB",
            "loadbalanceinfo:s:Cookie: mstshash=test",
            "alternate shell:s:app",
            "shell working directory:s:C:/tools",
            "",
        ]
        .join("\r\n");
        assert_eq!(default_rdp_content(&options, &address), expected);
        assert!(
            options
                .connection
                .route
                .system_forward("test".into(), &address.host, 3389)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            address.vnc_url(Some("a@b:x/test")).unwrap(),
            "vnc://a%40b%3Ax%2Ftest@[2001:db8::1]:3389"
        );
        assert!(Address::new("server@other", 3389).is_err());
    }

    #[test]
    fn system_client_rewrites_imported_file_routing_and_credential_policy() {
        let source = "\u{feff}Full Address:s:old:3389\r\nusername:s:OLD\\user\r\nremoteapplicationmode:i:1\r\nfull address:s:other:3389\r\nPrompt for credentials:i:1\r\n";
        let tunneled = replace_rdp_property(source, "full address:s:", "127.0.0.1:5555", true);
        let login = replace_rdp_property(&tunneled, "prompt for credentials:i:", "0", false);
        assert_eq!(
            login.matches("full address:s:127.0.0.1:5555\r\n").count(),
            2
        );
        assert!(login.contains("remoteapplicationmode:i:1\r\n"));
        assert!(login.ends_with("prompt for credentials:i:0\r\n"));
        let username = configured_or_file(None, &login, "username");
        assert_eq!(credential_username(username, "ACTUAL"), "ACTUAL\\user");
        assert_eq!(safe_rdp_name(Some("test / test"), "test"), "test_test.rdp");
    }

    #[cfg(windows)]
    #[test]
    fn system_client_keeps_an_existing_credential_and_removes_its_own_lease() {
        use netcatty_windows_credentials::SessionCredential;

        let id = Uuid::new_v4();
        let target = format!("TERMSRV/netcatty-{id}.invalid");
        let original =
            SessionCredential::try_create(&target, "Fixture\\user", "original", "initial")
                .unwrap()
                .unwrap();
        assert!(
            SessionCredential::try_create(&target, "Fixture\\user", "replacement", "second")
                .unwrap()
                .is_none()
        );
        drop(original);
        let replacement =
            SessionCredential::try_create(&target, "Fixture\\user", "replacement", "third")
                .unwrap()
                .unwrap();
        replacement.remove().unwrap();
        let next = SessionCredential::try_create(&target, "Fixture\\user", "next", "fourth")
            .unwrap()
            .unwrap();
        drop(replacement);
        assert!(
            SessionCredential::try_create(&target, "Fixture\\user", "another", "fifth")
                .unwrap()
                .is_none()
        );
        drop(next);
    }
}
