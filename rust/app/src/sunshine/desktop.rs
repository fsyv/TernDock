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

    // Invalidate pending approvals and pastes under the same view lock that
    // authorizes new work. A quick pause + resume can fit between two polls.
    pub(super) fn pause(&self, view: &mut View, event: &Value) {
        view.adapter_pause = Some(event.clone());
        view.desktop_stats = None;
        // Called when the hub first sees the interruption and again in
        // packet order, after any pre-interruption messages in the queue.
        if event["paused"] == true {
            view.adapter_power = None;
            view.adapter_microphone = None;
            if event["recovering"] == true {
                view.adapter_layout = None;
                view.adapter_video = None;
                view.adapter_window = None;
                view.adapter_surfaces = None;
                view.displays = None;
                view.ready = false;
            }
        }
        // Resuming sharing authorizes a new frame, never the cached picture.
        #[cfg(target_os = "macos")]
        if event["paused"] == true && view.input["nativePluginId"] == "terndock.remote" {
            view.ready = false;
        }
        view.renew_connection();
        self.cancel();
    }

    pub(super) fn owns(&self, request: &Value, view: &View) -> bool {
        let Some(id) = request["requestId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return false;
        };
        self.0.lock().unwrap().as_ref().is_some_and(|active| {
            request["desktopGeneration"] == view.desktop_generation
                && (request["type"] != "assistantInput" || active.input)
                && ready(view, &active.owner, active.connection)
                && active
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| *pending == id)
        })
    }

    /// A request can have expired while the renderer was splitting text or
    /// waiting for the supervisor. Only let a held control up after expiry.
    pub(super) fn permits_assistant_input(&self, packet: &Value, view: &View) -> bool {
        let event = &packet["event"];
        let releasing =
            matches!(event["type"].as_str(), Some("key" | "button")) && event["pressed"] == false;
        if releasing {
            return packet["desktopGeneration"] == view.desktop_generation
                && ready(view, &view.owner, view.connection_id);
        }
        self.owns(packet, view)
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
                fields.retain(|name, value| {
                    matches!(name.as_str(), "ok" | "error" | "png" | "width" | "height")
                        || (name == "inputRejection"
                            && matches!(value.as_str(), Some("background" | "outside" | "inactive")))
                        || (name == "manualInput" && value.as_bool() == Some(true))
                });
            }
            let _ = tx.send(reply);
        }
    }
}

// Discovery, capture and input must agree, even if permissions changed after a read.
fn authorized_kind(view: &View) -> Option<&'static str> {
    if view.input["nativeCatalog"] == true {
        return None;
    }
    let surface = &view.input["nativeSurfaceId"];
    if surface.is_null() {
        return Some("desktop");
    }
    let (kind, id) = surface.as_str()?.split_once(':')?;
    if id.is_empty() {
        return None;
    }
    if kind == "display" {
        return Some("display");
    }
    if view.adapter_grant.as_ref()?["permissions"]["extra"]["applications"] != true {
        return None;
    }
    match kind {
        "window" => Some("window"),
        "app" => Some("application"),
        _ => None,
    }
}

fn ready(view: &View, owner: &str, connection: Uuid) -> bool {
    view.owner == owner
        && view.ready
        && !view.stopped
        && authorized_kind(view).is_some()
        && (view.input["nativePluginId"].is_null()
            || (view.adapter_grant.as_ref().is_some_and(|grant| {
                grant["permissions"]["assistant"] == true && grant["permissions"]["input"] == true
            }) && view.input["config"]["viewOnly"] == false
                && !view
                    .adapter_pause
                    .as_ref()
                    .is_some_and(|p| p["paused"] == true)))
        && view.desktop_generation != 0
        && view.connection_id == connection
}

fn matches_provider(view: &View, plugin: Option<&str>) -> bool {
    match plugin {
        None => view.input["nativePluginId"].is_null(),
        Some(id) => view.input["nativePluginId"].as_str() == Some(id),
    }
}

pub(crate) fn target(
    app: &AppHandle,
    origin: &str,
    id: &str,
    plugin: Option<&str>,
) -> Option<DesktopTarget> {
    let streams = app.try_state::<Streams>()?;
    let session = streams.sessions.lock().ok()?.get(id)?.clone();
    let view = session.view.lock().ok()?;
    if (session.root != origin && view.owner != origin) || !matches_provider(&view, plugin) {
        return None;
    }
    ready(&view, &view.owner, view.connection_id).then(|| DesktopTarget {
        owner: view.owner.clone(),
        connection_id: view.connection_id,
    })
}

