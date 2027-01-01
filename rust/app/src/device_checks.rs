//! Short foreground checks in the main host editor. These commands are not
//! part of a remote session or plugin API. Only levels and button states
//! leave this worker, never audio samples.
use crate::app_lock::AppLock;
use serde_json::{Value, json};
use std::{
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};
use tauri::{Manager, WebviewWindow, ipc::Channel};
#[cfg(windows)]
use std::sync::mpsc::{self, Receiver, SyncSender};
#[cfg(windows)]
use terndock_desktop_media::{GAMEPAD_SLOTS, GamepadState, Rumble, gamepad::Gamepads};

const DURATION: Duration = Duration::from_secs(15);
static CHECK: Mutex<Option<Check>> = Mutex::new(None);

struct Check {
    id: u32,
    #[cfg(windows)]
    vibration: Option<SyncSender<u8>>,
    stopped: bool,
}

struct Lease;
impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut check) = CHECK.lock() {
            *check = None;
        }
    }
}

fn allowed(window: &WebviewWindow) -> bool {
    window.label() == "main" && window.state::<AppLock>().require_unlocked().is_ok()
        && window.is_focused().unwrap_or(false)
}

fn current(window: &WebviewWindow, until: Instant) -> bool {
    Instant::now() < until && allowed(window) &&
        CHECK.lock().is_ok_and(|active| active.as_ref().is_some_and(|check| !check.stopped))
}

#[tauri::command]
pub(crate) async fn check_local_device(
    window: WebviewWindow, id: u32, device: String, output: Channel<Value>,
) -> Result<(), &'static str> {
    // On macOS a gamepad is sampled via the same WebKit API as live play.
    if !allowed(&window) || !(device == "microphone" || cfg!(windows) && device == "gamepad") {
        return Err("unavailable");
    }
    #[cfg(windows)]
    let (sender, receiver) = mpsc::sync_channel(1);
    let lease = {
        let mut check = CHECK.lock().map_err(|_| "busy")?;
        if check.is_some() { return Err("busy"); }
        *check = Some(Check {
            id,
            #[cfg(windows)]
            vibration: (device == "gamepad").then_some(sender),
            stopped: false,
        });
        Lease
    };
    let until = Instant::now() + DURATION;
    tauri::async_runtime::spawn_blocking(move || {
        let _lease = lease;
        if !current(&window, until) { return Ok(()); }
        #[cfg(windows)]
        if device == "gamepad" {
            return check_gamepads(&window, &output, receiver, until);
        }
        check_microphone(&window, &output, until)
    }).await.map_err(|_| "unavailable")?
}

// A missing slot means Stop. Accept it on blur/lock too. Motor tests only
// run on the active gamepad check, for a fixed short pulse at low intensity.
#[tauri::command]
pub(crate) fn control_local_check(
    window: WebviewWindow, id: u32, slot: Option<u8>,
) -> Result<(), &'static str> {
    if window.label() != "main" || slot.is_some() && !allowed(&window) {
        return Err("unavailable");
    }
    let mut active = CHECK.lock().map_err(|_| "unavailable")?;
    let Some(check) = active.as_mut().filter(|c| c.id == id && !c.stopped) else {
        return Err("unavailable");
    };
    match slot {
        None => check.stopped = true,
        #[cfg(windows)]
        Some(slot) if usize::from(slot) < GAMEPAD_SLOTS =>
            check.vibration.as_ref().ok_or("unavailable")?.try_send(slot).map_err(|_| "busy")?,
        _ => return Err("unavailable"),
    }
    Ok(())
}

#[cfg(windows)]
fn check_microphone(
    window: &WebviewWindow, output: &Channel<Value>, until: Instant,
) -> Result<(), &'static str> {
    netcatty_windows_webview::input_meter::observe_default_input(|name, peak| {
        if !current(window, until) { return false; }
        let percent = (peak.clamp(0.0, 1.0) * 100.0).round() as u8;
        if output.send(json!({"name":name, "level":percent})).is_err() { return false; }
        thread::sleep(Duration::from_millis(65));
        true
    }).map_err(|_| "microphone")
}

