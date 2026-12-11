use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use super::{ChatScopes, authorize, commands::Commands};
use crate::{
    ai_privacy::AiPrivacy,
    external_mcp::{
        CattyApprovals, PermissionMode, ai_permission_mode, plan_sftp_mutation, plan_sftp_transfer,
    },
    ssh::sftp,
};

const TOOLS: &[(&str, &str)] = &[
    ("netcatty/sftp/write", "sftp_write_file"),
    ("netcatty/sftp/mkdir", "sftp_mkdir"),
    ("netcatty/sftp/delete", "sftp_delete"),
    ("netcatty/sftp/rename", "sftp_rename"),
    ("netcatty/sftp/chmod", "sftp_chmod"),
    ("netcatty/sftp/upload", "sftp_upload"),
    ("netcatty/sftp/download", "sftp_download"),
];

pub(crate) fn review_tools() -> impl Iterator<Item = &'static str> {
    TOOLS.iter().map(|(_, tool)| *tool)
}

pub(super) fn tool(method: &str) -> Option<&'static str> {
    TOOLS
        .iter()
        .find_map(|(rpc, tool)| (*rpc == method).then_some(*tool))
}

pub(super) async fn run(
    window: &WebviewWindow,
    chat: &str,
    name: &str,
    params: &Value,
    valid_privacy: &Value,
) -> Result<Value, String> {
    let app = window.app_handle();
    let mode = ai_permission_mode(app).await;
    if mode == PermissionMode::Observer {
        return Err("SFTP changes are unavailable in Observer mode".into());
    }
    let id = params["sessionId"]
        .as_str()
        .ok_or("sessionId is required")?;
    let scope = window
        .state::<ChatScopes>()
        .get(window.label(), chat)
        .ok_or("AI terminal scope is unavailable")?;
    let session = scope
        .terminals
        .iter()
        .find(|item| item.id() == id)
        .ok_or("SFTP session is outside the current AI scope")?;
    if !session.can_read_sftp() {
        return Err("This session has no active SFTP connection".into());
    }
    let target = sftp::scoped_transport(app, window.label(), id)?;
    let target_label = session.command_label();
    let target_details = json!({"sessionId":id,"hostId":"","label":target_label,"hostname":""});

    let owns_scope = {
        let lifetime = Arc::clone(&scope.lifetime);
        let (window, chat, id, session) = (
            window.clone(),
            chat.to_owned(),
            id.to_owned(),
            session.clone(),
        );
        move || {
            authorize(&window, &chat)?;
            if window
                .state::<Commands>()
                .chat_cancelled(window.label(), &chat)
                || !window
                    .state::<ChatScopes>()
                    .get(window.label(), &chat)
                    .is_some_and(|current| {
                        Arc::ptr_eq(&current.lifetime, &lifetime)
                            && current
                                .terminals
                                .iter()
                                .any(|item| item.id() == id && item == &session)
                    })
            {
                return Err("The terminal or its conversation changed during SFTP review".into());
            }
            Ok(())
        }
    };
    owns_scope()?;
    let is_transfer = matches!(name, "sftp_upload" | "sftp_download");
    let plan = if is_transfer {
        Plan::Transfer(plan_sftp_transfer(name, params, id, session.host_key())?)
    } else {
        let (operation, result) = plan_sftp_mutation(name, params)?;
        Plan::Mutation(operation, result)
    };
    let mut arguments = match &plan {
        Plan::Transfer(request) => {
            json!({"localPath":request.local_path,"remotePath":request.remote_path})
        }
        Plan::Mutation(sftp::Operation::WriteText { content, .. }, result) => {
            let mut arguments = result.clone();
            arguments["content"] = json!(content);
            arguments
        }
        Plan::Mutation(_, result) => result.clone(),
    };
    arguments["sessionId"] = json!(id);

    let invalidated = async {
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if let Err(error) = owns_scope() {
                return error;
            }
            if ai_permission_mode(app).await != mode {
                return "The permission mode changed during the SFTP request".into();
            }
        }
    };
    tokio::pin!(invalidated);
    let approvals = app.state::<CattyApprovals>();
    tokio::select! {
        biased;
        error = &mut invalidated => return Err(error),
        review = approvals.confirm(app, name, &arguments, target_details) => review?,
    }
    let privacy = window
        .state::<AiPrivacy>()
        .request("checkSession".into(), json!(chat))
        .await;
    if privacy != *valid_privacy || ai_permission_mode(app).await != mode {
        return Err("The permission mode or privacy policy changed during SFTP review".into());
    }
    owns_scope()?;
    if !target.matches(&sftp::scoped_transport(app, window.label(), id)?) {
        return Err("The approved SFTP connection changed".into());
    }

    match plan {
        Plan::Transfer(request) => {
            tokio::select! {
                biased;
                error = &mut invalidated => Err(error),
                result = sftp::agent_transfer::copy(app, target, request, owns_scope.clone()) => result,
            }
        }
        Plan::Mutation(operation, mut result) => {
            sftp::scoped_mutate(
                app,
                window.label(),
                id,
                &target,
                operation,
                owns_scope.clone(),
            )
            .await?;
            result["ok"] = json!(true);
            Ok(result)
        }
    }
}

enum Plan {
    Mutation(sftp::Operation, Value),
    Transfer(sftp::agent_transfer::Request),
}
