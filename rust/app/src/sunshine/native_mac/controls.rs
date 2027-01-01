use super::{
    Engine, Instant, NativeMac, STANDARD, Sender, Value, error,
    input::{Action, Control, INVALID, MANUAL, QUIET_TIME, STALE, State},
    json,
    native_input::{self, Origin},
};

fn send(sender: &Sender<Value>, event: Value) -> Result<(), String> {
    // A saturated channel must terminate the session rather than lose key-up.
    sender
        .try_send(json!({"type":"input","event":event}))
        .map_err(error)
}

fn forward(
    sender: &Sender<Value>,
    action: &Action,
    size: (u32, u32),
    origin: Origin<'_>,
) -> Result<(), String> {
    native_input::forward(action, size, origin, |packet| {
        sender.try_send(packet).map_err(error)
    })
}

// Keep modifier ownership in the normal manual-input state. WebKit may
// never see the letter's keyup while Command is held, so finish the chord
// in the same worker turn and release only keys introduced here.
fn edit_chord(user: &State, vk: u8, shift: bool, mac_host: bool) -> Vec<Action> {
    let held = |key| user.held.iter().any(|(id, _)| *id == Control::Key(key));
    if !matches!(vk, b'A' | b'C' | b'V' | b'X' | b'Z') || (shift && vk != b'Z') || held(vk) {
        return Vec::new();
    }
    let (base, flag, extended) = if mac_host { (0x5b, 8, 16) } else { (0xa2, 2, 0) };
    let add_base = !held(base) && !held(base + 1);
    let add_shift = shift && !held(0xa0) && !held(0xa1);
    let mut keys = Vec::with_capacity(6);
    let mut key = |vk, down, modifiers| keys.push(Action::Key { vk, down, modifiers });
    let flags = flag | u8::from(shift);
    let held_flags = extended | u8::from(shift && !add_shift);
    if add_base { key(base, true, flag | held_flags); }
    if add_shift { key(0xa0, true, flags); }
    key(vk, true, flags);
    key(vk, false, flags);
    if add_shift { key(0xa0, false, flag); }
    if add_base { key(base, false, held_flags); }
    keys
}

impl NativeMac {
    fn window_key_mode(&self) -> Option<bool> {
        if !(self.focused || self.edit_menu_only) || !self.active || !self.ready || self.config["viewOnly"] != false {
            return None;
        }
        if ["gameWindow", "gameMode", "lockMouse", "rawAppKeys", "remoteKeys"].iter().any(|&k| self.config[k] == true) {
            return self.focused.then_some(true);
        }
        (self.session.view.lock().unwrap().input["nativePluginId"] == "terndock.remote")
            .then_some(false)
    }

    pub(super) fn update_window_keys(&self, capture: Option<u64>) {
        let Some(raw) = self.window_key_mode() else { return };
        self.media.set_window_keys(
            self.focused,
            !raw,
            capture.unwrap_or_default(),
            Some(self.session.window_keys(self.generation, capture)),
        );
    }

    pub(super) fn detach_pad(&mut self) -> Result<(), String> {
        self.pad_active = [false;4];
        for slot in 0..4 {
            send(&self.sender, json!({"type":"gamepad","slot":slot,"pad":null}))?;
        }
        Ok(())
    }

    pub(super) fn release_user(&mut self) -> Result<(), String> {
        if std::mem::take(&mut self.edit_menu_only) || self.focused {
            self.media.set_window_keys(false, false, 0, None);
        }
        self.pad_active = [false;4];
        self.user
            .release(|up| forward(&self.sender, up, (0, 0), Origin::User))?;
        if std::mem::take(&mut self.focused) && self.agent.held.is_empty() {
            send(&self.sender, json!({"type":"release"}))?;
        }
        Ok(())
    }

    pub(super) fn release_agent(&mut self) -> Result<(), String> {
        let origin = Origin::Assistant {
            generation: self.generation,
            request_id: None,
        };
        self.agent
            .release(|up| forward(&self.sender, up, (0, 0), origin))
    }

    pub(super) fn release_all(&mut self) -> Result<(), String> {
        self.release_agent()?;
        self.release_user()
    }

    pub(super) fn preempt(&mut self) -> Result<(), String> {
        let last = self.agent.manual.replace(Instant::now());
        if !self.agent.held.is_empty() || last.is_none_or(|t| t.elapsed() >= QUIET_TIME) {
            self.release_agent()?;
            self.emit(json!({"type":"desktopPreempt","desktopGeneration":self.generation}));
        }
        Ok(())
    }

