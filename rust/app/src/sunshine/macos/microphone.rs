//! A connection can negotiate an RTSP microphone channel without opening
//! an input device. Only a later button press in that live window can start
//! capture. A saved profile, an approval callback or a reconnect never can.
use super::{Connection, Duration, Instant, Session, Value, json};
#[cfg(test)]
use crate::sunshine::View;
use deskferry_stream::macos_meter::access;
use tauri::WebviewWindow;
use terndock_desktop_media::microphone::Microphone;
use uuid::Uuid;

const FOCUS: &str = "请在已连接的前台窗口开启麦克风，关闭仅观看模式后重试。";
const DEVICE: &str = "请在「系统设置 → 声音 → 输入」中检查麦克风，然后重新开启。";
const DENIED: &str = "请在「系统设置 → 隐私与安全性 → 麦克风」中允许 TernDock 访问。";

// Never resume from a delayed system dialog. The user might already have
// switched windows, replaced the connection or changed the input device.
pub(in crate::sunshine) fn authorize() -> Result<(), &'static str> {
    match access(true) {
        Some(true) => Ok(()),
        Some(false) => Err(DENIED),
        None => Err("请在系统提示中允许麦克风访问，然后再次点击开启。"),
    }
}

use super::{eligible, foreground};

pub(in crate::sunshine) fn dispatch(
    session: &Session,
    window: &WebviewWindow,
    input: &Value,
) -> Result<(), String> {
    let enabled = input["enabled"].as_bool().ok_or("无效的麦克风请求。")?;
    let owner = window.label();
    if enabled && !window.is_focused().unwrap_or(false) {
        return Err(FOCUS.into());
    }
    let view = session.view.lock().unwrap();
    if view.owner != owner || (enabled && !eligible(&view, owner, view.connection_id)) {
        return Err(FOCUS.into());
    }
    session.send(json!({"type":"microphone","enabled":enabled,"owner":owner,"connection":view.connection_id.to_string()}))
}

struct Run {
    capture: Microphone,
    owner: String,
    connection: Uuid,
    next_poll: Instant,
    next_device: Instant,
    last_packet: Instant,
}

#[derive(Default)]
pub(super) struct Forwarding(Option<Run>);

pub(super) fn available(link: &Connection) -> bool {
    link.microphone_info().is_ok_and(|info| info.is_some())
}

fn notify(session: &Session, enabled: bool, error: Option<&str>) {
    let mut status = json!({"type":"microphone","enabled":enabled});
    if let Some(reason) = error {
        status["error"] = json!(reason);
    }
    session.emit(status);
}

impl Forwarding {
    pub(super) fn stop(&mut self, session: &Session, link: &mut Connection, reason: Option<&str>) {
        if self.0.take().is_some() {
            let _ = link.stop_microphone();
            notify(session, false, reason);
        }
    }

    /// true requests a transport restart only. It does not grant capture.
    pub(super) fn request(
        &mut self,
        session: &Session,
        link: &mut Connection,
        msg: &Value,
        attempted: bool,
    ) -> bool {
        if msg["enabled"] != true {
            self.stop(session, link, None);
            return false;
        }
        if self.0.is_some() {
            // A delayed duplicate must not hide the current mute indicator.
            return false;
        }
        let owner = msg["owner"].as_str().unwrap_or_default();
        let Some(id) = msg["connection"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return false;
        };
        if !foreground(session, owner, id) {
            notify(session, false, Some(FOCUS));
            return false;
        }
        if !attempted {
            return true;
        }
        let mut start = || -> Result<Run, &'static str> {
            if !available(link) {
                return Err("主机未接受麦克风通道，请检查 Sunshine 麦克风设置。");
            }
            authorize()?;
            let capture = Microphone::start().map_err(|_| DEVICE)?;
            if !foreground(session, owner, id) || access(false) != Some(true) {
                return Err(FOCUS);
            }
            link.start_microphone()
                .map_err(|_| "主机麦克风通道连接失败。")?;
            Ok(Run {
                capture,
                owner: owner.into(),
                connection: id,
                next_poll: Instant::now(),
                next_device: Instant::now(),
                last_packet: Instant::now(),
            })
        };
        match start() {
            Ok(run) => {
                self.0 = Some(run);
                notify(session, true, None);
            }
            Err(reason) => notify(session, false, Some(reason)),
        }
        false
    }

    pub(super) fn tick(&mut self, session: &Session, link: &mut Connection) {
        let Some(run) = self.0.as_mut() else { return };
        // A 1 kHz mouse can wake the control loop far more often than the
        // 20 ms packet cadence. Focus-loss commands still stop immediately.
        if Instant::now() < run.next_poll {
            return;
        }
        run.next_poll = Instant::now() + Duration::from_millis(10);
        if !foreground(session, &run.owner, run.connection) {
            self.stop(session, link, None);
            return;
        }
        if access(false) != Some(true) {
            self.stop(session, link, Some(DENIED));
            return;
        }
        if !run.capture.is_running()
            || run.last_packet.elapsed() > Duration::from_secs(2)
            || (Instant::now() >= run.next_device && !run.capture.is_default_device())
        {
            self.stop(session, link, Some(DEVICE));
            return;
        }
        if Instant::now() >= run.next_device {
            run.next_device = Instant::now() + Duration::from_millis(250);
        }
        let mut failed = false;
        for packet in run.capture.drain() {
            if link.send_microphone_opus(packet.as_bytes()).is_err() {
                failed = true;
                break;
            }
            run.last_packet = Instant::now();
        }
        if failed {
            self.stop(
                session,
                link,
                Some("麦克风传输已中断，请检查主机连接后重试。"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sunshine::{Layout, Rect};

    #[test]
    fn macos_mic_grant_is_bound_to_a_live_focused_window() {
        let id = Uuid::new_v4();
        let mut view = View {
            ready: true,
            owner: "viewer".into(),
            connection_id: id,
            input: json!({"config":{"viewOnly":false,"microphone":true}}),
            ..Default::default()
        };
        assert!(!eligible(&view, "viewer", id));
        view.layout = Some((
            0,
            Layout {
                visible: true,
                focused: true,
                rect: Rect::default(),
                cutouts: vec![],
            },
        ));
        assert!(eligible(&view, "viewer", id));
        assert!(!eligible(&view, "other", id));
        assert!(!eligible(&view, "viewer", Uuid::new_v4()));
        view.layout.as_mut().unwrap().1.focused = false;
        assert!(!eligible(&view, "viewer", id));
        view.layout.as_mut().unwrap().1.focused = true;
        view.input["config"]["viewOnly"] = json!(true);
        assert!(!eligible(&view, "viewer", id));
    }
}
