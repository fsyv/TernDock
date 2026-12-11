use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use super::{ChatScopes, authorize, commands::Commands};
use crate::{
    ai_privacy::AiPrivacy,
    external_mcp::{
        CattyApprovals, PermissionMode, ai_permission_mode,
        renderer::{host_open_params, saved_terminal_host},
        session_recovery,
    },
    terminal_popup::handoff::renderer_request,
};

pub(super) async fn open_saved(
    window: &WebviewWindow,
    chat: &str,
    input: &Value,
    valid_privacy: &Value,
) -> Result<Value, String> {
    let app = window.app_handle();
    let scopes = window.state::<ChatScopes>();
    let original = scopes
        .get(window.label(), chat)
        .ok_or("AI terminal scope is unavailable")?;
    let mode = ai_permission_mode(app).await;
    if mode == PermissionMode::Observer {
        return Err("Opening a saved host is unavailable in Observer mode".into());
    }
    let current = || async {
        authorize(window, chat)?;
        if ai_permission_mode(app).await != mode
            || window
                .state::<Commands>()
                .chat_cancelled(window.label(), chat)
            || !scopes
                .get(window.label(), chat)
                .is_some_and(|scope| Arc::ptr_eq(&scope.lifetime, &original.lifetime))
        {
            return Err("The conversation or permission mode changed during host review".into());
        }
        Ok(())
    };
    current().await?;
    let params = host_open_params(input, chat)?;
    let selected = saved_terminal_host(app, window.label(), &params["hostId"]).await?;
    let target = json!({"hostId":"","sessionId":"","label":selected["label"],"hostname":selected["hostname"]});
    let mut review = params.clone();
    if let Some(fields) = review.as_object_mut() {
        fields.remove("chatSessionId");
    }
    current().await?;
    let revoked = async {
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if let Err(error) = current().await {
                return error;
            }
        }
    };
    let approvals = app.state::<CattyApprovals>();
    tokio::select! {
        biased;
        error = revoked => return Err(error),
        result = approvals.confirm(app, "host_open", &review, target) => result?,
    }
    if saved_terminal_host(app, window.label(), &params["hostId"]).await? != selected {
        return Err("The saved host changed while approval was pending".into());
    }
    let privacy = window
        .state::<AiPrivacy>()
        .request("checkSession".into(), json!(chat))
        .await;
    if privacy != *valid_privacy {
        return Err("The AI privacy policy changed during host review".into());
    }
    current().await?;
    let mut result = renderer_request(app, window.label(), "host.open", params).await?;
    if result["ok"] == true
        && let Some(id) = result["sessionId"].as_str()
    {
        if scopes.get(window.label(), chat).is_some_and(|scope| {
            Arc::ptr_eq(&scope.lifetime, &original.lifetime)
                && scope.terminals.iter().any(|terminal| terminal.id() == id)
        }) {
            result["scopeBound"] = json!(true);
        } else {
            return Ok(
                json!({"ok":false,"sessionId":id,"code":"SESSION_SCOPE_BIND_FAILED",
                "error":"Host opened but its session could not be bound to the requesting chat scope."}),
            );
        }
    }
    Ok(result)
}

pub(super) async fn run(
    window: &WebviewWindow,
    chat: &str,
    method: &str,
    params: &Value,
    valid_privacy: &Value,
) -> Result<Value, String> {
    let app = window.app_handle();
    let close = method == "session/close";
    let id = params["sessionId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or("sessionId is required")?;
    let scopes = window.state::<ChatScopes>();
    let scope = scopes
        .get(window.label(), chat)
        .ok_or("AI terminal scope is unavailable")?;
    let session = scope
        .terminals
        .iter()
        .find(|item| item.id() == id)
        .ok_or("Terminal session is outside the current AI scope")?;
    if !close && matches!(session.protocol(), "rdp" | "vnc") {
        return Err("The selected session does not support terminal reconnect".into());
    }

    let mode = ai_permission_mode(app).await;
    if !close && mode == PermissionMode::Observer {
        return Err("Terminal reconnect is unavailable in Observer mode".into());
    }
    let current = || {
        authorize(window, chat)?;
        if (!close
            && window
                .state::<Commands>()
                .chat_cancelled(window.label(), chat))
            || !scopes.get(window.label(), chat).is_some_and(|latest| {
                Arc::ptr_eq(&latest.lifetime, &scope.lifetime)
                    && latest
                        .terminals
                        .iter()
                        .any(|item| item.same_endpoint(session))
            })
        {
            return Err("The terminal or its conversation changed during the request".into());
        }
        Ok(())
    };
    current()?;
    let arguments = json!({"sessionId":id});
    let permission_changed = async {
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if let Err(error) = current() {
                return error;
            }
            if !close && ai_permission_mode(app).await != mode {
                return "The permission mode changed during terminal recovery".into();
            }
        }
    };
    tokio::pin!(permission_changed);
    let recover = method == "session/recover";
    if !close && mode == PermissionMode::Confirm {
        let tool = if recover {
            "session_recover"
        } else {
            "session_reconnect"
        };
        let target =
            json!({"sessionId":id,"hostId":"","label":session.command_label(),"hostname":""});
        let approvals = app.state::<CattyApprovals>();
        tokio::select! {
            biased;
            error = &mut permission_changed => return Err(error),
            result = approvals.confirm(app, tool, &arguments, target) => result?,
        }
    }
    let privacy = window
        .state::<AiPrivacy>()
        .request("checkSession".into(), json!(chat))
        .await;
    if privacy != *valid_privacy || (!close && ai_permission_mode(app).await != mode) {
        return Err("The permission mode or privacy policy changed during the request".into());
    }
    current()?;
    if close {
        let result = renderer_request(app, window.label(), "session.close", arguments).await?;
        if result["ok"] == true {
            scopes.remove_terminal(window.label(), chat, id, &scope.lifetime);
        }
        return Ok(result);
    }
    tokio::select! {
        biased;
        error = &mut permission_changed => Err(error),
        result = session_recovery::run(app, &scope.recovery, window.label(), id, recover, &current) => result,
    }
}
