//! A successful pipe write only means the player has been sent an edit.
//! Publish a new snapshot to the UI and vault only after the player accepts it.
use super::{AppLock, Manager, Session, View, WebviewWindow};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;

type Reply = oneshot::Sender<Result<(), String>>;

pub(super) struct Pending {
    id: Uuid,
    save: bool,
    input: Value,
    reply: Reply,
}

pub(super) async fn apply(
    session: &Session,
    window: &WebviewWindow,
    save: bool,
    input: Value,
) -> Result<(), String> {
    if input["hostId"] != session.host_id
        || !input["config"].is_object()
        || !input["preferences"].is_object()
    {
        return Err("主机配置无效".into());
    }
    // Reject unsupported profiles before enqueuing on the connection shared
    // by sibling views or changing the view's last accepted preferences.
    if session.adapter.is_some() {
        super::native::profile::validate(&input["config"])?;
    }
    // Do not let a vault sync or a second window race the current edit.
    // Placement, manual input and screenshots use independent paths.
    let _gate = session.configure_gate.lock().await;
    window.state::<AppLock>().require_unlocked()?;
    let (reply, mut response) = oneshot::channel();
    {
        let mut view = session.view.lock().unwrap();
        if view.stopped
            || (view.owner != window.label() && (save || session.root != window.label()))
        {
            return Err("串流窗口已变更，请在当前窗口重新设置。".into());
        }
        if !save
            && view.input["config"] == input["config"]
            && view.input["preferences"] == input["preferences"]
        {
            return Ok(());
        }
        let id = Uuid::new_v4();
        session.send(json!({"type":"configure","requestId":id,"config":input["config"]}))?;
        // The reader needs the same view lock, so even an immediate reply
        // cannot arrive before its waiter is registered.
        view.pending_config = Some(Pending {
            id,
            save,
            input,
            reply,
        });
    }
    let result = match timeout(Duration::from_secs(10), &mut response).await {
        Ok(result) => result,
        Err(_) => {
            if session.view.lock().unwrap().pending_config.take().is_some() {
                return Err("播放器未确认设置，请检查当前画面后重试或重新连接。".into());
            }
            // The reader already took the request and is publishing its event.
            response.await
        }
    };
    result.map_err(|_| "串流已断开，设置未确认。".to_owned())?
}

// Called by the ordered stdout reader, before any subsequent rollback patch.
pub(super) fn resolve(session: &Session, event: Value) {
    let accepted = {
        let mut view = session.view.lock().unwrap();
        accept(&mut view, &event)
    };
    if let Some((reply, result)) = accepted {
        let _ = reply.send(result.and_then(|notification| {
            session
                .emit_checked(notification)
                .map_err(|err| format!("播放器已接受设置，但无法通知窗口，请重新连接确认。{err}"))
        }));
    }
}

fn accept(view: &mut View, event: &Value) -> Option<(Reply, Result<Value, String>)> {
    let id = Uuid::parse_str(event["requestId"].as_str()?).ok()?;
    if view.stopped || view.pending_config.as_ref()?.id != id {
        return None;
    }
    let Pending {
        save,
        mut input,
        reply,
        ..
    } = view.pending_config.take()?;
    if event["ok"] != true {
        let reason = event["error"].as_str().unwrap_or("播放器未接受串流设置。");
        return Some((reply, Err(reason.to_owned())));
    }
    view.input["config"] = input["config"].take();
    view.input["preferences"] = input["preferences"].take();
    #[cfg(target_os = "macos")]
    if save && input["adjustMix"] == true
        && let Some(mix) = super::native_mac::AppMix::for_view(view)
        && view.adapter_grant.as_ref().is_some_and(|g| g["permissions"]["sound"] == true)
    {
        mix.accept(&view.input["config"], &input["patch"]);
    }
    let notification = json!({
        "type":"config", "save":save,
        "config":view.input["preferences"], "patch":input["patch"],
    });
    Some((reply, Ok(notification)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(view: &mut View, volume: u32, save: bool) -> Uuid {
        let id = Uuid::new_v4();
        let input = json!({"config":{"volume":volume},"preferences":{"volume":volume},"patch":{"volume":volume}});
        view.pending_config = Some(Pending {
            id,
            save,
            input,
            reply: oneshot::channel().0,
        });
        id
    }

    #[test]
    fn only_the_matching_ack_can_commit_the_current_preferences() {
        let mut view = View {
            input: json!({"hostId":"test"}),
            ..View::default()
        };
        let old = edit(&mut view, 10, true);
        let current = edit(&mut view, 20, true);
        assert!(accept(&mut view, &json!({"requestId":old,"ok":true})).is_none());
        assert!(view.input["config"].is_null());
        let ack = json!({"requestId":current,"ok":true});
        let (_, notification) = accept(&mut view, &ack).unwrap();
        assert_eq!(
            notification.unwrap(),
            json!({"type":"config","config":{"volume":20},"patch":{"volume":20},"save":true})
        );
        assert_eq!(view.input["preferences"]["volume"], 20);
        assert_eq!(view.input["config"]["volume"], 20);
        assert!(accept(&mut view, &ack).is_none());
    }

    #[test]
    fn refusal_timeout_and_shutdown_do_not_overwrite_the_last_confirmed_value() {
        let mut view = View {
            input: json!({}),
            ..View::default()
        };
        let sync = edit(&mut view, 15, false);
        let (_, notification) = accept(&mut view, &json!({"requestId":sync,"ok":true})).unwrap();
        assert_eq!(notification.unwrap()["save"], false);
        let invalid = edit(&mut view, 120, true);
        let err = json!({"requestId":invalid,"ok":false,"error":"invalid"});
        assert_eq!(accept(&mut view, &err).unwrap().1.unwrap_err(), "invalid");
        let late = edit(&mut view, 25, true);
        view.pending_config.take();
        assert!(accept(&mut view, &json!({"requestId":late,"ok":true})).is_none());
        let stopped = edit(&mut view, 35, true);
        view.stopped = true;
        assert!(accept(&mut view, &json!({"requestId":stopped,"ok":true})).is_none());
        assert_eq!(view.input["preferences"]["volume"], 15);
    }
}