// Read metadata under the same lock and live grant as the selected view.
pub(crate) fn describe(app: &AppHandle, id: &str, plugin: Option<&str>) -> Option<Value> {
    let streams = app.try_state::<Streams>()?;
    let session = streams.sessions.lock().ok()?.get(id)?.clone();
    let view = session.view.lock().ok()?;
    if (session.root != "main" && view.owner != "main") || !matches_provider(&view, plugin) {
        return None;
    }
    description(&view)
}

fn description(view: &View) -> Option<Value> {
    if !ready(view, &view.owner, view.connection_id) {
        return None;
    }
    let kind = authorized_kind(view)?;
    let mut info = json!({"kind":kind,"detached":view.detached.is_some()});
    if let Some((_, layout)) = &view.layout {
        // A detached window can keep a selected pane even while minimized.
        // Use the adapter's AppKit sample, but honor a newer pane blur immediately.
        let (visible, focused) = (layout.visible, layout.focused);
        #[cfg(target_os = "macos")]
        let (visible, focused) = if view.input["nativePluginId"].is_null() {
            (visible, focused)
        } else {
            (visible && view.adapter_visible, focused && view.adapter_focused)
        };
        info["clientVisible"] = json!(visible);
        info["clientFocused"] = json!(visible && focused);
    }
    if matches!(kind, "window" | "application") {
        if let Some(state) = &view.adapter_window {
            for name in ["minimized", "maximized", "foreground", "popup"] {
                if let Some(flag) = state["windowState"][name].as_bool() {
                    info[name] = json!(flag);
                }
            }
        }
    }
    if let Some((when, stats)) = &view.desktop_stats {
        let elapsed = when.elapsed();
        if elapsed < Duration::from_secs(5) {
            let mut sample = json!({"ageMs":elapsed.as_millis()});
            for (key, name) in [
                ("width","width"), ("height","height"), ("fps","displayedFps"),
                ("receivedFps","receivedFps"), ("decodeMs","decodeMs"), ("latency","rttMs"),
                ("bitrate","receivedMbps"), ("targetBitrate","targetMbps"),
                ("videoGapPct","videoGapPct"), ("skipped","skipped"),
                ("droppedBeforeDecode","droppedBeforeDecode"),
                ("decodedFps","decodedFps"), ("submittedFps","submittedFps"),
                ("renderedFps","renderedFps"), ("rendererDrops","rendererDrops"),
                ("captureMs","captureMs"), ("encodeMs","encodeMs"), ("uploadMs","uploadMs"),
                ("hostPipelineMs","hostPipelineMs"), ("hostSampleCount","hostSampleCount"),
                ("hostQueueDrops","hostQueueDrops"),
            ] {
                if stats[key].as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) {
                    sample[name] = stats[key].clone();
                }
            }
            info["stats"] = sample;
        }
    }
    Some(info)
}

pub(crate) struct Access {
    session: Arc<Session>,
    id: Uuid,
    generation: u64,
}

