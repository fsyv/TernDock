use super::{
    AgentClipboard, AgentClipboardKind, Connection, Duration, Instant, Output, Session, Value,
    error,
    input::{Action, INVALID, MANUAL, QUIET_TIME, STALE, State},
    json,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use deskferry_stream::{AGENT_CLIPBOARD_OUTGOING_LIMIT, GamepadState, Rumble};
use serde::Deserialize;
use std::{
    fs,
    io::Write,
    sync::{Arc, Weak},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Controls {
    user: State,
    agent: State,
    focus: Option<Weak<Output>>,
    pad_active: [bool; 4],
    previous: Option<[u8; 32]>,
    next_poll: Option<Instant>,
}

// A game can update the motors faster than WebKit processes events. Only
// retain the latest command (including zero) for each connected controller.
#[derive(Default)]
pub(super) struct Motors {
    connected: [bool; 4],
    pending: [Option<Rumble>; 4],
}

impl Motors {
    fn connect(&mut self, slot: usize, connected: bool) {
        self.connected[slot] = connected;
        if !connected {
            self.pending[slot] = None;
        }
    }

    pub(super) fn receive(&mut self, effect: Rumble) {
        let slot = usize::from(effect.slot);
        if self.connected.get(slot) == Some(&true) {
            self.pending[slot] = Some(effect);
        }
    }
}

fn pad_slot(event: &Value) -> Result<usize, String> {
    match event.get("slot") {
        None => Ok(0),
        Some(slot) => slot
            .as_u64()
            .filter(|&n| n < 4)
            .map(|n| n as usize)
            .ok_or_else(|| INVALID.into()),
    }
}

fn engaged(pad: GamepadState) -> bool {
    // Match padEngaged in the WebView. Report analog noise to the game, but
    // don't let an idle stick indefinitely preempt a background action.
    pad.buttons != 0
        || pad.left_trigger > 30
        || pad.right_trigger > 30
        || [pad.left_x, pad.left_y, pad.right_x, pad.right_y]
            .into_iter()
            .any(|axis| axis.unsigned_abs() > 7800)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
}

fn digest(text: &str) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, text.as_bytes())
        .as_ref()
        .try_into()
        .expect("SHA-256 length")
}

fn paste_text(session: &Session, msg: &Value) -> Result<String, String> {
    let owner = msg["owner"].as_str().ok_or(STALE)?;
    let id = msg["connection"].as_str().and_then(|s| Uuid::parse_str(s).ok()).ok_or(STALE)?;
    let revision = msg["clipboardRevision"].as_u64().ok_or(STALE)?;
    if !super::foreground(session, owner, id) {
        return Err(STALE.into());
    }
    let text = crate::clipboard::sync_text(Some(revision))?;
    if text.is_empty() || !super::foreground(session, owner, id) {
        return Err("串流窗口或剪贴板已变化，已取消键入。".into());
    }
    Ok(text)
}

fn save_frame(output: &Output) -> Result<String, String> {
    let png = output.surface.snapshot().ok_or(STALE)?;
    let dir = dirs::picture_dir()
        .ok_or("找不到图片目录。")?
        .join("TernDock");
    fs::create_dir_all(&dir).map_err(error)?;
    let file = dir.join(format!("Sunshine-{}.png", Uuid::new_v4()));
    fs::File::create_new(&file)
        .map_err(error)?
        .write_all(&png)
        .map_err(error)?;
    Ok(format!("截图已保存至 {}", file.display()))
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.disarm();
    }
}

impl Controls {
    fn arm(&mut self, session: &Arc<Session>, output: &Arc<Output>, generation: u64, capture: Option<u64>) {
        if self.focus.is_some() && capture.is_none() {
            return;
        }
        self.focus = Some(Arc::downgrade(output));
        // Escape must reach the game before AppKit or WebKit handles it.
        output
            .surface
            .set_window_keys(true, false, capture.unwrap_or_default(), Some(session.window_keys(generation, capture)));
    }

    fn disarm(&mut self) {
        if let Some(output) = self.focus.take().and_then(|owner| owner.upgrade()) {
            output.surface.set_window_keys(false, false, 0, None);
            *output.motors.lock().unwrap() = Motors::default();
        }
    }

    pub(super) fn release(&mut self, link: &mut Connection) -> Result<(), String> {
        self.agent.release(|up| up.send(link, (0, 0)))?;
        self.release_manual(link)
    }