#[cfg(target_os = "macos")]
fn check_microphone(
    window: &WebviewWindow, output: &Channel<Value>, until: Instant,
) -> Result<(), &'static str> {
    use deskferry_stream::macos_meter::{Meter, access};
    let active = || current(window, until);
    let wait = || thread::sleep(Duration::from_millis(65));
    if !wait_for_access(active, access, wait)? { return Ok(()); }
    let meter = Meter::open().ok_or("microphone")?;
    while active() {
        let Some(level) = meter.level() else {
            return Err(if access(false) == Some(false) { "mic-permission" } else { "microphone" });
        };
        if output.send(json!({"name":meter.name(), "level":level})).is_err() { break; }
        wait();
    }
    Ok(()) // Meter::drop stops the capture session on every exit path.
}

// A system permission dialog may outlive the window, the check, or the
// unlocked vault. Never start a microphone because of a late reply.
#[cfg(any(target_os = "macos", test))]
fn wait_for_access(
    mut active: impl FnMut() -> bool, mut access: impl FnMut(bool) -> Option<bool>, wait: impl Fn(),
) -> Result<bool, &'static str> {
    let mut request = true;
    while active() {
        match access(request) {
            Some(true) => return Ok(active()),
            Some(false) => return Err("mic-permission"),
            None => { request = false; wait(); }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::wait_for_access;

    #[test]
    fn macos_meter_requests_once_and_honors_permission_and_cancellation() {
        let mut prompts = Vec::new();
        let granted = wait_for_access(|| true, |prompt| {
            prompts.push(prompt);
            (prompts.len() == 3).then_some(true)
        }, || {});
        assert_eq!(granted, Ok(true));
        assert_eq!(prompts, [true, false, false]);
        assert_eq!(wait_for_access(|| true, |_| Some(false), || panic!()), Err("mic-permission"));
        assert_eq!(wait_for_access(|| false, |_| panic!(), || panic!()), Ok(false));
        let mut focused = [true, false].into_iter();
        assert_eq!(wait_for_access(|| focused.next().unwrap(), |_| Some(true), || panic!()), Ok(false));
    }
}

#[cfg(windows)]
fn check_gamepads(
    window: &WebviewWindow, output: &Channel<Value>, vibration: Receiver<u8>, until: Instant,
) -> Result<(), &'static str> {
    let mut pads = Gamepads::default();
    let mut states = [None::<GamepadState>; GAMEPAD_SLOTS];
    let mut pulse: Option<(u8, Instant)> = None;
    let mut changed = true;
    while current(window, until) {
        for change in pads.poll() {
            states[usize::from(change.slot)] = change.state;
            pads.acknowledge(change);
            changed = true;
        }
        if changed {
            let controllers: Vec<_> = states.iter().enumerate().filter_map(|(slot, state)| {
                state.map(|s| json!({"slot":slot,"buttons":s.buttons,
                    "triggers":[s.left_trigger,s.right_trigger],
                    "axes":[s.left_x,s.left_y,s.right_x,s.right_y]}))
            }).collect();
            if output.send(json!({"controllers":controllers})).is_err() { break; }
            changed = false;
        }
        if let Some((slot, end)) = pulse {
            if Instant::now() >= end {
                pads.rumble(Rumble { slot, low_frequency: 0, high_frequency: 0 })
                    .map_err(|_| "vibration")?;
                pulse = None;
            }
        } else if let Ok(slot) = vibration.try_recv()
            && states[usize::from(slot)].is_some() {
            pads.rumble(Rumble { slot, low_frequency: 18_000, high_frequency: 12_000 })
                .map_err(|_| "vibration")?;
            pulse = Some((slot, Instant::now() + Duration::from_millis(250)));
        }
        thread::sleep(Duration::from_millis(32));
    }
    // Gamepads::drop stops motors, including early exit on blur, app lock,
    // cancelled checks, device loss, or a dropped channel.
    Ok(())
}
