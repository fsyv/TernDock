use std::{sync::atomic::Ordering, time::Duration};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use tokio::time::sleep;
use uuid::Uuid;

use super::{PermissionMode, Scope, Session, timestamp};
use crate::plugins::desktop_plugin_id;
use crate::sunshine::desktop as stream;
use crate::{
    app_lock::AppLock,
    remote_desktop::{DesktopTarget, RemoteDesktops},
    terminal_popup::handoff::{VAULT_AGENT_EVENT, renderer_request},
};

fn flag(params: &Value, name: &str, default: bool) -> Result<bool, String> {
    match params.get(name) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::String(v)) if v == "true" => Ok(true),
        Some(Value::String(v)) if v == "false" => Ok(false),
        _ => Err(format!("{name} must be true or false")),
    }
}

fn uses_stream(protocol: &str) -> bool {
    protocol == "sunshine" || desktop_plugin_id(protocol).is_some()
}

pub(super) fn is_desktop_protocol(protocol: &str) -> bool {
    matches!(protocol, "rdp" | "vnc") || uses_stream(protocol)
}

fn target_for(app: &AppHandle, origin: &str, id: &str, protocol: &str) -> Option<DesktopTarget> {
    match protocol {
        "sunshine" => stream::target(app, origin, id, None),
        "rdp" | "vnc" => app.state::<RemoteDesktops>().capability_target(origin, id),
        _ => stream::target(app, origin, id, Some(desktop_plugin_id(protocol)?)),
    }
}

// The renderer knows the tab's protocol, but only the native session knows
// whether the peer currently permits desktop observation and input. Never
// hold the scope lock while consulting another session's live state.
pub(super) fn connected_desktops(app: &AppHandle, scope: &Scope) -> Vec<Session> {
    let sessions = scope.sessions.lock().unwrap().clone();
    sessions
        .into_iter()
        .filter(|s| listed(s, || target_for(app, "main", s.id(), s.protocol())))
        .collect()
}

pub(super) fn describe(app: &AppHandle, session: &Session) -> Option<Value> {
    let mut row = json!({"sessionId":session.id(), "protocol":session.protocol(), "connected":true,
        "label":session.label, "hostname":session.hostname});
    if uses_stream(session.protocol()) {
        let details = stream::describe(app, session.id(), desktop_plugin_id(session.protocol()));
        // A missing grant must not turn an extension into a generic desktop.
        if desktop_plugin_id(session.protocol()).is_some() && details.is_none() {
            return None;
        }
        if let Some(info) = details {
            row["view"] = info;
        }
    }
    Some(row)
}

fn listed(session: &Session, target: impl FnOnce() -> Option<DesktopTarget>) -> bool {
    session.connected
        && session.graphical()
        && (desktop_plugin_id(session.protocol()).is_none()
            || target()
                .is_some_and(|t| session.publisher == "main" || session.publisher == t.owner))
}

pub(crate) async fn capture(
    app: &AppHandle,
    origin: &str,
    session: &Session,
    params: &Value,
) -> Result<Value, String> {
    let id = session.id();
    let target = target_for(app, origin, id, session.protocol())
        .ok_or("The scoped remote desktop is disconnected")?;
    let _access = uses_stream(session.protocol())
        .then(|| stream::authorize(app, id, &target, false))
        .transpose()?;
    let result = renderer_request(
        app,
        &target.owner,
        "remoteDesktop.readScreen",
        json!({
            "sessionId":id,"quality":params["quality"].as_str(),
            "grid":flag(params, "grid", false)?,
            "cropX":params["cropX"].as_f64(),"cropY":params["cropY"].as_f64(),
            "cropWidth":params["cropWidth"].as_f64(),"cropHeight":params["cropHeight"].as_f64(),
        }),
    )
    .await?;
    if target_for(app, origin, id, session.protocol()).as_ref() != Some(&target) {
        return Err("The scoped remote desktop changed while reading the screen".into());
    }
    Ok(result)
}