    // A minimized viewer relinquishes local devices, not an independently
    // authorized protocol action running in the background.
    fn release_manual(&mut self, link: &mut Connection) -> Result<(), String> {
        self.disarm();
        self.pad_active = [false; 4];
        self.user.release(|up| up.send(link, (0, 0)))?;
        link.release_gamepads().map_err(error)?;
        self.blur(link);
        Ok(())
    }

    fn blur(&mut self, link: &Connection) {
        self.previous = None;
        self.next_poll = None;
        let _ = link.set_clipboard_owner(false);
    }

    pub(super) fn tick(
        &mut self,
        session: &Arc<Session>,
        link: &Connection,
        output: &Output,
        config: &Value,
    ) -> Result<(), String> {
        if self.agent.expired(Instant::now()) {
            self.agent.release(|up| up.send(link, (0, 0)))?;
            session.notify_player(json!({"type":"desktopPreempt"}));
        }
        if self.focus.is_some() && config["viewOnly"] == false && config["gamepad"] == true {
            let effects = std::mem::take(&mut output.motors.lock().unwrap().pending);
            if config["rumble"] == true {
                for effect in effects.into_iter().flatten() {
                    session.emit(json!({"type":"rumble","slot":effect.slot,
                        "low":effect.low_frequency,"high":effect.high_frequency}));
                }
            }
        }
        if self.focus.is_none() || config["viewOnly"] != false || config["clipboard"] != true {
            output.clipboard.lock().unwrap().take();
            return Ok(());
        }
        if self
            .next_poll
            .is_some_and(|deadline| deadline > Instant::now())
        {
            return Ok(());
        }
        self.next_poll = Some(Instant::now() + Duration::from_millis(250));
        if self.previous.is_none() {
            // Focus establishes a baseline. Never send pre-existing local text
            // or remote changes received before this view had input ownership.
            let Ok(text) = crate::clipboard::sync_text(None) else {
                return Ok(());
            };
            self.previous = Some(digest(&text));
            output.clipboard.lock().unwrap().take();
            let _ = link.set_clipboard_owner(true);
            return Ok(());
        }
        let incoming = output.clipboard.lock().unwrap().take();
        if let Some(text) = incoming {
            let hash = digest(&text);
            if self.previous != Some(hash) && crate::clipboard::write_text(text).is_ok() {
                self.previous = Some(hash);
            }
        } else if let Ok(text) = crate::clipboard::sync_text(None) {
            let hash = digest(&text);
            if self.previous.replace(hash) != Some(hash)
                && !text.is_empty()
                && text.len() <= AGENT_CLIPBOARD_OUTGOING_LIMIT - 10
            {
                let packet = AgentClipboard {
                    kind: AgentClipboardKind::Text,
                    token: 0,
                    bytes: text.as_bytes(),
                };
                if link.send_agent_clipboard(packet).is_err() {
                    session
                        .notify_player(json!({"type":"status","message":"主机未接受剪贴板文本。"}));
                }
            }
        }
        Ok(())
    }

    fn preempt(&mut self, session: &Arc<Session>, link: &Connection) -> Result<(), String> {
        let previous = self.agent.manual.replace(Instant::now());
        if !self.agent.held.is_empty() || previous.is_none_or(|at| at.elapsed() >= QUIET_TIME) {
            self.agent.release(|up| up.send(link, (0, 0)))?;
            session.notify_player(json!({"type":"desktopPreempt"}));
        }
        Ok(())
    }

