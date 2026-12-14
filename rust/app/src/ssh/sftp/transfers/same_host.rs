use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, WebviewWindow};

use super::{Control, Duration, Endpoint, TRANSFER_EVENT, Transfer, Transfers, clock_ms};
use crate::ssh::exec;
use crate::ssh::sftp::{
    SftpConnection, SftpSessions, filename_encoding, missing, path_bytes,
    release_sftp_transfer_session, retain_sftp_transfer_session,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyRequest {
    sftp_id: String,
    source_path: String,
    target_path: String,
    encoding: Option<String>,
    transfer_id: Option<String>,
}

#[tauri::command]
pub async fn same_host_copy_directory(
    window: WebviewWindow,
    request: CopyRequest,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let no_copy = json!({"success": false});
    let id = request.transfer_id.as_deref().filter(|id| !id.is_empty());
    let transfers = window.state::<Transfers>();
    let control = if let Some(id) = id {
        transfers.start_auxiliary(window.label(), id, 0)?
    } else {
        std::sync::Arc::new(Control::new(false, false, 0, 0))
    };
    let result = async {
        if control.snapshot().phase.stopped() {
            return None;
        }
        let sessions = window.state::<SftpSessions>();
        let Ok(connection) = sessions.get(window.label(), &request.sftp_id) else {
            return Some(no_copy);
        };
        let lease = format!("directory-copy:{}", uuid::Uuid::new_v4());
        if !retain_sftp_transfer_session(window.clone(), request.sftp_id.clone(), lease.clone())
            .is_ok_and(|result| result["success"] == true)
        {
            return Some(no_copy);
        }
        let result = copy(&window, &request, &connection, &control).await;
        drop(connection);
        let _ = release_sftp_transfer_session(window.clone(), request.sftp_id.clone(), lease).await;
        result.map(|success| json!({"success": success}))
    }
    .await;
    if let Some(id) = id {
        if result.is_none() {
            let _ = window.app_handle().emit(
                TRANSFER_EVENT,
                json!({"type": "cancelled", "transferId": id, "endedAt": clock_ms()}),
            );
        }
        transfers.finish_auxiliary(window.label(), id, &control);
    }
    Ok(result.unwrap_or_else(|| json!({"success": false, "cancelled": true})))
}

async fn copy(
    window: &WebviewWindow,
    request: &CopyRequest,
    connection: &SftpConnection,
    control: &Control,
) -> Option<bool> {
    let Ok(sftp) = connection.sftp() else {
        return Some(false);
    };
    if connection.ssh.single_channel
        || filename_encoding(request.encoding.as_deref())
            .map_or(true, |encoding| encoding.use_gb18030(&connection.gb18030))
        || exec::validate_path(&request.source_path).is_err()
        || exec::validate_path(&request.target_path).is_err()
    {
        return Some(false);
    }
    let target_stat = tokio::select! {
        biased;
        _ = control.stopped() => return None,
        result = sftp.symlink_metadata(path_bytes(&request.target_path, false)) => result,
    };
    if !target_stat.is_err_and(|error| missing(&error)) {
        return Some(false);
    }

    let source = exec::quote_path(
        &format!("{}/.", request.source_path.trim_end_matches('/')),
        false,
    );
    // Use the same remote path as the SFTP lstat above. Backslashes are
    // literal characters on the POSIX hosts that support this fast path.
    let target_path = request.target_path.trim_end_matches('/');
    if target_path.is_empty() {
        return Some(false);
    }
    let parent =
        target_path.rsplit_once('/').map_or(
            ".",
            |(parent, _)| if parent.is_empty() { "/" } else { parent },
        );
    let parent = exec::quote_path(parent, false);
    let target = exec::quote_path(target_path, false);
    let command = format!(
        "command -v cp >/dev/null 2>&1 && mkdir -p -- {parent} && mkdir -- {target} && cp -ra -- {source} {target}/"
    );
    let id = request.transfer_id.as_deref();
    if let Some(id) = id {
        let transfer = Transfer {
            transfer_id: id.into(),
            source_type: Endpoint::Sftp,
            target_type: Endpoint::Sftp,
            source_path: request.source_path.clone(),
            target_path: request.target_path.clone(),
            is_directory: true,
            ..Default::default()
        };
        let _ = window
            .app_handle()
            .emit(TRANSFER_EVENT, transfer.event("started", control));
    }
    let outcome = exec::run_cancellable(
        &connection.ssh,
        command,
        Duration::from_secs(30 * 60),
        false,
        async {
            control.stopped().await;
        },
    )
    .await;
    match outcome {
        Ok(Some(_)) => {
            if let Some(id) = id {
                let _ = window.app_handle().emit(
                    TRANSFER_EVENT,
                    json!({"type": "completed", "transferId": id, "endedAt": clock_ms()}),
                );
            }
            Some(true)
        }
        Ok(None) => None,
        Err(_) => Some(false),
    }
}
