use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::{Scope, Session};
use crate::{
    app_lock::AppLock, remote_desktop::RemoteDesktops, terminal_popup::handoff::renderer_request,
};

pub(crate) async fn capture(
    app: &AppHandle,
    origin: &str,
    id: &str,
    params: &Value,
) -> Result<Value, String> {
    let desktops = app.state::<RemoteDesktops>();
    let owner = desktops
        .capability_owner(origin, id)
        .ok_or("The scoped remote desktop is disconnected")?;
    let result = renderer_request(
        app,
        &owner,
        "remoteDesktop.readScreen",
        json!({
            "sessionId":id,"quality":params["quality"].as_str(),
            "cropX":params["cropX"].as_f64(),"cropY":params["cropY"].as_f64(),
            "cropWidth":params["cropWidth"].as_f64(),"cropHeight":params["cropHeight"].as_f64(),
        }),
    )
    .await?;
    if desktops.capability_owner(origin, id).as_deref() != Some(owner.as_str()) {
        return Err("The scoped remote desktop changed while reading the screen".into());
    }
    Ok(result)
}

pub(super) async fn external(
    app: &AppHandle,
    scope: &Scope,
    params: &Value,
) -> Result<Vec<Value>, String> {
    let revision = scope.privacy_revision();
    let explicit = params["sessionId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let selected = {
        let sessions = scope.sessions.lock().unwrap();
        let mut desktops = sessions
            .iter()
            .filter(|session| session.connected && matches!(session.protocol(), "rdp" | "vnc"));
        match explicit {
            Some(id) => desktops.find(|session| session.id() == id),
            None => desktops.next().filter(|_| desktops.next().is_none()),
        }
        .cloned()
    }
    .ok_or("A single connected remote desktop session in this scope is required")?;
    let current = || verify_screen_scope(app, scope, revision, &selected);
    current()?;
    if scope.permission_mode().needs_approval_for_reads() {
        let mut reviewed = params.clone();
        if !reviewed.is_object() {
            reviewed = json!({});
        }
        reviewed["sessionId"] = json!(selected.id());
        scope.approvals.confirm(app, "remote_desktop_read_screen", &reviewed,
            json!({"hostId":"","sessionId":selected.id(),"label":selected.label,"hostname":selected.hostname})).await?;
        current()?;
    }
    let mut frame = capture(app, "main", selected.id(), params).await?;
    if frame["ok"] != true {
        let error = scope
            .redact(
                app,
                json!(
                    frame["error"]
                        .as_str()
                        .unwrap_or("Could not read the remote screen")
                ),
            )
            .await?;
        return Err(error
            .as_str()
            .unwrap_or("Could not read the remote screen")
            .into());
    }
    let image = frame
        .as_object_mut()
        .and_then(|frame| frame.remove("base64Data"))
        .filter(|data| data.as_str().is_some_and(|data| !data.is_empty()))
        .ok_or("The captured frame is empty")?;
    let mime = frame["mediaType"]
        .as_str()
        .filter(|mime| matches!(*mime, "image/jpeg" | "image/png"))
        .ok_or("The captured frame has an unsupported image format")?
        .to_owned();
    let metadata = scope.redact(app, frame).await?;
    current()?;
    Ok(vec![
        json!({"type":"text","text":metadata.to_string()}),
        json!({"type":"image","data":image,"mimeType":mime}),
    ])
}

fn verify_screen_scope(
    app: &AppHandle,
    scope: &Scope,
    revision: u64,
    selected: &Session,
) -> Result<(), String> {
    app.state::<AppLock>().require_unlocked()?;
    if !scope.active.load(Ordering::Acquire)
        || scope.privacy_revision() != revision
        || !scope.sessions.lock().unwrap().contains(selected)
    {
        return Err("The remote desktop scope changed during the request".into());
    }
    Ok(())
}