    pub(super) fn manual(&mut self, event: &Value) -> Result<(), String> {
        if event["type"] == "blur" {
            return self.release_user();
        }
        if self.config["viewOnly"] != false || !self.active {
            return Ok(());
        }
        if event["type"] == "focus" {
            // Re-arm the local Edit menu only. Pointer, pad and ordinary
            // key input still need a new gesture from the original editor.
            let edit_only = event["editOnly"] == true;
            let capture = event["capture"].as_u64();
            if capture.is_some() && (edit_only || self.config["lockMouse"] != true) { return Ok(()); }
            if self.focused && edit_only {
                self.release_user()?;
            } else if capture.is_none() && (self.focused || self.edit_menu_only) && self.edit_menu_only == edit_only {
                // Replacing the monitor mid-press would orphan Escape keyup.
                return Ok(());
            }
            self.edit_menu_only = edit_only;
            self.focused = !self.edit_menu_only;
            self.update_window_keys(capture);
            return Ok(());
        }
        if !self.focused && !(self.edit_menu_only && event["type"] == "editChord") {
            return Ok(());
        }
        if event["type"] == "captureResult" {
            self.session.emit(event.clone());
            return Ok(());
        }
        if event["type"] == "gamepad" && self.config["gamepad"] == true {
            let slot = match event.get("slot") {
                None => 0,
                Some(v) => v.as_u64().filter(|v| *v < 4).ok_or(INVALID)? as usize,
            };
            let pad = &event["pad"];
            if pad.is_null() {
                self.pad_active[slot] = false;
                return send(&self.sender, json!({"type":"gamepad","slot":slot,"pad":null}));
            }
            let buttons = pad["buttons"]
                .as_u64()
                .filter(|&v| v <= u16::MAX as u64)
                .ok_or(INVALID)?;
            let mut active = buttons != 0;
            for key in ["leftTrigger", "rightTrigger"] {
                active |= pad[key].as_u64().filter(|&v| v <= 255).ok_or(INVALID)? > 30;
            }
            for key in ["leftX", "leftY", "rightX", "rightY"] {
                active |= pad[key]
                    .as_i64()
                    .filter(|&v| i16::try_from(v).is_ok())
                    .ok_or(INVALID)?
                    .abs()
                    > 7800;
            }
            if active {
                self.preempt()?;
            }
            self.pad_active[slot] = active;
            return send(&self.sender, json!({"type":"gamepad","slot":slot,"pad":pad}));
        }
        let size = self.size.ok_or(STALE)?;
        if event["type"] == "relative" && self.config["lockMouse"] == true {
            if let Ok((dx, dy)) = serde_json::from_value::<(i16, i16)>(event["delta"].clone()) {
                self.preempt()?;
                send(&self.sender, json!({"type":"moveRelative","dx":dx,"dy":dy}))?;
            }
            return Ok(());
        }
        if event["type"] == "commandTap" {
            let desktop = {
                let view = self.session.view.lock().unwrap();
                let id = &view.input["nativeSurfaceId"];
                id.is_null() || id.as_str().is_some_and(|s| s.starts_with("display:"))
            };
            if desktop && self.config["macHost"] != true && self.user.held.is_empty() {
                self.preempt()?;
                for down in [true, false] {
                    let key = Action::Key { vk: 0x5b, down, modifiers: if down { 24 } else { 16 } };
                    self.user.dispatch(&key, |a| forward(&self.sender, a, size, Origin::User))?;
                }
            }
            return Ok(());
        }
        if event["type"] == "editChord" {
            if self.window_key_mode() == Some(false)
                && let Some(vk) = event["vk"].as_u64().and_then(|n| u8::try_from(n).ok())
            {
                let chord = edit_chord(&self.user, vk, event["shift"] == true, self.config["macHost"] == true);
                if !chord.is_empty() {
                    self.preempt()?;
                    for action in chord {
                        self.user.dispatch(&action, |a| forward(&self.sender, a, size, Origin::User))?;
                    }
                }
            }
            return Ok(());
        }
        if event["type"] == "keyRepeat" {
            let byte = |name: &str| u8::try_from(event[name].as_u64()?).ok();
            if let (Some(vk), Some(modifiers)) = (byte("vk"), byte("modifiers"))
                && let Some(action) = self.user.key_repeat(vk, modifiers)
            {
                self.preempt()?;
                forward(&self.sender, &action, size, Origin::User)?;
            }
            return Ok(());
        }
        if let Ok(action) = Action::parse_native_user(event.clone()) {
            self.preempt()?;
            self.user
                .dispatch(&action, |a| forward(&self.sender, a, size, Origin::User))?;
        }
        Ok(())
    }