#[cfg(target_os = "macos")]
impl Access {
    // Never retain the decoder or its last image during the settle period.
    // Drop the input grant before starting a separately authorized snapshot.
    pub(crate) fn background_frames(&self) -> Option<impl Fn() -> Option<u64> + use<>> {
        let view = self.session.view.lock().unwrap();
        if view.input["nativePluginId"].is_null()
            || (view.adapter_visible && view.layout.as_ref().is_some_and(|(_, l)| l.visible))
        {
            return None;
        }
        let surface = Arc::downgrade(view.surface.as_ref()?);
        Some(move || surface.upgrade().map(|s| s.decoded_frames()))
    }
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
        .ok_or("The desktop stream disconnected")?;
    let view = session.view.lock().unwrap();
    if !ready(&view, &target.owner, target.connection_id) {
        return Err("The desktop stream connection changed".into());
    }
    if input && view.input["config"]["viewOnly"] == true {
        return Err("The desktop stream is in view-only mode".into());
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
        let active = state
            .as_mut()
            .ok_or("No active desktop stream authorization")?;
        if active.owner != owner
            || !ready(&view, owner, active.connection)
            || !matches!(
                (active.input, op),
                (true, "input" | "release") | (false, "snapshot")
            )
            || active.pending.is_some()
        {
            return Err("Desktop stream request is outside the current authorization".into());
        }
        active.pending = Some((id, tx));
        session.send(json!({"type":"desktopRequest","op":op,"requestId":id,
            "desktopGeneration":view.desktop_generation,"event":input["event"]}))?;
        (active.id, active.connection)
    };
    let reply = timeout(Duration::from_secs(8), rx)
        .await
        .map_err(|_| "Desktop stream response timed out. Inspect the screen before retrying.")?
        .map_err(|_| "Desktop stream request was interrupted.")?;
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
        return Err("The desktop stream connection changed".into());
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sunshine::{Layout, Rect};

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_mcp_reports_window_activity_separately_from_selected_pane() {
        let mut view = View {
            owner: "detached".into(),
            detached: Some("detached".into()),
            layout: Some((0, Layout {
                rect: Rect::default(), visible: true, focused: true, cutouts: vec![],
            })),
            input: json!({"nativePluginId":"example.viewer","config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"assistant":true,"input":true}})),
            ..Default::default()
        };
        view.accept_player_event(&json!({"type":"ready","desktopGeneration":1}));
        let activity = |v: &View| {
            let info = description(v).unwrap();
            (
                info["clientVisible"].as_bool().unwrap(),
                info["clientFocused"].as_bool().unwrap(),
            )
        };
        assert_eq!(activity(&view), (false, false)); // Minimized, pane still selected.
        view.adapter_visible = true;
        assert_eq!(activity(&view), (true, false)); // Visible behind another window.
        view.adapter_focused = true;
        assert_eq!(activity(&view), (true, true));
        view.layout.as_mut().unwrap().1.focused = false;
        assert_eq!(activity(&view), (true, false));
        view.layout.as_mut().unwrap().1.visible = false;
        assert_eq!(activity(&view), (false, false));

        // Built-in Sunshine has no adapter activity feed.
        view.input = json!({});
        view.layout.as_mut().unwrap().1.visible = true;
        view.layout.as_mut().unwrap().1.focused = true;
        view.adapter_visible = false;
        view.adapter_focused = false;
        assert_eq!(activity(&view), (true, true));
    }

    #[test]
    fn mcp_describes_only_the_authorized_view_with_fresh_numeric_stats() {
        let mut view = View {
            owner: "detached".into(),
            detached: Some("detached".into()),
            layout: Some((0, Layout {
                rect: Rect::default(), visible: false, focused: true, cutouts: vec![],
            })),
            input: json!({"nativePluginId":"terndock.remote","nativeSurfaceId":"window:private",
                          "config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"assistant":true,"input":true,
                "extra":{"applications":true}}})),
            adapter_window: Some(json!({"windowState":{"popup":true,"title":"private","x":200}})),
            ..Default::default()
        };
        assert!(description(&view).is_none());
        view.accept_player_event(&json!({"type":"ready","desktopGeneration":1}));
        view.accept_player_event(&json!({"type":"stats","fps":42,"latency":6,"bitrate":1.2,
            "targetBitrate":20,"receivedFps":48,"droppedBeforeDecode":2,"skipped":-1,"height":"private"}));
        let info = description(&view).unwrap();
        assert_eq!(info["kind"], "window");
        assert_eq!(info["popup"], true);
        assert_eq!(info["detached"], true);
        assert_eq!(info["clientVisible"], false);
        assert_eq!(info["clientFocused"], false);
        assert!(!info.to_string().contains("private"));
        assert_eq!(info["stats"]["receivedMbps"], 1.2);
        assert_eq!(info["stats"]["targetMbps"], 20);
        assert_eq!(info["stats"]["displayedFps"], 42);
        assert_eq!(info["stats"]["rttMs"], 6);
        assert!(info["stats"]["skipped"].is_null());
        view.accept_player_event(&json!({"type":"stats","receivedFps":60,"decodedFps":59,
            "submittedFps":57,"renderedFps":54.5,"rendererDrops":2,"captureMs":1.5,
            "encodeMs":2,"uploadMs":-1,"hostPipelineMs":5,"hostSampleCount":28}));
        let sample = &description(&view).unwrap()["stats"];
        assert_eq!(sample["decodedFps"], 59);
        assert_eq!(sample["submittedFps"], 57);
        assert_eq!(sample["renderedFps"], 54.5);
        assert_eq!(sample["rendererDrops"], 2);
        assert_eq!(sample["hostPipelineMs"], 5);
        assert!(sample.get("uploadMs").is_none());
        assert!(sample.get("displayedFps").is_none());
        view.accept_player_event(&json!({"type":"stats","submittedFps":0,
            "renderedFps":null,"rendererDrops":-1,"decodedFps":3}));
        let hidden = &description(&view).unwrap()["stats"];
        assert_eq!(hidden["decodedFps"], 3);
        assert_eq!(hidden["submittedFps"], 0);
        assert!(hidden.get("renderedFps").is_none());
        assert!(hidden.get("rendererDrops").is_none());
        view.desktop_stats.as_mut().unwrap().0 -= Duration::from_secs(6);
        assert!(description(&view).unwrap()["stats"].is_null());
        view.adapter_grant.as_mut().unwrap()["permissions"]["extra"]["applications"] = json!(false);
        assert!(description(&view).is_none());
        assert!(!ready(&view, &view.owner, view.connection_id));
        view.input["nativeSurfaceId"] = json!("display:1");
        let display = description(&view).unwrap();
        assert_eq!(display["kind"], "display");
        assert!(display["popup"].is_null());
        let bridge = Bridge::default();
        bridge.pause(&mut view, &json!({"paused":true}));
        assert!(description(&view).is_none());
        bridge.pause(&mut view, &json!({"paused":false}));
        #[cfg(target_os = "macos")]
        {
            assert!(description(&view).is_none());
            view.accept_player_event(&json!({"type":"ready","desktopGeneration":2}));
        }
        assert!(description(&view).unwrap()["stats"].is_null());
        view.input["nativeCatalog"] = json!(true);
        assert!(!ready(&view, &view.owner, view.connection_id));
        assert!(description(&view).is_none());
        view.accept_player_event(&json!({"type":"reconnecting"}));
        assert!(description(&view).is_none());
    }

