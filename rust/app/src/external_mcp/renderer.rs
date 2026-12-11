use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::Scope;
use crate::terminal::flow;
use crate::terminal_popup::handoff::renderer_request;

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
        if matches!(selected.protocol.as_str(), "vnc" | "rdp") {
            return Err("Graphical sessions do not support terminal_read_context.".into());
        }
        selected.session_id.clone()
    };
    let flow = flow::for_session(app, "main", &id).or_else(|| {
        app.webview_windows()
            .keys()
            .filter(|label| label.starts_with("session-window-"))
            .find_map(|label| flow::for_session(app, label, &id))
    });
    let owner = flow
        .as_ref()
        .map_or_else(|| "main".into(), |flow| flow.destination_label());
    let result = renderer_request(
        app,
        &owner,
        "terminal.readContext",
        json!({
            "sessionId": id,
            "range": arguments["range"].as_str(),
            "startLine": arguments["startLine"].as_f64(),
            "maxLines": arguments["maxLines"].as_f64(),
        }),
    )
    .await?;
    let result = scope.redact(app, result).await?;
    let still_scoped = scope.sessions.lock().unwrap().iter().any(|session| {
        session.session_id == id && !matches!(session.protocol.as_str(), "vnc" | "rdp")
    });
    if !still_scoped || flow.is_some_and(|flow| !flow.accepts(&owner)) {
        return Err("Terminal session changed while its context was being read.".into());
    }
    Ok(result)
}

pub(super) async fn vault_hosts(
    app: &AppHandle,
    scope: &Scope,
    arguments: &Value,
) -> Result<Value, String> {
    let mut result = renderer_request(
        app,
        "main",
        "host.list",
        json!({
            "query": arguments["query"].as_str(),
            "group": arguments["group"].as_str(),
        }),
    )
    .await?;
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
