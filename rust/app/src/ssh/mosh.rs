mod command;

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use portable_pty::{CommandBuilder, PtySize};
use regex::Regex;
use russh::{Channel, ChannelMsg, client};
use serde::Deserialize;
use tauri::{Manager, WebviewWindow, ipc::Channel as RendererChannel};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    RemoteInput, SshOptions, TerminalEvent, Transport, agent, authenticate, message,
    register_terminal,
};
use crate::terminal::{self, StartedPty};

const LOCALES: &[&str] = &[
    "LANG",
    "LANGUAGE",
    "LC_CTYPE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_MESSAGES",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
    "LC_ALL",
];
const VIEWPORT_RESET: &str = "\x1b[2J\x1b[H";
const PRIMARY_SCREEN_RESET: &str = "\x1b[?1l\x1b[0m\x1b[?25h\
    \x1b[?1003l\x1b[?1002l\x1b[?1001l\x1b[?1000l\x1b[?1015l\x1b[?1006l\x1b[?1005l";
const MAX_HANDSHAKE: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoshOptions {
    mosh_server_path: Option<String>,
    charset: Option<String>,
    #[serde(flatten)]
    ssh: SshOptions,
}

struct Connect {
    address: Option<IpAddr>,
    port: u16,
    key: Zeroizing<String>,
}

fn locale(charset: Option<&str>) -> &str {
    charset
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .filter(|name| !name.eq_ignore_ascii_case("utf8") && !name.eq_ignore_ascii_case("utf-8"))
        .unwrap_or("en_US.UTF-8")
}

fn remote_command(path: Option<&str>, env: &HashMap<String, String>, locale: &str) -> String {
    let mut server = command::server_command(path);
    let mut have_locale = false;
    for &name in LOCALES {
        if let Some(value) = env.get(name).cloned().or_else(|| std::env::var(name).ok()) {
            server.push_str(" -l ");
            server.push_str(&command::quote(&format!("{name}={value}")));
            have_locale = true;
        }
    }
    if !have_locale {
        server.push_str(" -l ");
        server.push_str(&command::quote(&format!("LANG={locale}")));
    }
    let script = format!(
        "if [ -n \"$SSH_CONNECTION\" ]; then set -- $SSH_CONNECTION; \
        printf '\\nMOSH IP %s\\n' \"$3\"; fi; exec {server}"
    );
    format!("sh -c {}", command::quote(&script))
}

fn parse_handshake(bytes: &[u8], end_of_stream: bool) -> Option<Connect> {
    static ESCAPES: OnceLock<Regex> = OnceLock::new();
    let ansi = ESCAPES.get_or_init(|| {
        Regex::new(
            r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[PX^_][^\x1b]*\x1b\\|.)",
        )
        .expect("valid terminal escape pattern")
    });
    let bytes = if end_of_stream {
        bytes
    } else {
        &bytes[..=bytes.iter().rposition(|&byte| byte == b'\n')?]
    };
    let raw = String::from_utf8_lossy(bytes);
    let cleaned = ansi.replace_all(&raw, "");
    let mut address = None;
    for line in cleaned.lines() {
        let mut tokens = line.split_ascii_whitespace();
        match (tokens.next(), tokens.next()) {
            (Some("MOSH"), Some("IP")) => {
                if let Some(ip) = tokens.next().and_then(|value| value.parse::<IpAddr>().ok())
                    && !ip.is_unspecified()
                    && !ip.is_multicast()
                {
                    address = Some(ip);
                }
            }
            (Some("MOSH"), Some("CONNECT")) => {
                let Some(port) = tokens
                    .next()
                    .and_then(|value| value.parse::<u16>().ok())
                    .filter(|port| *port > 0)
                else {
                    continue;
                };
                let Some(key) = tokens.next() else { continue };
                let decoded = match key.len() {
                    22 => STANDARD_NO_PAD.decode(key).ok(),
                    24 => STANDARD.decode(key).ok(),
                    _ => None,
                };
                let Some(decoded) = decoded.map(Zeroizing::new) else {
                    continue;
                };
                if decoded.len() == 16 {
                    return Some(Connect {
                        address,
                        port,
                        key: Zeroizing::new(key.into()),
                    });
                }
            }
            _ => {}
        }
    }
    None
}

async fn handshake(
    transport: &Transport,
    command: String,
    size: PtySize,
) -> Result<
    (
        Connect,
        Channel<client::Msg>,
        Option<agent::forwarding::Lease>,
    ),
    String,
> {
    let mut channel = transport
        .connection
        .channel_open_session()
        .await
        .map_err(message)?;
    let forwarding = transport
        .forwarding
        .request(&mut channel, transport.connection.agent_session_binding())
        .await;
    channel
        .request_pty(
            false,
            "xterm-256color",
            size.cols.into(),
            size.rows.into(),
            0,
            0,
            &[],
        )
        .await
        .map_err(message)?;
    channel.exec(true, command).await.map_err(message)?;
    let mut transcript = Zeroizing::new(Vec::new());
    let mut status = None;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                if transcript.len() + data.len() > MAX_HANDSHAKE {
                    return Err("The remote Mosh handshake exceeded 64 KiB".into());
                }
                transcript.extend_from_slice(&data);
                if data.contains(&b'\n')
                    && let Some(connect) = parse_handshake(&transcript, false)
                {
                    return Ok((connect, channel, forwarding));
                }
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
            Some(ChannelMsg::Failure) => {
                return Err("The SSH server rejected the Mosh command".into());
            }
            Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    if let Some(connect) = parse_handshake(&transcript, true) {
        return Ok((connect, channel, forwarding));
    }
    match status {
        Some(127) => Err("The remote mosh-server executable was not found".into()),
        Some(code) => Err(format!(
            "Remote mosh-server did not report a connection (exit code {code})"
        )),
        None => Err("Remote mosh-server did not report a connection".into()),
    }
}

