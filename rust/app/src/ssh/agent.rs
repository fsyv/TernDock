pub(super) mod authentication;
#[cfg(windows)]
mod cygwin;
pub(super) mod forwarding;

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use russh::keys::{
    Error,
    agent::{
        AgentIdentity, AgentSessionBinding,
        client::{AgentClient, AgentStream},
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::time::timeout;

pub(super) type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

const PROBE: Duration = Duration::from_millis(1500);
#[cfg(windows)]
const SYSTEM_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Address {
    #[cfg(windows)]
    NamedPipe(PathBuf),
    #[cfg(windows)]
    Pageant,
    #[cfg(windows)]
    Cygwin(PathBuf),
    #[cfg(unix)]
    Unix(PathBuf),
}

impl Address {
    fn parse(text: &str) -> Option<Self> {
        #[cfg(windows)]
        {
            if text.eq_ignore_ascii_case("pageant") {
                return Some(Self::Pageant);
            }
            if text.to_ascii_lowercase().starts_with(r"\\.\pipe\") {
                Some(Self::NamedPipe(text.into()))
            } else {
                (!text.is_empty()).then(|| Self::Cygwin(text.into()))
            }
        }
        #[cfg(unix)]
        {
            (!text.is_empty()).then(|| Self::Unix(text.into()))
        }
    }

    pub(super) async fn open(&self) -> Result<Agent, Error> {
        match self {
            #[cfg(windows)]
            Self::NamedPipe(path) => AgentClient::connect_named_pipe(path)
                .await
                .map(AgentClient::dynamic),
            #[cfg(windows)]
            Self::Pageant => AgentClient::connect_pageant()
                .await
                .map(AgentClient::dynamic),
            #[cfg(windows)]
            Self::Cygwin(path) => Ok(AgentClient::connect(cygwin::connect(path).await?).dynamic()),
            #[cfg(unix)]
            Self::Unix(path) => AgentClient::connect_uds(path)
                .await
                .map(AgentClient::dynamic),
        }
    }

    pub(super) async fn bound(
        &self,
        binding: Option<&AgentSessionBinding>,
        forward: bool,
    ) -> Result<Agent, String> {
        timeout(PROBE, async {
            let mut client = self.open().await.map_err(super::message)?;
            if let Some(binding) = binding {
                match client.bind_session(binding, forward).await {
                    Ok(()) | Err(Error::AgentFailure) => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
            Ok(client)
        })
        .await
        .map_err(|_| "SSH Agent did not respond")?
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CheckRequest {
    identity_agent: Option<String>,
    agent_forwarding: bool,
    hostname: String,
    port: Option<u16>,
    username: String,
}

pub(super) struct Host<'a> {
    pub hostname: &'a str,
    pub port: Option<u16>,
    pub username: &'a str,
}

pub(super) fn expand_path(path: &str, context: &Host<'_>) -> PathBuf {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"%([%CdhijkLlnpru])|\$\{([A-Za-z_][A-Za-z0-9_]*)\}|\$([A-Za-z_][A-Za-z0-9_]*)")
            .unwrap()
    });
    let home = dirs::home_dir().unwrap_or_default();
    let local_hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let local_user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let port = context.port.unwrap_or(22).to_string();
    let expanded = TOKEN.replace_all(path, |capture: &regex::Captures| {
        if let Some(token) = capture.get(1) {
            return match token.as_str() {
                "%" => "%".into(),
                "C" => {
                    let data = format!(
                        "{local_hostname}{}{port}{}",
                        context.hostname, context.username
                    );
                    digest(&SHA1_FOR_LEGACY_USE_ONLY, data.as_bytes())
                        .as_ref()
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect()
                }
                "d" => home.to_string_lossy().into_owned(),
                "h" | "k" | "n" => context.hostname.into(),
                "L" => local_hostname.split('.').next().unwrap_or_default().into(),
                "l" => local_hostname.clone(),
                "p" => port.clone(),
                "r" => context.username.into(),
                "u" => local_user.clone(),
                _ => String::new(),
            };
        }
        capture
            .get(2)
            .or_else(|| capture.get(3))
            .and_then(|name| std::env::var(name.as_str()).ok())
            .unwrap_or_default()
    });
    crate::shell::expand_home(&expanded)
}

pub(super) fn addresses(
    configured: Option<&str>,
    host: &Host<'_>,
    forwarding: bool,
) -> Vec<Address> {
    let configured = configured
        .map(|text| text.trim().trim_matches(['"', '\'']).trim())
        .filter(|text| !text.is_empty());
    if let Some(path) = configured.filter(|path| !forwarding || !path.eq_ignore_ascii_case("none"))
    {
        return if path.eq_ignore_ascii_case("none") {
            Vec::new()
        } else if path == "SSH_AUTH_SOCK" {
            std::env::var(path)
                .ok()
                .as_deref()
                .and_then(Address::parse)
                .into_iter()
                .collect()
        } else {
            Address::parse(expand_path(path, host).to_string_lossy().as_ref())
                .into_iter()
                .collect()
        };
    }
    #[cfg(windows)]
    {
        vec![Address::NamedPipe(SYSTEM_PIPE.into())]
    }
    #[cfg(unix)]
    {
        let sockets: Vec<_> = std::env::var("SSH_AUTH_SOCK")
            .ok()
            .as_deref()
            .and_then(Address::parse)
            .into_iter()
            .collect();
        #[cfg(target_os = "macos")]
        let sockets = {
            let mut sockets = sockets;
            if let Some(socket) = std::env::var("SSH_AUTH_SOCKET")
                .ok()
                .as_deref()
                .and_then(Address::parse)
            {
                if !sockets.contains(&socket) {
                    sockets.push(socket);
                }
            }
            if let Some(home) = dirs::home_dir() {
                sockets.push(Address::Unix(home.join(".bitwarden-ssh-agent.sock")));
                sockets.push(Address::Unix(home.join(
                    "Library/Containers/com.bitwarden.desktop/Data/.bitwarden-ssh-agent.sock",
                )));
            }
            sockets
        };
        sockets
    }
}

pub(super) async fn connect_agent(
    addresses: &[Address],
    binding: Option<&AgentSessionBinding>,
    forward: bool,
) -> Option<(Address, Agent, Vec<AgentIdentity>)> {
    let mut empty = None;
    for address in addresses {
        let Ok(mut client) = address.bound(binding, forward).await else {
            continue;
        };
        let Ok(Ok(identities)) = timeout(PROBE, client.request_identities()).await else {
            continue;
        };
        if !identities.is_empty() {
            return Some((address.clone(), client, identities));
        }
        if empty.is_none() {
            empty = Some((address.clone(), client, identities));
        }
    }
    empty
}

#[tauri::command]
pub async fn check_ssh_agent(window: WebviewWindow, options: Option<CheckRequest>) -> Value {
    if let Err(error) = window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
    {
        return json!({ "running": false, "startupType": null, "error": error });
    }
    let options = options.unwrap_or_default();
    let host = Host {
        hostname: &options.hostname,
        port: options.port,
        username: &options.username,
    };
    let addresses = addresses(
        options.identity_agent.as_deref(),
        &host,
        options.agent_forwarding,
    );
    let running = connect_agent(&addresses, None, false).await.is_some();
    json!({
        "running": running,
        "startupType": if running { "running" } else { "stopped" },
        "error": (!running).then_some("SSH Agent socket not connectable"),
    })
}

#[tauri::command]
pub async fn get_default_keys(window: WebviewWindow) -> Result<Vec<Value>, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    Ok(super::auth::keys::default_paths()
        .await
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy();
            Some(json!({ "name": name, "path": path }))
        })
        .collect())
}