    #[test]
    fn native_assistant_requires_live_grant_even_if_the_app_previously_allowed_it() {
        let mut view = View {
            owner: "main".into(),
            input: json!({"nativePluginId":"example.viewer","config":{"viewOnly":false}}),
            ..Default::default()
        };
        assert!(!matches_provider(&view, None));
        assert!(!matches_provider(&view, Some("other.viewer")));
        assert!(matches_provider(&view, Some("example.viewer")));
        assert!(!matches_provider(&View::default(), Some("example.viewer")));
        assert!(matches_provider(&View::default(), None));
        view.accept_player_event(&json!({"type":"ready","desktopGeneration":1}));
        let authorized = |view: &View| ready(view, "main", view.connection_id);
        assert!(!authorized(&view));
        view.adapter_grant = Some(json!({"permissions":{"assistant":true,"input":false}}));
        assert!(!authorized(&view));
        view.adapter_grant = Some(json!({"permissions":{"assistant":true,"input":true}}));
        assert!(authorized(&view));
        view.adapter_pause = Some(json!({"paused":true}));
        assert!(!authorized(&view));
        view.adapter_pause = None;
        view.input["config"]["viewOnly"] = json!(true);
        assert!(!authorized(&view));
    }

    #[test]
    fn sibling_windows_share_the_transport_but_not_assistant_approvals() {
        let make_view = |surface: &str| {
            let mut view = View {
                owner: "main".into(),
                input: json!({"nativePluginId":"example.viewer","nativeSurfaceId":surface,
                    "config":{"viewOnly":false}}),
                adapter_grant: Some(json!({"permissions":{"assistant":true,"input":true,
                    "extra":{"applications":true}}})),
                ..Default::default()
            };
            view.accept_player_event(&json!({"type":"ready","desktopGeneration":7}));
            let id = Uuid::new_v4();
            let (tx, rx) = oneshot::channel();
            let bridge = Bridge(Mutex::new(Some(Active {
                id: Uuid::new_v4(), connection: view.connection_id, owner: "main".into(),
                input: true, pending: Some((id, tx))
            })));
            (view, bridge, json!({"type":"assistantInput","requestId":id,"desktopGeneration":7}), rx)
        };
        let (mut a, first, first_key, _a_rx) = make_view("display:1");
        let (b, second, second_key, _b_rx) = make_view("window:2");
        assert!(first.owns(&first_key, &a));
        assert!(!first.owns(&first_key, &b));
        assert!(!second.owns(&first_key, &b));
        first.pause(&mut a, &json!({"type":"pause","paused":true}));
        assert!(!first.owns(&first_key, &a));
        assert!(second.owns(&second_key, &b));
    }