fn bundled_client(window: &WebviewWindow) -> Result<PathBuf, String> {
    let (platform, architecture) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("win32-x64", "mosh-client.exe"),
        ("linux", "x86_64") => ("linux-x64", "mosh-client"),
        ("linux", "aarch64") => ("linux-arm64", "mosh-client"),
        ("macos", _) => ("darwin-universal", "mosh-client"),
        _ => return Err("Mosh client is unavailable for this architecture".into()),
    };
    if let Ok(directory) = window.path().resource_dir() {
        let directory = directory.join("mosh");
        for path in [
            directory.join(architecture),
            directory.join(platform).join(architecture),
        ] {
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    if cfg!(debug_assertions) {
        let local = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/mosh")
            .join(platform)
            .join(architecture);
        if local.is_file() {
            return Ok(local);
        }
    }
    Err(
        "Bundled mosh-client was not found. Run npm run fetch:mosh:dev for a development build."
            .into(),
    )
}

fn client_command(
    client: PathBuf,
    host: &str,
    connect: Connect,
    env: HashMap<String, String>,
    locale: &str,
) -> CommandBuilder {
    let mut command = CommandBuilder::new(client);
    let address = connect
        .address
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| host.into());
    command.args([&address, &connect.port.to_string()]);
    if let Some(home) = dirs::home_dir() {
        command.cwd(home);
    }
    command.env("LANG", locale);
    for (name, value) in env {
        command.env(name, value);
    }
    command.env("TERM", "xterm-256color");
    command.env("MOSH_KEY", connect.key.as_str());
    command.env("MOSH_NO_TERM_INIT", "1");
    command.env_remove("MOSH_FALLBACK_HOST");
    if address != host {
        command.env("MOSH_FALLBACK_HOST", host);
    }
    command
}

#[tauri::command]
pub async fn start_mosh(
    window: WebviewWindow,
    options: MoshOptions,
    output: RendererChannel<TerminalEvent>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let mut ssh = options.ssh;
    if ssh.session_id.is_empty() {
        ssh.session_id = Uuid::new_v4().to_string();
    }
    if ssh.username.trim().is_empty() {
        ssh.username = "root".into();
    }
    ssh.validate()?;
    let client = bundled_client(&window)?;
    let dimensions = terminal::size(ssh.cols.unwrap_or(80), ssh.rows.unwrap_or(24))?;
    let host = ssh.hostname.trim().to_owned();
    let lang = locale(options.charset.as_deref());
    let env = std::mem::take(&mut ssh.env);
    let script = remote_command(options.mosh_server_path.as_deref(), &env, lang);
    let (registration, mut writes, mut closing) =
        register_terminal(&window, &ssh, output.clone(), "start_mosh")?;
    let session = Arc::clone(&registration.session);
    let id = registration.id.clone();
    let (transport, (connect, channel, forwarding)) = tokio::select! {
        ready = async {
            let transport = authenticate(window.clone(), ssh, output, "terminal").await?;
            let result = timeout(Duration::from_secs(30), handshake(&transport, script, dimensions))
                .await.map_err(|_| "Remote Mosh startup timed out")??;
            Ok::<_, String>((transport, result))
        } => ready?,
        _ = closing.wait_for(|stop| *stop) => return Err("Mosh connection cancelled".into()),
    };
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let command = client_command(client, &host, connect, env, lang);
    let owner = window.label().to_owned();
    let epoch = session.epoch;
    let flow = Arc::clone(&session.output);
    let launched = tauri::async_runtime::spawn_blocking(move || {
        StartedPty::spawn(command, dimensions, &owner, epoch, flow)
    })
    .await
    .map_err(message)??;
    let _ = session.transport.set(transport);
    let client = Arc::clone(&launched.session);
    let (finished, mut exited) = oneshot::channel();
    let cancelled = *closing.borrow();
    if cancelled {
        client.request_close();
    } else {
        let _ = session.output.event(TerminalEvent::MoshReady {
            session_id: id.clone(),
            boot_epoch: epoch,
        });
    }
    launched.run(
        window.app_handle(),
        id.clone(),
        Some(VIEWPORT_RESET),
        Some(PRIMARY_SCREEN_RESET),
        move || {
            drop(registration);
            let _ = finished.send(());
        },
    );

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
        let stop = tokio::select! {
            _ = &mut exited => false,
            _ = closing.wait_for(|stop| *stop) => true,
            _ = input => true,
        };
        if stop {
            client.request_close();
            let _ = exited.await;
        }
        session.stop.send_replace(true);
        drop(forwarding);
        let _ = timeout(Duration::from_secs(1), channel.close()).await;
    });
    if cancelled {
        Err("Mosh connection cancelled".into())
    } else {
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_waits_for_a_complete_marker_and_uses_the_reported_address() {
        let line = b"login notice\r\nMOSH IP 2001:db8::42\r\nMOSH CON\x1b[?25hNECT 60007 AAAAAAAAAAAAAAAAAAAAAA==\r\n";
        for partial in 0..line.len() {
            assert!(parse_handshake(&line[..partial], false).is_none());
        }
        let connect = parse_handshake(line, false).unwrap();
        assert_eq!(connect.port, 60007);
        assert_eq!(connect.address.unwrap().to_string(), "2001:db8::42");
        assert_eq!(connect.key.as_str(), "AAAAAAAAAAAAAAAAAAAAAA==");
        assert!(parse_handshake(b"MOSH CONNECT 65536 AAAAAAAAAAAAAAAAAAAAAA\n", false).is_none());
        assert!(parse_handshake(b"MOSH CONNECT 60007 invalid-key\n", false).is_none());
    }
}
