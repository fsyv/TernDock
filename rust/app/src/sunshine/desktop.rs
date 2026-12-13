//! Only the viewer named by an active, approved renderer request can ask
//! the private player pipe for a frame or send input to that connection.
use super::{Session, Streams, View, field};
use crate::{app_lock::AppLock, remote_desktop::DesktopTarget};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{AppHandle, Manager};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Bridge(Mutex<Option<Active>>);

struct Active {
    id: Uuid,
    connection: Uuid,
    owner: String,
    input: bool,
    pending: Option<(Uuid, oneshot::Sender<Value>)>,
}

impl Bridge {
    pub(super) fn cancel(&self) {
        self.0.lock().unwrap().take();
    }

    #[cfg(target_os = "macos")]
    pub(super) fn owns(&self, request: &Value, view: &View) -> bool {
        let Some(id) = request["requestId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return false;
        };
        self.0.lock().unwrap().as_ref().is_some_and(|active| {
            ready(view, &active.owner, active.connection)
                && active
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| *pending == id)
        })
    }

    pub(super) fn resolve(&self, mut reply: Value) {
        let Some(id) = reply["requestId"]
            .as_str()
            .and_then(|v| Uuid::parse_str(v).ok())
        else {
            return;
        };
        let mut state = self.0.lock().unwrap();
        let Some(active) = state.as_mut() else { return };
        if active
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| *pending == id)
            && let Some((_, tx)) = active.pending.take()
        {
            // Never send screenshots to the global Sunshine event bus.
            if let Some(fields) = reply.as_object_mut() {
                fields.retain(|name, _| {
                    matches!(name.as_str(), "ok" | "error" | "png" | "width" | "height")
                });
            }
            let _ = tx.send(reply);
        }
    }
}

fn ready(view: &View, owner: &str, connection: Uuid) -> bool {
    view.owner == owner
        && view.ready
        && !view.stopped
        && view.desktop_generation != 0
        && view.connection_id == connection
}

pub(crate) fn target(app: &AppHandle, origin: &str, id: &str) -> Option<DesktopTarget> {
    let streams = app.try_state::<Streams>()?;
    let session = streams.sessions.lock().ok()?.get(id)?.clone();
    let view = session.view.lock().ok()?;
    if session.root != origin && view.owner != origin {
        return None;
    }
    ready(&view, &view.owner, view.connection_id).then(|| DesktopTarget {
        owner: view.owner.clone(),
        connection_id: view.connection_id,
    })
}

pub(crate) struct Access {
    session: Arc<Session>,
    id: Uuid,
    generation: u64,
}

impl Drop for Access {
    fn drop(&mut self) {
        let mut state = self.session.desktop.0.lock().unwrap();
        if state.as_ref().is_some_and(|s| s.id == self.id) && state.take().is_some_and(|s| s.input)
        {
            // Includes renderer timeouts, cancellation and lock changes.
            let _ = self
                .session
                .send(json!({"type":"desktopRequest","op":"release",
                "requestId":Uuid::new_v4(),"desktopGeneration":self.generation}));
        }
    }
}

pub(crate) fn authorize(
    app: &AppHandle,
    id: &str,
    target: &DesktopTarget,
    input: bool,
) -> Result<Access, String> {
    let session = app
        .state::<Streams>()
        .sessions
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .ok_or("Sunshine disconnected")?;
    let view = session.view.lock().unwrap();
    if !ready(&view, &target.owner, target.connection_id) {
        return Err("Sunshine connection changed".into());
    }
    if input && view.input["config"]["viewOnly"] == true {
        return Err("Sunshine is in view-only mode".into());
    }
    let generation = view.desktop_generation;
    let mut state = session.desktop.0.lock().unwrap();
    if state.is_some() {
        return Err("A desktop request is already running".into());
    }
    let id = Uuid::new_v4();
    *state = Some(Active {
        id,
        connection: target.connection_id,
        owner: target.owner.clone(),
        input,
        pending: None,
    });
    drop(state);
    drop(view);
    Ok(Access {
        session,
        id,
        generation,
    })
}

pub(super) async fn request(
    session: &Session,
    owner: &str,
    input: &Value,
) -> Result<Value, String> {
    let op = field(input, "op")?;
    let id = Uuid::new_v4();
    let (tx, rx) = oneshot::channel();
    let (grant, connection) = {
        let view = session.view.lock().unwrap();
        let mut state = session.desktop.0.lock().unwrap();
        let active = state.as_mut().ok_or("No active Sunshine authorization")?;
        if active.owner != owner
            || !ready(&view, owner, active.connection)
            || !matches!(
                (active.input, op),
                (true, "input" | "release") | (false, "snapshot")
            )
            || active.pending.is_some()
        {
            return Err("Sunshine request is outside the current authorization".into());
        }
        active.pending = Some((id, tx));
        session.send(json!({"type":"desktopRequest","op":op,"requestId":id,
            "desktopGeneration":view.desktop_generation,"event":input["event"]}))?;
        (active.id, active.connection)
    };
    let reply = timeout(Duration::from_secs(8), rx)
        .await
        .map_err(|_| "Sunshine response timed out. Inspect the screen before retrying.")?
        .map_err(|_| "Sunshine request was interrupted.")?;
    session.app.state::<AppLock>().require_unlocked()?;
    if !ready(&session.view.lock().unwrap(), owner, connection)
        || !session
            .desktop
            .0
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|s| s.id == grant)
    {
        return Err("Sunshine connection changed".into());
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_reconnect_or_detach_invalidates_the_previous_screen() {
        let mut view = View {
            owner: "main".into(),
            ..Default::default()
        };
        let event = json!({"type":"ready","desktopGeneration":1});
        view.accept_player_event(&event);
        let connection = view.connection_id;
        assert!(ready(&view, "main", connection));
        assert!(!ready(&view, "sunshine-other", connection));
        view.accept_player_event(&json!({"type":"reconnecting"}));
        assert!(!ready(&view, "main", connection));
        view.accept_player_event(&event);
        assert!(!ready(&view, "main", connection));
    }
    #[test]
    fn only_the_matching_request_receives_a_private_frame() {
        let (tx, mut rx) = oneshot::channel();
        let id = Uuid::new_v4();
        let bridge = Bridge(Mutex::new(Some(Active {
            id: Uuid::new_v4(),
            owner: "main".into(),
            connection: Uuid::new_v4(),
            input: false,
            pending: Some((id, tx)),
        })));
        bridge.resolve(json!({"requestId":Uuid::new_v4(),"ok":true,"png":"old"}));
        assert!(rx.try_recv().is_err());
        bridge.resolve(json!({"requestId":id,"ok":true,"png":"current","extra":"ignored"}));
        assert_eq!(rx.try_recv().unwrap(), json!({"ok":true,"png":"current"}));
    }
}
