use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::Scope;
use crate::{app_lock::AppLock, ssh::sftp};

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
    let restored = scope
        .restore(app, json!(arguments["path"].as_str()))
        .await?;
    let operation = sftp::ScopedRead::from_tool(
        tool.strip_prefix("sftp_").unwrap_or_default(),
        restored.as_str(),
    )?;
    let target = ssh_target(scope, id)?;
    let mut target_args = json!({"sessionId":id});
    if let Some(path) = operation.path() {
        target_args["path"] = json!(path);
    }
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
    let response = sftp::scoped_read(app, "main", id, operation).await?;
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
    if !session.can_read_sftp() {
        return Err("This session has no active SFTP connection".into());
    }
    Ok(
        json!({"sessionId":session.session_id,"hostId":session.host_id,"label":session.label,"hostname":session.hostname}),
    )
}