    fn manual(
        &mut self,
        session: &Arc<Session>,
        link: &mut Connection,
        output: &Arc<Output>,
        generation: u64,
        config: &Value,
        size: (u32, u32),
        event: Value,
    ) -> Result<(), String> {
        if config["viewOnly"] != false {
            return Err("仅观看模式已禁止输入。".into());
        }
        if event["type"] == "blur" || (event["type"] == "focus" && event["editOnly"] == true) {
            return self.release_manual(link);
        }
        if event["type"] == "focus" {
            let capture = event["capture"].as_u64();
            if capture.is_some() && config["lockMouse"] != true { return Ok(()); }
            self.arm(session, output, generation, capture);
            return Ok(());
        }
        if event["type"] == "captureResult" {
            if self.focus.is_some() {
                session.emit(event);
            }
            return Ok(());
        }
        if self.focus.is_none() {
            return Ok(());
        }
        if event["type"] != "gamepad" {
            self.preempt(session, link)?;
        }
        match event["type"].as_str() {
            Some("gamepad") if config["gamepad"] == true => {
                let slot = pad_slot(&event)?;
                let pad: Option<Pad> =
                    serde_json::from_value(event["pad"].clone()).map_err(error)?;
                let state = pad.map(|p| GamepadState {
                    buttons: p.buttons,
                    left_trigger: p.left_trigger,
                    right_trigger: p.right_trigger,
                    left_x: p.left_x,
                    left_y: p.left_y,
                    right_x: p.right_x,
                    right_y: p.right_y,
                });
                self.pad_active[slot] = state.is_some_and(engaged);
                if self.pad_active[slot] {
                    self.preempt(session, link)?;
                }
                output.motors.lock().unwrap().connect(slot, state.is_some());
                link.send_gamepad(slot as u8, state).map_err(error)
            }
            Some("relative") if config["lockMouse"] == true => {
                let (dx, dy): (i16, i16) =
                    serde_json::from_value(event["delta"].clone()).map_err(error)?;
                link.mouse_move(dx, dy).map_err(error)
            }
            Some("commandTap") => {
                if self.user.held.is_empty() {
                    for down in [true, false] {
                        self.user.dispatch(&Action::Key { vk: 0x5b, down, modifiers: if down { 24 } else { 16 } },
                            |a| a.send(link, size))?;
                    }
                }
                Ok(())
            }
            Some("keyRepeat") => {
                let byte = |name: &str| u8::try_from(event[name].as_u64()?).ok();
                if let (Some(vk), Some(modifiers)) = (byte("vk"), byte("modifiers"))
                    && let Some(action) = self.user.key_repeat(vk, modifiers)
                {
                    action.send(link, size)?;
                }
                Ok(())
            }
            _ => self
                .user
                .dispatch(&Action::parse_native_user(event)?, |action| {
                    action.send(link, size)
                }),
        }
    }

    fn desktop(
        &mut self,
        link: &Connection,
        output: &Output,
        cfg: &Value,
        size: (u32, u32),
        mut command: Value,
    ) -> Result<Value, String> {
        match command["op"].as_str() {
            Some("release") => self.agent.release(|up| up.send(link, (0, 0)))?,
            Some("snapshot") => {
                let png = output.surface.snapshot().ok_or(STALE)?;
                return Ok(
                    json!({"ok":true,"png":STANDARD.encode(png),"width":size.0,"height":size.1}),
                );
            }
            Some("input") => {
                if cfg["viewOnly"] != false {
                    return Err("仅观看模式已禁止输入。".into());
                }
                if self.pad_active.contains(&true)
                    || !self.user.held.is_empty()
                    || self
                        .agent
                        .manual
                        .is_some_and(|at| at.elapsed() < QUIET_TIME)
                {
                    return Err(MANUAL.into());
                }
                self.agent
                    .dispatch(&Action::parse(command["event"].take())?, |action| {
                        action.send(link, size)
                    })?;
            }
            _ => return Err(INVALID.into()),
        }
        Ok(json!({"ok":true}))
    }