    #[test]
    fn reattaching_during_recovery_replays_only_the_new_binding_after_pause() {
        let bridge = Bridge::default();
        let mut view = View {
            adapter_grant: Some(json!({"type":"grant"})),
            adapter_surfaces: Some(json!({"type":"oldInventory"})),
            adapter_video: Some(json!({"type":"oldVideo"})),
            adapter_window: Some(json!({"type":"oldBinding"})),
            adapter_layout: Some(json!({"type":"oldLayout"})),
            ..Default::default()
        };
        let types = |view: &View| view.adapter_replay().into_iter().flatten()
            .map(|v| v["type"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        bridge.pause(&mut view, &json!({"type":"pause","paused":true,"recovering":true}));
        assert_eq!(types(&view), ["grant", "pause"]);
        view.adapter_surfaces = Some(json!({"type":"surfaces"}));
        view.adapter_window = Some(json!({"type":"windowState","windowState":{"minimized":true}}));
        assert_eq!(types(&view), ["grant", "pause", "surfaces", "windowState"]);
        view.adapter_window = None;
        view.adapter_video = Some(json!({"type":"video"}));
        assert_eq!(types(&view), ["grant", "pause", "surfaces", "video"]);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn macos_resume_waits_for_a_fresh_frame_before_desktop_access() {
        let bridge = Bridge::default();
        let mut view = View {
            owner: "main".into(),
            input: json!({"nativePluginId":"terndock.remote","config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"assistant":true,"input":true}})),
            ..Default::default()
        };
        view.accept_player_event(&json!({"type":"ready","desktopGeneration":7}));
        let prior = view.connection_id;
        assert!(ready(&view, "main", prior));
        bridge.pause(&mut view, &json!({"type":"pause","paused":true}));
        view.adapter_pause = Some(json!({"type":"pause","paused":false}));
        assert!(!ready(&view, "main", view.connection_id));
        view.accept_player_event(&json!({"type":"ready","desktopGeneration":8}));
        assert!(ready(&view, "main", view.connection_id));
        assert!(!ready(&view, "main", prior));
    }

    #[test]
    fn fast_pause_and_resume_retire_queued_input_and_the_previous_approval() {
        let bridge = Bridge::default();
        let mut view = View {
            owner: "main".into(),
            input: json!({"nativePluginId":"example.viewer","config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"assistant":true,"input":true}})),
            ..Default::default()
        };
        view.accept_player_event(&json!({"type":"ready","desktopGeneration":7}));
        let prior = view.connection_id;
        let pending = Uuid::new_v4();
        let (tx, mut rx) = oneshot::channel();
        *bridge.0.lock().unwrap() = Some(Active {
            id: Uuid::new_v4(),
            connection: prior,
            owner: "main".into(),
            input: true,
            pending: Some((pending, tx)),
        });
        let request = json!({"requestId":pending,"desktopGeneration":7});
        assert!(bridge.owns(&request, &view));
        let fragment = json!({"type":"assistantInput","requestId":pending,"desktopGeneration":7,
            "event":{"type":"text","text":"example"}});
        assert!(bridge.permits_assistant_input(&fragment, &view));
        assert!(!bridge.owns(&json!({"requestId":pending,"desktopGeneration":6}), &view));
        bridge.pause(&mut view, &json!({"type":"pause","paused":true}));
        assert!(!ready(&view, "main", view.connection_id));
        assert!(matches!(
            rx.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        view.adapter_pause = Some(json!({"type":"pause","paused":false}));
        assert!(ready(&view, "main", view.connection_id));
        assert!(!ready(&view, "main", prior));
        assert!(!bridge.owns(&request, &view));
        assert!(!bridge.permits_assistant_input(&fragment, &view));
    }

    #[test]
    fn renderer_input_waiting_in_the_queue_cannot_outlive_its_request() {
        let bridge = Bridge::default();
        let mut view = View {
            owner: "main".into(),
            input: json!({"nativePluginId":"example.viewer","config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"assistant":true,"input":true}})),
            ..Default::default()
        };
        view.accept_player_event(&json!({"type":"ready","desktopGeneration":4}));
        let id = Uuid::new_v4();
        let (tx, _rx) = oneshot::channel();
        *bridge.0.lock().unwrap() = Some(Active {
            id: Uuid::new_v4(),
            connection: view.connection_id,
            owner: "main".into(),
            input: false,
            pending: Some((id, tx)),
        });
        let mut packet = json!({"type":"assistantInput","requestId":id,"desktopGeneration":4,
            "event":{"type":"key","pressed":true,"virtualKey":65}});
        assert!(
            !bridge.permits_assistant_input(&packet, &view),
            "capture cannot send keys"
        );
        bridge.0.lock().unwrap().as_mut().unwrap().input = true;
        assert!(bridge.permits_assistant_input(&packet, &view));
        bridge.resolve(json!({"requestId":id,"ok":true}));
        assert!(!bridge.permits_assistant_input(&packet, &view));
        packet["requestId"] = Value::Null;
        packet["event"]["pressed"] = json!(false);
        assert!(bridge.permits_assistant_input(&packet, &view));
        packet["event"]["type"] = json!("text");
        assert!(!bridge.permits_assistant_input(&packet, &view));
        packet["event"]["type"] = json!("button");
        assert!(bridge.permits_assistant_input(&packet, &view));
        packet["desktopGeneration"] = json!(3);
        assert!(!bridge.permits_assistant_input(&packet, &view));
    }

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