    fn operation(&mut self, command: &Value) -> Result<Value, String> {
        if !self.ready || command["desktopGeneration"] != self.generation {
            return Err(STALE.into());
        }
        let size = self.size.ok_or(STALE)?;
        if command["op"] == "release" {
            self.release_agent()?;
            return Ok(json!({"ok":true}));
        }
        if self.config["mcp"] != true
            || !self
                .session
                .desktop
                .owns(command, &self.session.view.lock().unwrap())
        {
            return Err(STALE.into());
        }
        match command["op"].as_str() {
            Some("snapshot") => {
                let png = self.media.snapshot().ok_or(STALE)?;
                Ok(json!({"ok":true,"width":size.0,"height":size.1,"png":STANDARD.encode(png)}))
            }
            Some("input") if self.config["viewOnly"] == false => {
                if self.pad_active.iter().any(|active| *active)
                    || !self.user.held.is_empty()
                    || self.agent.manual.is_some_and(|t| t.elapsed() < QUIET_TIME)
                {
                    return Err(MANUAL.into());
                }
                let action = Action::parse(command["event"].clone())?;
                let request_id = command["requestId"].as_str().ok_or(STALE)?;
                let origin = Origin::Assistant {
                    generation: self.generation,
                    request_id: Some(request_id),
                };
                self.agent
                    .dispatch(&action, |a| forward(&self.sender, a, size, origin))?;
                Ok(json!({"ok":true}))
            }
            _ => Err(INVALID.into()),
        }
    }

    pub(super) fn desktop(&mut self, command: &Value) -> Result<(), String> {
        let mut reply = match self.operation(command) {
            Ok(value) => value,
            Err(reason) => {
                self.release_agent()?;
                // The renderer must distinguish local takeover from a missing
                // host ACK without exposing native error strings to the agent.
                super::input::desktop_failure(reason)
            }
        };
        reply["requestId"] = command["requestId"].clone();
        // Resolve only after all input fragments have passed the supervisor.
        reply["type"] = json!("desktopReply");
        self.sender.try_send(reply).map_err(error)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_edit_menu_shortcuts_are_complete_and_preserve_held_modifiers() {
        let mut user = State::default();
        for vk in [b'A', b'Z', b'C', b'X', b'V'] {
            let keys = edit_chord(&user, vk, false, false);
            assert_eq!(keys.len(), 4);
            assert_eq!(keys[1], Action::Key { vk, down: true, modifiers: 2 });
            for action in keys {
                user.dispatch(&action, |_| Ok(())).unwrap();
            }
            assert!(user.held.is_empty());
        }
        let redo = edit_chord(&user, b'Z', true, false);
        assert_eq!(redo.len(), 6);
        assert_eq!(redo[2], Action::Key { vk: b'Z', down: true, modifiers: 3 });
        for vk in [0xa1, 0xa3] {
            user.dispatch(&Action::Key { vk, down: true, modifiers: 3 }, |_| Ok(())).unwrap();
        }
        let redo = edit_chord(&user, b'Z', true, false);
        assert_eq!(redo.len(), 2);
        for action in redo {
            user.dispatch(&action, |_| Ok(())).unwrap();
        }
        assert_eq!(user.held.len(), 2);
        assert!(edit_chord(&user, b'V', true, false).is_empty());
        assert!(edit_chord(&user, b'Q', false, false).is_empty());
        user.dispatch(&Action::Key { vk: b'A', down: true, modifiers: 3 }, |_| Ok(())).unwrap();
        assert!(edit_chord(&user, b'A', false, false).is_empty());
    }

    #[test]
    fn macos_host_edit_menu_forwards_command_without_releasing_physical_keys() {
        let mut user = State::default();
        for vk in [b'A', b'C', b'X', b'V', b'Z'] {
            let keys = edit_chord(&user, vk, false, true);
            assert_eq!(keys, [
                Action::Key { vk: 0x5b, down: true, modifiers: 24 },
                Action::Key { vk, down: true, modifiers: 8 },
                Action::Key { vk, down: false, modifiers: 8 },
                Action::Key { vk: 0x5b, down: false, modifiers: 16 },
            ]);
        }
        user.dispatch(&Action::Key { vk: 0x5c, down: true, modifiers: 24 }, |_| Ok(())).unwrap();
        let redo = edit_chord(&user, b'Z', true, true);
        assert_eq!(redo.len(), 4);
        assert_eq!(redo[1], Action::Key { vk: b'Z', down: true, modifiers: 9 });
    }
}
