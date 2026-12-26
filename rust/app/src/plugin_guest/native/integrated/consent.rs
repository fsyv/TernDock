//! A modal in Settings is preferred. Without it, a fresh local window can
//! review exactly one offer. It has no access to settings or other offers.
use super::*;
use std::time::Instant;
use tokio::sync::oneshot;

use tauri::{PhysicalPosition, PhysicalRect, PhysicalSize};

// RDP can shrink the work area after Settings opened. Leave a manually
// positioned window alone and use the separate prompt if it would clip.
pub(super) fn can_review_in_settings(window: &tauri::WebviewWindow) -> bool {
    if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(true) {
        return false;
    }
    let (Ok(Some(monitor)), Ok(pos), Ok(size)) = (
        window.current_monitor(), window.inner_position(), window.inner_size()
    ) else { return false };
    fits_work_area(pos, size, monitor.work_area())
}

fn fits_work_area(
    pos: PhysicalPosition<i32>, size: PhysicalSize<u32>, area: &PhysicalRect<i32, u32>,
) -> bool {
    let within = |start: i32, length: u32, origin: i32, available: u32| {
        length > 0 && start >= origin
            && i64::from(start) + i64::from(length) <= i64::from(origin) + i64::from(available)
    };
    within(pos.x, size.width, area.position.x, area.size.width)
        && within(pos.y, size.height, area.position.y, area.size.height)
}

const GONE: &str = "连接请求已结束";
const REVIEW: Duration = Duration::from_secs(88);

#[derive(Default, Clone)]
pub(super) struct Slot(Arc<Mutex<Option<Offer>>>);

struct Offer {
    label: String,
    event: Value,
    expires: Instant,
    reply: oneshot::Sender<Value>,
}

impl Offer {
    fn matches(&self, label: &str, command: &Value) -> bool {
        self.label == label && self.expires > Instant::now()
            && match command["type"].as_str() {
                Some("review" | "deny") => true,
                Some("approve") => command["peerId"] == self.event["peerId"]
                    && command["code"] == self.event["code"]
                    && command["code"].is_string() && command["peerId"].is_string(),
                _ => false,
            }
    }
}

pub(super) struct Prompt {
    window: tauri::WebviewWindow,
    slot: Slot,
    pub(super) response: oneshot::Receiver<Value>,
}

impl Drop for Prompt {
    fn drop(&mut self) {
        self.slot.cancel(self.window.label());
        let _ = self.window.destroy();
    }
}

impl Slot {
    fn cancel(&self, label: &str) {
        let mut slot = self.0.lock().unwrap();
        if slot.as_ref().is_some_and(|offer| offer.label == label) {
            slot.take();
        }
    }

    pub(super) fn open(&self, app: &AppHandle, event: &Value) -> Option<Prompt> {
        let label = format!("host-consent-{}", Uuid::new_v4());
        let (reply, response) = oneshot::channel();
        let expires = Instant::now() + REVIEW;
        // Register before navigation. Neither the URL nor the window title
        // ever contains a code, a network address or a peer identifier.
        *self.0.lock().unwrap() = Some(Offer {
            label: label.clone(), event: event.clone(), expires, reply,
        });
        let Ok(window) = crate::desktop_window(app, &label, "index.html#/host-consent")
            .title("TernDock · TD Host").decorations(true).center()
            .inner_size(540., 620.).min_inner_size(340., 310.)
            .prevent_overflow_with_margin(tauri::LogicalSize::new(16.0, 24.0))
            .focused(false).visible(false).build() else {
                self.cancel(&label);
                return None;
            };
        let slot = self.clone();
        window.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Destroyed) { slot.cancel(&label); }
        });
        Some(Prompt { window, slot: self.clone(), response })
    }
}

#[tauri::command]
pub(crate) async fn native_host_consent(window: tauri::WebviewWindow, command: Value) -> Result<Value, String> {
    let label = window.label();
    if !label.starts_with("host-consent-") || command.to_string().len() > 4096 {
        return Err(GONE.into());
    }
    window.state::<AppLock>().require_unlocked()?;
    let kind = field(&command, "type")?;
    if kind == "approve" {
        if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(true) {
            return Err(GONE.into());
        }
        validate("NativeDesktopGrant", &command["permissions"])?;
    }
    let payload = {
        let plugins = window.state::<Plugins>();
        let state = plugins.native.state.lock().unwrap();
        let mut review = None;
        for host in state.hosts.values() {
            let mut slot = host.consent.0.lock().unwrap();
            let Some(offer) = slot.as_ref().filter(|offer| offer.matches(label, &command)) else { continue };
            if kind == "review" {
                review = Some(json!({"event":offer.event,
                    "remainingMs":offer.expires.saturating_duration_since(Instant::now()).as_millis()}));
                break;
            }
            let offer = slot.take().ok_or(GONE)?;
            offer.reply.send(command).map_err(|_| GONE)?;
            return Ok(Value::Null);
        }
        review.ok_or(GONE)?
    };
    window.show().map_err(|e| e.to_string())?;
    let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_avoids_the_taskbar_after_rdp_resizes_and_handles_an_offset_monitor() {
        let mut area = PhysicalRect {
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(2532, 1086),
        };
        let settings = PhysicalPosition::new(210, 0);
        assert!(!fits_work_area(settings, PhysicalSize::new(1960, 1200), &area));
        assert!(fits_work_area(settings, PhysicalSize::new(1960, 1086), &area));
        area.position = PhysicalPosition::new(-2532, 96);
        assert!(fits_work_area(area.position, area.size, &area));
        assert!(!fits_work_area(PhysicalPosition::new(-2532, 95), area.size, &area));
        assert!(!fits_work_area(PhysicalPosition::new(-2531, 96), area.size, &area));
    }

    #[test]
    fn only_current_window_can_answer_the_exact_offer_once() {
        let (reply, mut response) = oneshot::channel();
        let mut offer = Offer {
            label: "first".into(), expires: Instant::now()+REVIEW,
            event: json!({"peerId":"a","code":"012345"}), reply,
        };
        let decision = json!({"type":"approve","peerId":"a","code":"012345"});
        assert!(offer.matches("first",&decision));
        assert!(!offer.matches("second",&decision));
        assert!(!offer.matches("first",&json!({"type":"listen"})));
        assert!(!offer.matches("first",&json!({"type":"approve","peerId":"a","code":"000000"})));
        assert!(!offer.matches("first",&json!({"type":"approve","peerId":"b","code":"012345"})));
        offer.expires = Instant::now();
        assert!(!offer.matches("first",&decision));
        let slot = Slot::default();
        *slot.0.lock().unwrap() = Some(offer);
        slot.cancel("stale");
        assert!(slot.0.lock().unwrap().is_some());
        slot.cancel("first");
        assert!(matches!(response.try_recv(),Err(oneshot::error::TryRecvError::Closed)));
    }
}