    pub(super) fn command(
        &mut self,
        session: &Arc<Session>,
        link: &mut Connection,
        output: &Arc<Output>,
        black: &mut deskferry_stream::BlackWatch,
        cfg: &Value,
        generation: u64,
        size: (u32, u32),
        mut msg: Value,
    ) -> Result<(), String> {
        let targeting_current = msg["desktopGeneration"] == generation;
        let result = match msg["type"].as_str() {
            Some("focus") => {
                if msg["active"] != true {
                    self.release_manual(link)?;
                }
                // Visible layout alone must never begin local clipboard sync.
                // A click in the video surface grants focus explicitly.
                return Ok(());
            }
            Some("release") => {
                self.release(link)?;
                if msg["quiet"] != true {
                    session.notify_player(json!({"type":"release"}));
                }
                return Ok(());
            }
            Some("shortcut") if cfg["viewOnly"] == false => {
                let owner = msg["owner"].as_str().ok_or(STALE)?;
                let connection = msg["connection"].as_str().and_then(|id| Uuid::parse_str(id).ok()).ok_or(STALE)?;
                if !super::foreground(session, owner, connection) { return Ok(()); }
                let chord = msg["chord"].as_str().ok_or(INVALID)?;
                let keys = super::super::native::shortcuts::keys(chord, true, false).ok_or(INVALID)?;
                self.release(link)?;
                self.preempt(session, link)?;
                let mut flags = 0;
                for (vk, down) in keys.iter().map(|k| (*k, true)).chain(keys.iter().rev().map(|k| (*k, false))) {
                    let bit = match vk { 0xa0 => 1, 0xa2 => 2, 0xa4 => 4, 0x5b => 8, _ => 0 };
                    if down { flags |= bit; } else { flags &= !bit; }
                    let modifiers = flags | if vk == 0x5b { 16 } else { 0 };
                    let action = Action::Key { vk: vk as u8, down, modifiers };
                    self.user.dispatch(&action, |a| a.send(link, size))?;
                }
                return Ok(());
            }
            Some("screenshot") => save_frame(output),
            Some("manualInput") if targeting_current => {
                let event = msg["event"].take();
                if event["type"] == "releaseCapture" {
                    self.release_manual(link)?;
                    session.notify_player(json!({"type":"release"}));
                    return Ok(());
                }
                let wake = self.focus.is_some() && black.confirmed()
                    && matches!(event["type"].as_str(), Some("move" | "relative" | "key" | "button"));
                if let Err(reason) =
                    self.manual(session, link, output, generation, cfg, size, event)
                {
                    self.release(link)?;
                    session.notify_player(json!({"type":"release"}));
                    session.notify_player(json!({"type":"status","message":reason}));
                } else if wake {
                    black.note_input();
                }
                return Ok(());
            }
            Some("paste" | "ctrlAltDel") if cfg["viewOnly"] == false => {
                self.preempt(session, link)?;
                if msg["type"] == "paste" {
                    let text = paste_text(session, &msg);
                    text.and_then(|text| Action::parse(json!({"type":"text","text":text})))
                        .and_then(|event| event.send(link, size))
                        .map(|_| "已键入剪贴板文本。".into())
                } else {
                    for (vk, down, modifiers) in [
                        (0xa2, true, 2),
                        (0xa4, true, 6),
                        (0x2e, true, 22),
                        (0x2e, false, 22),
                        (0xa4, false, 2),
                        (0xa2, false, 0),
                    ] {
                        self.user.dispatch(
                            &Action::Key {
                                vk,
                                down,
                                modifiers,
                            },
                            |action| action.send(link, size),
                        )?;
                    }
                    return Ok(());
                }
            }
            Some("desktopRequest") => {
                if msg["op"] != "release"
                    && !session.desktop.owns(&msg, &session.view.lock().unwrap())
                {
                    return Ok(());
                }
                let id = msg["requestId"].take();
                let result = if targeting_current {
                    self.desktop(link, output, cfg, size, msg)
                } else {
                    Err(STALE.into())
                };
                if result.is_err() {
                    self.agent.release(|up| up.send(link, (0, 0)))?;
                }
                let mut reply = result.unwrap_or_else(super::input::desktop_failure);
                reply["requestId"] = id;
                session.desktop.resolve(reply);
                return Ok(());
            }
            _ => return Ok(()),
        };
        session.notify_player(json!({"type":"status","message":result.unwrap_or_else(|e|e)}));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_gamepad_slots_noise_and_feedback_are_independent() {
        assert_eq!(pad_slot(&json!({})), Ok(0));
        assert_eq!(pad_slot(&json!({"slot":3})), Ok(3));
        for invalid in [json!(-1), json!(4), json!("0"), Value::Null] {
            assert!(pad_slot(&json!({"slot": invalid})).is_err());
        }
        let mut pad = GamepadState {
            left_x: -7800,
            right_trigger: 30,
            ..Default::default()
        };
        assert!(!engaged(pad));
        pad.left_x = i16::MIN;
        assert!(engaged(pad));

        let mut motors = Motors::default();
        let run = Rumble {
            slot: 3,
            low_frequency: 100,
            high_frequency: 0,
        };
        let stop = Rumble {
            low_frequency: 0,
            ..run
        };
        motors.receive(run);
        motors.receive(Rumble { slot: 255, ..run });
        assert_eq!(motors.pending, [None; 4]);
        motors.connect(3, true);
        motors.receive(run);
        motors.receive(stop);
        assert_eq!(motors.pending, [None, None, None, Some(stop)]);
        motors.receive(run);
        motors.connect(3, false);
        motors.connect(3, true);
        assert_eq!(motors.pending, [None; 4]);
    }

    #[test]
    fn macos_input_clamps_to_pixel_edges_and_releases_owned_buttons() {
        use super::super::input::axis;
        assert_eq!(axis(1000., 3840), 3839);
        assert_eq!(axis(500., 2160), 1080);
        assert!(Action::parse(json!({"type":"move","x":-1,"y":0})).is_err());
        let mut held = State::default();
        held.dispatch(
            &Action::Button {
                button: 1,
                down: true,
            },
            |_| Ok(()),
        )
        .unwrap();
        held.release(|action| {
            assert_eq!(
                action,
                &Action::Button {
                    button: 1,
                    down: false
                }
            );
            Ok(())
        })
        .unwrap();
        assert!(held.held.is_empty());
    }
}
