use std::{future::pending, time::Duration};

use serde::{Deserialize, Serialize};
use tauri::{Manager, WebviewWindow, ipc::Channel};

use super::{SshOptions, TerminalEvent, exec, route};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeyExport {
    #[serde(flatten)]
    connection: SshOptions,
    command: String,
    timeout: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct CommandOutput {
    stdout: String,
    stderr: String,
    code: u32,
}

#[tauri::command]
pub(crate) async fn export_ssh_key(
    window: WebviewWindow,
    options: KeyExport,
    output: Channel<TerminalEvent>,
) -> Result<CommandOutput, String> {
    let lock = window.state::<crate::app_lock::AppLock>();
    lock.require_unlocked()?;
    if !options.connection.session_id.starts_with("export-key:") || options.command.is_empty() {
        return Err("A Keychain export session and command are required".into());
    }
    options.connection.validate()?;
    let transport =
        route::authenticate(window.clone(), options.connection, output, "external").await?;
    let _disconnect = transport.abort.clone().drop_guard();
    lock.require_unlocked()?;
    let timeout = Duration::from_millis(options.timeout.filter(|time| *time > 0).unwrap_or(10_000));
    let output = exec::run_system_command(
        &transport,
        options.command,
        timeout,
        1024 * 1024,
        None,
        pending(),
    )
    .await?
    .ok_or("The SSH export was interrupted")?;
    Ok(CommandOutput {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.code.unwrap_or(u32::from(!output.stderr.is_empty())),
    })
}
