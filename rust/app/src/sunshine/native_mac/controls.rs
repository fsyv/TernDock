use super::{
    Engine, Instant, NativeMac, STANDARD, Sender, Value, error,
    input::{self, Action, INVALID, MANUAL, QUIET_TIME, STALE},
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

impl NativeMac {
    pub(super) fn detach_pad(&mut self) -> Result<(), String> {
        self.pad_active = [false;4];
        for slot in 0..4 {
            send(&self.sender, json!({"type":"gamepad","slot":slot,"pad":null}))?;
        }
        Ok(())
    }

    pub(super) fn release_user(&mut self) -> Result<(), String> {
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
            self.focused = true;
            return Ok(());
        }
        if !self.focused {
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
                json!({"ok":false,"error":reason})
            }
        };
        reply["requestId"] = command["requestId"].clone();
        // Resolve only after all input fragments have passed the supervisor.
        reply["type"] = json!("desktopReply");
        self.sender.try_send(reply).map_err(error)
    }
}
