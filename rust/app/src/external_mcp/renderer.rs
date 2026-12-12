use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::{CHAT_ID, PermissionMode, Scope};
use crate::app_lock::AppLock;
use crate::ssh::port_forward::PortForwards;
use crate::terminal::flow;
use crate::terminal_popup::handoff::renderer_request;

#[cfg(windows)]
pub(super) async fn terminal_execute(
    app: &AppHandle,
    scope: &Scope,
    args: &Value,
) -> Result<Value, String> {
    use crate::ai_capabilities::commands::{external, format_external_result};
    let id = args["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("sessionId is required")?;
    let revision = scope.privacy_revision();
    let selected = scope.command_target(app, revision, id)?;
    let command = args["command"].as_str().ok_or("command is required")?;
    let restored = scope.restore(app, json!(command)).await?;
    let command = restored.as_str().ok_or("Invalid terminal command")?;
    let windows = app.webview_windows();
    let owns_shell = |label: &str| {
        flow::for_session(app, label, id)
            .is_some_and(|flow| flow.destination_label() == label && !flow.closed())
    };
    let window = windows
        .get("main")
        .filter(|_| owns_shell("main"))
        .or_else(|| {
            windows
                .iter()
                .find(|(label, _)| label.starts_with("session-window-") && owns_shell(label))
                .map(|(_, window)| window)
        })
        .ok_or("The selected terminal is unavailable")?;
    let current = || -> Result<(), String> {
        if scope
            .command_target(app, revision, id)?
            .same_command_target(&selected)
        {
            Ok(())
        } else {
            Err("The terminal changed during command review".into())
        }
    };
    current()?;
    let result = external(window, scope, revision, id, command)
        .await
        .unwrap_or_else(|error| json!({"ok":false,"error":error}));
    current()?;
    let result = scope.redact(app, result).await?;
    current()?;
    format_external_result(app, result)
}

pub(super) async fn terminal_context(
    app: &AppHandle,
    scope: &Scope,
    arguments: &Value,
) -> Result<Value, String> {
    let id = {
        let sessions = scope.sessions.lock().unwrap();
        let selected = if let Some(id) = arguments["sessionId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            sessions.iter().find(|session| session.session_id == id)
        } else if sessions.len() == 1 {
            sessions.first()
        } else {
            return Err(
                "sessionId is required when the scope does not contain exactly one terminal."
                    .into(),
            );
        };
        let selected = selected.ok_or("Terminal session is outside the external MCP scope.")?;
        if matches!(selected.protocol.as_str(), "vnc" | "rdp" | "sunshine") {
            return Err("Graphical sessions do not support terminal_read_context.".into());
        }
        selected.session_id.clone()
    };
    let result = read_terminal(app, "main", &id, arguments, false).await?;
    let result = scope.redact(app, result).await?;
    let still_scoped = scope.sessions.lock().unwrap().iter().any(|session| {
        session.session_id == id && !matches!(session.protocol.as_str(), "vnc" | "rdp" | "sunshine")
    });
    if !still_scoped {
        return Err("Terminal session changed while its context was being read.".into());
    }
    Ok(result)
}

pub(crate) async fn read_terminal(
    app: &AppHandle,
    origin: &str,
    id: &str,
    arguments: &Value,
    include_readiness_context: bool,
) -> Result<Value, String> {
    let mut flow = flow::for_session(app, origin, id).or_else(|| {
        app.state::<crate::terminal_popup::TerminalPopups>()
            .attach_flow(origin, id)
    });
    if flow.is_none() && origin == "main" {
        flow = app
            .webview_windows()
            .keys()
            .filter(|label| label.starts_with("session-window-"))
            .find_map(|label| flow::for_session(app, label, id));
    }
    let owner = flow
        .as_ref()
        .map_or_else(|| origin.into(), |flow| flow.destination_label());
    let result = renderer_request(
        app,
        &owner,
        "terminal.readContext",
        json!({
            "sessionId": id,
            "range": arguments["range"].as_str(),
            "startLine": arguments["startLine"].as_f64(),
            "maxLines": arguments["maxLines"].as_f64(),
            "includeReadinessContext": include_readiness_context,
        }),
    )
    .await?;
    if flow.is_some_and(|flow| !flow.accepts(&owner)) {
        return Err("Terminal session changed while its context was being read.".into());
    }
    Ok(result)
}

pub(super) async fn vault_hosts(
    app: &AppHandle,
    scope: &Scope,
    arguments: &Value,
) -> Result<Value, String> {
    let filters = scope
        .restore(
            app,
            json!({
                "query": arguments["query"].as_str(),
                "group": arguments["group"].as_str(),
            }),
        )
        .await?;
    let mut result = renderer_request(app, "main", "host.list", filters).await?;
    if let Some(hosts) = result["hosts"].as_array_mut() {
        const KEYS: &[&str] = &[
            "id",
            "label",
            "hostname",
            "port",
            "username",
            "protocol",
            "group",
            "tags",
            "os",
            "createdAt",
            "connectScriptIds",
            "loginScriptId",
        ];
        for host in hosts {
            if let Some(fields) = host.as_object_mut() {
                fields.retain(|key, _| KEYS.contains(&key.as_str()));
            }
        }
    }
    scope.redact(app, result).await
}

pub(super) async fn host_open(
    app: &AppHandle,
    scope: &Scope,
    arguments: &Value,
) -> Result<Value, String> {
    let revision = scope.privacy_revision();
    let mode = scope.permission_mode();
    if mode == PermissionMode::Observer {
        return Err("Opening a saved host is unavailable in Observer mode".into());
    }
    let params = host_open_params(arguments, CHAT_ID)?;
    let selected = saved_terminal_host(app, "main", &params["hostId"]).await?;
    if mode == PermissionMode::Confirm {
        let target = json!({"hostId":"","sessionId":"","label":selected["label"],"hostname":selected["hostname"]});
        scope
            .approvals
            .confirm(app, "host_open", &params, target)
            .await?;
        if saved_terminal_host(app, "main", &params["hostId"]).await? != selected {
            return Err("The saved host changed while approval was pending".into());
        }
    }
    if scope.privacy_revision() != revision {
        return Err("External MCP settings changed during the request".into());
    }
    app.state::<AppLock>().require_unlocked()?;
    let result = renderer_request(app, "main", "host.open", params).await?;
    scope.redact(app, result).await
}

pub(crate) fn host_open_params(arguments: &Value, chat: &str) -> Result<Value, String> {
    let id = arguments["hostId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or("A saved host ID is required")?;
    let mut params = json!({"hostId": id, "chatSessionId": chat});
    if let Some(workspace) = arguments.get("workspaceId") {
        let workspace = workspace
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty() && value.len() <= 256)
            .ok_or("workspaceId must be a workspace ID or current")?;
        params["workspaceId"] = json!(workspace);
    }
    if let Some(new_tab) = arguments.get("newTab") {
        params["newTab"] = match new_tab {
            Value::Bool(_) => new_tab.clone(),
            Value::String(value) if matches!(value.as_str(), "true" | "false") => new_tab.clone(),
            _ => return Err("newTab must be true or false".into()),
        };
    }
    Ok(params)
}

pub(crate) async fn saved_terminal_host(
    app: &AppHandle,
    owner: &str,
    id: &Value,
) -> Result<Value, String> {
    let selected = renderer_request(app, owner, "host.get", json!({"hostId":id})).await?;
    if selected["ok"] != true || !selected["host"].is_object() {
        return Err("Saved host is unavailable".into());
    }
    let host = &selected["host"];
    if matches!(host["protocol"].as_str(), Some("rdp" | "vnc" | "sunshine")) {
        return Err("Graphical hosts require the remote desktop interface".into());
    }
    Ok(host.clone())
}

pub(super) async fn session_close(
    app: &AppHandle,
    scope: &Scope,
    arguments: &Value,
) -> Result<Value, String> {
    let revision = scope.privacy_revision();
    let mode = scope.permission_mode();
    if mode == PermissionMode::Observer {
        return Err("Closing a terminal is unavailable in Observer mode".into());
    }
    let id = arguments["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("sessionId is required")?;
    let target = || {
        scope.sessions.lock().unwrap().iter().find(|session| session.session_id == id)
            .map(|session| json!({"sessionId":id,"hostId":"","label":session.label,"hostname":session.hostname}))
            .ok_or_else(|| "Terminal session is outside the external MCP scope".to_owned())
    };
    let selected = target()?;
    let params = json!({"sessionId":id});
    if mode == PermissionMode::Confirm {
        scope
            .approvals
            .confirm(app, "session_close", &params, selected.clone())
            .await?;
    }
    if scope.privacy_revision() != revision || target()? != selected {
        return Err(
            "The terminal scope or External MCP settings changed during the request".into(),
        );
    }
    app.state::<AppLock>().require_unlocked()?;
    let result = renderer_request(app, "main", "session.close", params).await?;
    if result["ok"] == true {
        scope
            .sessions
            .lock()
            .unwrap()
            .retain(|session| session.session_id != id);
    }
    scope.redact(app, result).await
}

pub(super) async fn port_forward_list(
    app: &AppHandle,
    scope: &Scope,
    tool: &str,
) -> Result<Value, String> {
    let value = if tool == "portforward_rules_list" {
        renderer_request(app, "main", "portforward.rules.list", json!({})).await?
    } else {
        json!({"ok":true,"tunnels": app.state::<PortForwards>().external_tunnels()})
    };
    scope.redact(app, value).await
}