fn select(sessions: &[Session], params: &Value) -> Result<Session, String> {
    let explicit = match params.get("sessionId") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or("Invalid remote desktop sessionId")?,
        ),
    };
    let mut matches = sessions.iter().filter(|session| {
        session.connected && session.graphical() && explicit.is_none_or(|id| session.id() == id)
    });
    matches
        .next()
        .filter(|_| matches.next().is_none())
        .cloned()
        .ok_or_else(|| "A single connected remote desktop session in this scope is required".into())
}

struct Request<'a> {
    app: &'a AppHandle,
    scope: &'a Scope,
    revision: u64,
    session: Session,
    target: DesktopTarget,
}

// A tab can reconnect while an approval dialog is still open. Drop the
// outstanding work (and its approval guard) as soon as its target is stale.
// Otherwise the old request can block a fresh read of the tab for 110 seconds.
async fn while_current<T>(
    work: impl Future<Output = Result<T, String>>,
    check: impl Fn() -> Result<(), String>,
) -> Result<T, String> {
    check()?;
    tokio::pin!(work);
    loop {
        tokio::select! {
            reply = &mut work => {
                check()?;
                return reply;
            }
            _ = sleep(Duration::from_millis(50)) => check()?,
        }
    }
}

// A low-rate background stream can still be showing the previous keystroke
// after the requested delay. Wait for a decoder update without requiring a
// visible window, polling the renderer, or forcing a keyframe on a static host.
#[cfg(target_os = "macos")]
async fn background_capture_warning(
    frames: impl Fn() -> Option<u64>,
    baseline: u64,
    limit: Duration,
) -> Result<Option<&'static str>, String> {
    // A frame already being encoded at key-up may contain the previous
    // text. Allow a second decode, bounded even for a still image.
    let count = || frames().map(|n| n.wrapping_sub(baseline));
    let _ = tokio::time::timeout(limit, async {
        while matches!(count(), Some(0 | 1)) {
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    match count() {
        None => Err(UNCONFIRMED_ACTION.into()),
        Some(0) => Ok(Some(
            "No new video frame since input. Read the screen again before acting.",
        )),
        Some(1) => Ok(Some(
            "The only new frame may predate the input. Read the screen again before acting.",
        )),
        Some(_) => Ok(None),
    }
}

const UNCONFIRMED_ACTION: &str = "The remote desktop action could not be confirmed. Input may have taken effect. Read the screen again before deciding whether to retry.";

impl Request<'_> {
    fn current(&self) -> Result<(), String> {
        self.app.state::<AppLock>().require_unlocked()?;
        if !self.scope.active.load(Ordering::Acquire)
            || self.scope.privacy_revision() != self.revision
            || !self.scope.sessions.lock().unwrap().contains(&self.session)
            || target_for(self.app, "main", self.session.id(), self.session.protocol()).as_ref()
                != Some(&self.target)
        {
            return Err("The remote desktop connection or scope changed during the request".into());
        }
        Ok(())
    }

    async fn approve(&self, tool: &str, args: &Value) -> Result<(), String> {
        let approval = self.scope.approvals.confirm(
            self.app,
            tool,
            args,
            json!({"hostId":"","sessionId":self.session.id(),"label":self.session.label,"hostname":self.session.hostname}),
        );
        while_current(approval, || self.current()).await
    }

    async fn result(&self, metadata: Value, image: Option<Value>) -> Result<Value, String> {
        let failed = metadata["ok"] == false;
        let redacted = self.scope.redact(self.app, metadata).await?;
        self.current()?;
        let mut content = vec![json!({"type":"text","text":redacted.to_string()})];
        content.extend(image);
        Ok(json!({"content":content,"isError":failed}))
    }

    async fn frame(&self, params: &Value) -> Result<(Value, Value), String> {
        let read = capture(self.app, "main", &self.session, params);
        let mut frame = while_current(read, || self.current()).await?;
        if frame["ok"] != true {
            return Err(frame["error"]
                .as_str()
                .unwrap_or("Could not read the remote screen")
                .into());
        }
        if frame["sessionId"] != self.session.id() || frame["protocol"] != self.session.protocol() {
            return Err("Unexpected remote desktop frame".into());
        }
        frame["connectionId"] = json!(self.target.connection_id);
        let image = frame
            .as_object_mut()
            .and_then(|frame| frame.remove("base64Data"))
            .filter(|data| data.as_str().is_some_and(|data| !data.is_empty()))
            .ok_or("The captured frame is empty")?;
        let mime = frame["mediaType"]
            .as_str()
            .filter(|mime| matches!(*mime, "image/jpeg" | "image/png"))
            .ok_or("The captured frame has an unsupported image format")?;
        let block = json!({"type":"image","data":image,"mimeType":mime});
        Ok((frame, block))
    }

    async fn act(&self, params: &Value) -> Result<Value, String> {
        let mode = self.scope.permission_mode();
        let mut args = action_args(self.session.id(), params, mode)?;
        let mut plan_args = json!({"sessionId":self.session.id(),"actions":args["actions"]});
        if let Some(capture_id) = args.get("observedCaptureId") {
            plan_args["observedCaptureId"] = capture_id.clone();
        }
        let prepare = renderer_request(
            self.app,
            &self.target.owner,
            "remoteDesktop.prepareActions",
            plan_args,
        );
        let plan = while_current(prepare, || self.current()).await?;
        if plan["ok"] != true {
            return self
                .result(
                    json!({"ok":false,"sessionId":self.session.id(),"completedActions":0,
                "code":plan["code"],"error":plan["error"]}),
                    None,
                )
                .await;
        }
        let high_risk = plan["highRisk"]
            .as_bool()
            .ok_or("Missing desktop risk assessment")?;
        if needs_review(mode, high_risk) {
            let mut review = args.clone();
            review["summary"] = plan["summary"].clone();
            review["highRisk"] = json!(high_risk);
            self.approve("remote_desktop_act", &review).await?;
        }
        self.current()?;
        let run_id = Uuid::new_v4();
        let mut cancel = CancelOnDrop {
            request: self,
            run_id,
            armed: true,
        };
        let mut input = json!({"sessionId":self.session.id(),"actions":args["actions"].take(),
            "highRiskApproved":high_risk,"runId":run_id,"expiresAt":timestamp()+75_000});
        if let Some(capture_id) = args.get("observedCaptureId") {
            input["observedCaptureId"] = capture_id.clone();
        }
        let access = uses_stream(self.session.protocol())
            .then(|| stream::authorize(self.app, self.session.id(), &self.target, true))
            .transpose()?;
        let dispatch = renderer_request(self.app, &self.target.owner, "remoteDesktop.act", input);
        // The key-down may already have dismissed the dialog by the time
        // the connection changes. Reject all old-scope data and never replay.
        let mut outcome = while_current(dispatch, || self.current())
            .await
            .map_err(|_| UNCONFIRMED_ACTION)?;
        cancel.armed = false;
        #[cfg(target_os = "macos")]
        let background = access.as_ref().and_then(stream::Access::background_frames);
        drop(access);
        if outcome["sessionId"] != self.session.id() || !outcome["ok"].is_boolean() {
            return Err(UNCONFIRMED_ACTION.into());
        }
        let mut image = None;
        if outcome["ok"] == true && args["captureAfter"] == true {
            let delay = Duration::from_millis(args["settleMs"].as_u64().unwrap_or(350));
            #[cfg(target_os = "macos")]
            let probe = background.filter(|_| !delay.is_zero());
            let warning = while_current(
                async {
                    #[cfg(target_os = "macos")]
                    let baseline = probe.as_ref().and_then(|frames| frames());
                    sleep(delay).await;
                    #[cfg(target_os = "macos")]
                    if let Some(frames) = probe {
                        return background_capture_warning(
                            frames,
                            baseline.ok_or(UNCONFIRMED_ACTION)?,
                            Duration::from_millis(1100),
                        )
                        .await;
                    }
                    Ok(None::<&str>)
                },
                || self.current(),
            )
            .await
            .map_err(|_| UNCONFIRMED_ACTION)?;
            if let Some(message) = warning {
                outcome["captureWarning"] = json!(message);
            }
            // Never report completed input as a failed action merely because
            // the verification screenshot was unavailable. Replaying can be unsafe.
            match self.frame(&args).await {
                Ok((frame, block)) => {
                    outcome["capture"] = frame;
                    image = Some(block);
                }
                Err(error) => outcome["captureError"] = json!(error),
            }
        }
        self.result(outcome, image)
            .await
            .map_err(|_| UNCONFIRMED_ACTION.into())
    }
}

fn needs_review(mode: PermissionMode, high_risk: bool) -> bool {
    mode == PermissionMode::Confirm || high_risk
}

fn action_args(id: &str, params: &Value, mode: PermissionMode) -> Result<Value, String> {
    if mode == PermissionMode::Observer {
        return Err("Remote desktop control is unavailable in Observer mode".into());
    }
    let actions = params["actions"]
        .as_str()
        .filter(|value| !value.trim().is_empty() && value.len() <= 160 * 1024)
        .ok_or("actions must be a JSON string of 1 to 12 remote desktop actions")?;
    let settle = match params.get("settleMs") {
        Some(value) => value
            .as_f64()
            .ok_or("Invalid settleMs")?
            .round()
            .clamp(0., 3000.) as u64,
        None => 350,
    };
    let quality = match params.get("quality") {
        None => "standard",
        Some(value) => value
            .as_str()
            .filter(|q| matches!(*q, "high" | "standard"))
            .ok_or("Invalid quality")?,
    };
    let mut args = json!({"sessionId":id,"actions":actions,"settleMs":settle,"quality":quality,
        "grid":flag(params,"grid",false)?,"captureAfter":flag(params,"captureAfter",true)?});
    if let Some(capture_id) = params.get("observedCaptureId") {
        args["observedCaptureId"] = json!(
            capture_id
                .as_str()
                .filter(|id| !id.trim().is_empty() && id.len() <= 256)
                .ok_or("Invalid observedCaptureId")?
        );
    }
    Ok(args)
}

// Also runs when the HTTP client disconnects, the listener stops or the
// renderer times out. The opaque run id cannot cancel another caller's batch.
struct CancelOnDrop<'a> {
    request: &'a Request<'a>,
    run_id: Uuid,
    armed: bool,
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.request.app.emit_to(
                &self.request.target.owner,
                VAULT_AGENT_EVENT,
                json!({"op":"remoteDesktop.cancelActions","requestId":Uuid::new_v4(),
                    "params":{"sessionId":self.request.session.id(),"runId":self.run_id}}),
            );
        }
    }
}

