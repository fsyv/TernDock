use std::{sync::atomic::Ordering, time::Duration};

use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::time::timeout;

use super::{
    ScopedTransport, SftpSessions, close_sftp, scoped_connection, scoped_transport, transfers,
};

pub(crate) struct Request {
    pub(crate) session_id: String,
    pub(crate) host_key: String,
    pub(crate) local_path: String,
    pub(crate) remote_path: String,
    pub(crate) upload: bool,
}

pub(crate) async fn copy(
    app: &AppHandle,
    target: ScopedTransport,
    request: Request,
    still_authorized: impl Fn() -> Result<(), String> + Send + Sync + 'static,
) -> Result<Value, String> {
    let window = app
        .get_webview_window(&target.owner)
        .ok_or("The SFTP window is unavailable")?;
    let opening = window.state::<SftpSessions>().opening(window.label());
    let id = format!("mcp-transfer-{}", uuid::Uuid::new_v4());
    let mut cancel = CancelWhenDropped {
        window: window.clone(),
        id: id.clone(),
        finished: false,
    };
    let app = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let verify = || {
            still_authorized()?;
            if !target.matches(&scoped_transport(&app, &target.owner, &request.session_id)?) {
                return Err("The approved SFTP connection changed".into());
            }
            Ok(())
        };
        verify()?;
        let connection = tokio::select! {
            biased;
            _ = opening.cancelled() => return Err("The SFTP window was closed".into()),
            result = timeout(Duration::from_secs(20), scoped_connection(&target)) => {
                result.map_err(|_| "The SFTP transfer connection timed out")??
            }
        };
        let sftp_id = uuid::Uuid::new_v4().to_string();
        let transfer = transfers::Transfer::agent_copy(
            id,
            sftp_id.clone(),
            &request,
            connection.gb18030.load(Ordering::Acquire),
        );
        window
            .state::<SftpSessions>()
            .insert(&opening, sftp_id.clone(), connection)?;
        let result = transfers::start_transfer_authorized(window.clone(), transfer, verify).await;
        let _ = close_sftp(window, sftp_id).await;
        let mut result = result?;
        result["ok"] = serde_json::json!(result.get("error").is_none());
        Ok(result)
    });
    let result = task.await.map_err(|error| error.to_string())?;
    cancel.finished = true;
    result
}

struct CancelWhenDropped {
    window: WebviewWindow,
    id: String,
    finished: bool,
}

impl Drop for CancelWhenDropped {
    fn drop(&mut self) {
        if !self.finished {
            transfers::cancel_transfer(self.window.clone(), &self.id);
        }
    }
}
