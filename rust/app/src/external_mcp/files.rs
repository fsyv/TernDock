use std::sync::Arc;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::{PermissionMode, Scope};
use crate::{app_lock::AppLock, ssh::sftp};

pub(super) async fn sftp_transfer(
    app: &AppHandle,
    scope: &Arc<Scope>,
    tool: &str,
    arguments: &Value,
) -> Result<Value, String> {
    if scope.permission_mode() == PermissionMode::Observer {
        return Err("SFTP transfers are unavailable in Observer mode".into());
    }
    let id = arguments["sessionId"]
        .as_str()
        .ok_or("sessionId is required")?
        .to_owned();
    let selected = ssh_target(scope, &id)?;
    let target = sftp::scoped_transport(app, "main", &id)?;
    let revision = scope.privacy_revision();
    let restored = scope.restore(app, json!({
        "localPath":arguments["localPath"].as_str(),"remotePath":arguments["remotePath"].as_str(),
    })).await?;
    let host_key = selected["hostId"]
        .as_str()
        .filter(|host| !host.is_empty())
        .unwrap_or(&id);
    let request = plan_sftp_transfer(tool, &restored, &id, host_key)?;
    let reviewed =
        json!({"sessionId":id,"localPath":request.local_path,"remotePath":request.remote_path});
    let mut approval_target = selected.clone();
    approval_target["hostId"] = json!("");
    let expected_scope = Arc::clone(scope);
    let verify = move || {
        if !expected_scope
            .active
            .load(std::sync::atomic::Ordering::Acquire)
            || revision != expected_scope.privacy_revision()
            || selected != ssh_target(&expected_scope, &id)?
        {
            return Err("The approved SFTP transfer scope changed".into());
        }
        Ok(())
    };
    verify()?;
    scope
        .approvals
        .confirm(app, tool, &reviewed, approval_target)
        .await?;
    verify()?;
    let response = sftp::agent_transfer::copy(app, target, request, verify).await?;
    scope.redact(app, response).await
}

pub(crate) fn plan_sftp_transfer(
    tool: &str,
    args: &Value,
    id: &str,
    host_key: &str,
) -> Result<sftp::agent_transfer::Request, String> {
    let required_path = |key: &str| {
        args[key]
            .as_str()
            .filter(|path| !path.is_empty() && !path.chars().any(char::is_control))
            .ok_or_else(|| format!("A valid {key} is required"))
    };
    let local_path = std::path::absolute(required_path("localPath")?)
        .map_err(|error| error.to_string())?
        .into_os_string()
        .into_string()
        .map_err(|_| "The local path is invalid")?;
    Ok(sftp::agent_transfer::Request {
        session_id: id.into(),
        host_key: host_key.into(),
        local_path,
        remote_path: required_path("remotePath")?.to_owned(),
        upload: tool == "sftp_upload",
    })
}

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

pub(super) async fn sftp_write(
    app: &AppHandle,
    scope: &Scope,
    tool: &str,
    arguments: &Value,
) -> Result<Value, String> {
    if scope.permission_mode() == PermissionMode::Observer {
        return Err("SFTP changes are unavailable in Observer mode".into());
    }
    let revision = scope.privacy_revision();
    let id = arguments["sessionId"]
        .as_str()
        .ok_or("sessionId is required")?;
    let selected = ssh_target(scope, id)?;
    let transport = sftp::scoped_transport(app, "main", id)?;
    let params = scope
        .restore(
            app,
            json!({
                "path":arguments["path"].as_str(), "content":arguments["content"].as_str(),
                "oldPath":arguments["oldPath"].as_str(), "newPath":arguments["newPath"].as_str(),
                "mode":arguments["mode"].as_str(),
            }),
        )
        .await?;
    let (operation, mut response) = plan_sftp_mutation(tool, &params)?;
    let mut approval = response.clone();
    approval["sessionId"] = json!(id);
    if let sftp::Operation::WriteText { content, .. } = &operation {
        approval["content"] = json!(content);
    }
    let authorize = || {
        if !scope.active.load(std::sync::atomic::Ordering::Acquire)
            || revision != scope.privacy_revision()
            || selected != ssh_target(scope, id)?
        {
            return Err("The approved SFTP scope or its permissions changed".into());
        }
        Ok(())
    };
    authorize()?;
    let mut approval_target = selected.clone();
    approval_target["hostId"] = json!("");
    scope
        .approvals
        .confirm(app, tool, &approval, approval_target)
        .await?;
    authorize()?;
    if !transport.matches(&sftp::scoped_transport(app, "main", id)?) {
        return Err("The approved SFTP connection changed".into());
    }
    sftp::scoped_mutate(app, "main", id, &transport, operation, authorize).await?;
    response["ok"] = json!(true);
    scope.redact(app, response).await
}

pub(crate) fn plan_sftp_mutation(
    tool: &str,
    params: &Value,
) -> Result<(sftp::Operation, Value), String> {
    let path = |key: &str| {
        params[key]
            .as_str()
            .filter(|path| {
                !path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control)
            })
            .map(str::to_owned)
            .ok_or("A valid remote path is required")
    };
    use sftp::Operation;
    Ok(match tool {
        "sftp_write_file" => {
            let path = path("path")?;
            let content = params["content"]
                .as_str()
                .filter(|text| text.len() <= 1024 * 1024)
                .ok_or("Text content up to 1 MiB is required")?
                .to_owned();
            (
                Operation::WriteText {
                    path: path.clone(),
                    content,
                },
                json!({"path":path}),
            )
        }
        "sftp_mkdir" | "sftp_delete" => {
            let path = path("path")?;
            let operation = if tool == "sftp_mkdir" {
                Operation::Mkdir { path: path.clone() }
            } else {
                Operation::Delete {
                    path: path.clone(),
                    expected_type: None,
                }
            };
            (operation, json!({"path":path}))
        }
        "sftp_rename" => {
            let old_path = path("oldPath")?;
            let new_path = path("newPath")?;
            let response = json!({"oldPath":old_path,"newPath":new_path});
            (Operation::Rename { old_path, new_path }, response)
        }
        "sftp_chmod" => {
            let path = path("path")?;
            let mode = params["mode"]
                .as_str()
                .filter(|mode| {
                    (1..=4).contains(&mode.len())
                        && mode.bytes().all(|b| (b'0'..=b'7').contains(&b))
                })
                .ok_or("Octal file permissions are required")?
                .to_owned();
            let response = json!({"path":path,"mode":mode});
            (Operation::Chmod { path, mode }, response)
        }
        _ => return Err("The requested SFTP change is unavailable".into()),
    })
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
