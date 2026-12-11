use std::time::Duration;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tokio::time::timeout;

use super::Scope;
use crate::{app_lock::AppLock, ssh::sftp};

const FILE_OPERATION_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) async fn sftp_read(
    app: &AppHandle,
    scope: &Scope,
    tool: &str,
    arguments: &Value,
) -> Result<Value, String> {
    let privacy_revision = scope.privacy_revision();
    let id = arguments["sessionId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or("sessionId is required")?;
    let listing = tool == "sftp_list";
    let input_path = arguments["path"]
        .as_str()
        .or_else(|| listing.then_some("."));
    let restored = scope.restore(app, json!(input_path)).await?;
    let path = restored
        .as_str()
        .filter(|path| !path.is_empty() && path.len() <= 4096 && !path.contains('\0'))
        .ok_or("A valid remote path is required")?;
    let target = ssh_target(scope, id)?;
    let target_args = json!({"sessionId":id,"path":path});
    if scope.permission_mode().needs_approval_for_reads() {
        scope
            .approvals
            .confirm(app, tool, &target_args, target.clone())
            .await?;
    }
    if privacy_revision != scope.privacy_revision() || target != ssh_target(scope, id)? {
        return Err("The External MCP session or its privacy settings changed".into());
    }
    app.state::<AppLock>().require_unlocked()?;
    let value = timeout(
        FILE_OPERATION_TIMEOUT,
        sftp::external_read(app, id, path, listing),
    )
    .await
    .map_err(|_| "The SFTP operation timed out")??;
    let response = if listing {
        json!({"ok":true,"entries":value})
    } else {
        json!({"ok":true,"path":path,"content":value})
    };
    let result = scope.redact(app, response).await?;
    if target != ssh_target(scope, id)? {
        return Err("The SFTP session changed during the request".into());
    }
    Ok(result)
}

fn ssh_target(scope: &Scope, id: &str) -> Result<Value, String> {
    let sessions = scope.sessions.lock().unwrap();
    let session = sessions
        .iter()
        .find(|session| session.session_id == id)
        .ok_or("SFTP session is outside the external MCP scope")?;
    if !session.connected || !matches!(session.protocol.as_str(), "ssh" | "sftp" | "mosh" | "et") {
        return Err("This session has no active SFTP connection".into());
    }
    Ok(
        json!({"sessionId":session.session_id,"hostId":session.host_id,"label":session.label,"hostname":session.hostname}),
    )
}