pub(super) async fn external(
    app: &AppHandle,
    scope: &Scope,
    tool: &str,
    params: &Value,
) -> Result<Value, String> {
    let revision = scope.privacy_revision();
    let session = select(&connected_desktops(app, scope), params)?;
    let target = target_for(app, "main", session.id(), session.protocol())
        .filter(|target| session.publisher == "main" || target.owner == session.publisher)
        .ok_or("The scoped remote desktop is disconnected")?;
    if let Some(expected) = params.get("connectionId")
        && expected != &json!(target.connection_id)
    {
        return Err("The desktop reconnected. Read the new screen before sending input.".into());
    }
    let request = Request {
        app,
        scope,
        revision,
        session,
        target,
    };
    request.current()?;
    if tool == "remote_desktop_act" {
        return request.act(params).await;
    }
    let mut reviewed =
        json!({"sessionId":request.session.id(),"grid":flag(params, "grid", false)?});
    for field in ["quality", "cropX", "cropY", "cropWidth", "cropHeight"] {
        if let Some(value) = params.get(field) {
            reviewed[field] = value.clone();
        }
    }
    if scope.permission_mode().needs_approval_for_reads() {
        request.approve(tool, &reviewed).await?;
    }
    match request.frame(&reviewed).await {
        Ok((frame, image)) => request.result(frame, Some(image)).await,
        Err(error) => {
            let message = scope.redact(app, json!(error)).await?;
            request.current()?;
            Err(message
                .as_str()
                .unwrap_or("Could not read the remote screen")
                .into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn background_verification_uses_decoded_frames_and_bounds_static_streams() {
        use std::cell::Cell;

        let reads = Cell::new(0_u64);
        let counter = || {
            reads.set(reads.get() + 1);
            Some(5 + reads.get().saturating_sub(1).min(2))
        };
        assert_eq!(
            background_capture_warning(counter, 5, Duration::from_secs(1))
                .await
                .unwrap(),
            None
        );
        assert!(reads.get() >= 4);
        for (frame, warning) in [(5, "No new"), (6, "only new frame")] {
            let result = background_capture_warning(|| Some(frame), 5, Duration::from_millis(1))
                .await
                .unwrap();
            assert!(result.unwrap().contains(warning));
        }
        assert!(
            background_capture_warning(|| None, 5, Duration::ZERO)
                .await
                .is_err()
        );
        assert_eq!(
            background_capture_warning(|| Some(7), 5, Duration::ZERO)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn stale_desktop_requests_release_pending_approvals() {
        let (approve, pending) = tokio::sync::oneshot::channel::<()>();
        let stale = std::cell::Cell::new(false);
        let wait = async {
            stale.set(true);
            pending.await.map_err(|_| "approval closed".to_owned())
        };
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            while_current(wait, || {
                if stale.get() {
                    Err("reconnected".into())
                } else {
                    Ok(())
                }
            }),
        )
        .await
        .expect("a disconnected tab must not wait for the approval timeout");
        assert_eq!(result.unwrap_err(), "reconnected");
        assert!(approve.send(()).is_err());
    }

    #[tokio::test]
    async fn desktop_approval_rechecks_scope_even_when_immediately_ready() {
        let stale = std::cell::Cell::new(false);
        let approve = async {
            stale.set(true);
            Ok(())
        };
        let result = while_current(approve, || {
            if stale.get() {
                Err("changed".into())
            } else {
                Ok(())
            }
        })
        .await;
        assert_eq!(result.unwrap_err(), "changed");
    }

    fn session(id: &str, protocol: &str, connected: bool) -> Session {
        serde_json::from_value(json!({"sessionId":id,"protocol":protocol,"connected":connected}))
            .unwrap()
    }

    #[test]
    fn publishing_one_window_does_not_erase_or_replace_another() {
        use crate::external_mcp::publish_sessions;
        let mut live = Vec::new();
        let main = session("original", "rdp", true);
        let copy = session("copy", "rdp", true);
        publish_sessions(&mut live, "main", vec![main.clone()], false).unwrap();
        publish_sessions(&mut live, "session-window-a", vec![copy.clone()], false).unwrap();
        publish_sessions(&mut live, "main", vec![main.clone()], false).unwrap();
        assert_eq!(live.len(), 2);
        assert!(select(&live, &json!({})).is_err());
        assert_eq!(
            select(&live, &json!({"sessionId":"copy"}))
                .unwrap()
                .publisher,
            "session-window-a"
        );
        assert!(publish_sessions(&mut live, "session-window-a", vec![main], false).is_err());
        assert!(publish_sessions(&mut live, "main", vec![copy], true).is_err());
        assert_eq!(live.len(), 2);
        assert!(
            serde_json::to_value(&live[0])
                .unwrap()
                .get("publisher")
                .is_none()
        );
        publish_sessions(&mut live, "session-window-a", vec![], false).unwrap();
        assert_eq!(select(&live, &json!({})).unwrap().id(), "original");
    }

    #[test]
    fn desktop_extensions_preserve_the_provider_and_never_become_terminal_targets() {
        let protocol = "plugin:example.vendor.viewer.nativeDesktop";
        let mut desktop = session("extended", protocol, true);
        assert!(protocol.len() > 32 && desktop.valid());
        assert_eq!(desktop_plugin_id(protocol), Some("example.vendor.viewer"));
        assert!(desktop.graphical() && uses_stream(protocol));
        assert!(!desktop.can_read_sftp() && !desktop.supports_reviewed_command());
        let live = || {
            Some(DesktopTarget {
                owner: "popup".into(),
                connection_id: Uuid::new_v4(),
            })
        };
        desktop.publisher = "main".into();
        assert!(!listed(&desktop, || None));
        assert!(listed(&desktop, live));
        desktop.publisher = "other".into();
        assert!(!listed(&desktop, live));
        desktop.publisher = "popup".into();
        assert!(listed(&desktop, live));
        assert!(!listed(&desktop, || None));
        let sessions = vec![desktop, session("shell", "plugin:example.shell", true)];
        assert_eq!(select(&sessions, &json!({})).unwrap().protocol(), protocol);
        assert!(select(&sessions, &json!({"sessionId":"shell"})).is_err());
        for bad in [
            "plugin:.nativeDesktop",
            "plugin:example/view.nativeDesktop",
            "plugin:example.viewer.nativedesktop",
            "example.viewer.nativeDesktop",
            "plugin:example.viewer.nativeDesktop.extra",
            "plugin:example..viewer.nativeDesktop",
        ] {
            assert!(!is_desktop_protocol(bad), "{bad}");
        }
        assert!(!session("a", &"x".repeat(33), true).valid());
        assert!(
            !session(
                "b",
                &format!("plugin:example.{}.nativeDesktop", "x".repeat(128)),
                true
            )
            .valid()
        );
    }

    #[test]
    fn desktop_selection_is_scoped_and_unambiguous() {
        let mut sessions = vec![
            session("a", "rdp", true),
            session("b", "vnc", false),
            session("s", "ssh", true),
        ];
        assert_eq!(select(&sessions, &json!({})).unwrap().id(), "a");
        sessions.push(session("live", "sunshine", true));
        assert!(select(&sessions, &json!({})).is_err());
        assert_eq!(
            select(&sessions, &json!({"sessionId":"live"}))
                .unwrap()
                .protocol(),
            "sunshine"
        );
        for bad in [json!("b"), json!("s"), json!(""), Value::Null, json!(1)] {
            assert!(select(&sessions, &json!({"sessionId":bad})).is_err());
        }
        sessions.push(session("z", "vnc", true));
        assert!(select(&sessions, &json!({})).is_err());
        assert_eq!(
            select(&sessions, &json!({"sessionId":"z"})).unwrap().id(),
            "z"
        );
    }

    #[test]
    fn desktop_control_requires_write_access_and_fresh_high_risk_review() {
        use PermissionMode::*;
        let args = json!({"actions":"[{\"type\":\"move\",\"x\":0,\"y\":0}]","highRiskApproved":true,
            "sessionId":"other","runId":"caller","expiresAt":999,"settleMs":4900,"grid":"true"});
        assert!(action_args("a", &args, Observer).is_err());
        assert!(needs_review(Auto, true));
        assert!(needs_review(Confirm, false));
        assert!(!needs_review(Auto, false));
        let filtered = action_args("a", &args, Auto).unwrap();
        assert_eq!(filtered["sessionId"], "a");
        assert_eq!(filtered["settleMs"], 3000);
        assert_eq!(filtered["captureAfter"], true);
        assert_eq!(filtered["grid"], true);
        assert!(filtered.get("observedCaptureId").is_none());
        let mut with_capture = args.clone();
        with_capture["observedCaptureId"] = json!("frame-a");
        assert_eq!(
            action_args("a", &with_capture, Auto).unwrap()["observedCaptureId"],
            "frame-a"
        );
        with_capture["observedCaptureId"] = json!("");
        assert!(action_args("a", &with_capture, Auto).is_err());
        for key in ["highRiskApproved", "runId", "expiresAt"] {
            assert!(filtered.get(key).is_none());
        }
        assert!(action_args("a", &json!({"actions":"[]","captureAfter":"bad"}), Auto).is_err());
    }
}
