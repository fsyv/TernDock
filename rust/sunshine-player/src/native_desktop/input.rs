use super::*;
use terndock_desktop_media::{GAMEPAD_SLOTS, GamepadSink, GamepadState};

fn pad_event(slot: u8, pad: Option<GamepadState>) -> Value {
    let pad = pad.map(|p| {
        json!({
            "buttons":p.buttons, "leftTrigger":p.left_trigger, "rightTrigger":p.right_trigger,
            "leftX":p.left_x, "leftY":p.left_y, "rightX":p.right_x, "rightY":p.right_y
        })
    });
    json!({"type":"input","event":{"type":"gamepad","slot":slot,"pad":pad}})
}

struct PadSender;
impl GamepadSink for PadSender {
    type Error = std::convert::Infallible;
    fn send(&mut self, slot: u8, state: Option<GamepadState>) -> Result<(), Self::Error> {
        write_event(pad_event(slot, state));
        Ok(())
    }
}

pub(super) fn detach_pads() {
    for slot in 0..GAMEPAD_SLOTS {
        write_event(pad_event(slot as u8, None));
    }
}

fn encode(event: InputEvent) -> Value {
    match event {
        InputEvent::MoveAbsolute {
            x,
            y,
            width,
            height,
        } => json!({"type":"moveAbsolute","x":x,"y":y,"width":width,"height":height}),
        InputEvent::MoveRelative { dx, dy } => json!({"type":"moveRelative","dx":dx,"dy":dy}),
        InputEvent::Button { button, pressed } => {
            json!({"type":"button","button":button as u8,"pressed":pressed})
        }
        InputEvent::Scroll { delta, horizontal } => {
            json!({"type":"scroll","delta":delta,"horizontal":horizontal})
        }
        InputEvent::Key {
            virtual_key,
            pressed,
            modifiers,
            flags,
        } => {
            json!({"type":"key","virtualKey":virtual_key,"pressed":pressed,"modifiers":modifiers,"flags":flags})
        }
    }
}

fn send(events: impl IntoIterator<Item = InputEvent>) {
    for event in events {
        write_event(json!({"type":"input","event":encode(event)}));
    }
}

impl Desktop {
    pub(super) fn poll_pads(&mut self) -> bool {
        if !self.input.is_focused() || !self.controls.gamepad {
            return false;
        }
        let changes = self.gamepads.poll();
        if self.gamepads.has_manual_input() {
            self.desktop.preempt();
        }
        let _ = self.gamepads.forward(&mut PadSender, changes);
        true
    }

    pub(super) fn sync_input(&mut self, request: bool) {
        let focused = self.ready
            && !self.controls.view_only
            && !self.released
            && self.active
            && self.visible
            && embedded_input::focused(self.hwnd, request);
        if self.input.is_focused() == focused {
            return;
        }
        send(self.input.focus_changed(focused));
        if !focused {
            self.composing = false;
            self.gamepads.reset();
            self.desktop.release();
            write_event(json!({"type":"input","event":{"type":"release"}}));
        }
        self.update_capture();
    }

    pub(super) fn update_capture(&mut self) {
        let capture = self.input.is_focused() && self.controls.lock_mouse;
        self.confinement.update(capture.then_some(self.hwnd));
        self.window.set_cursor_visible(!capture);
        embedded_input::system_shortcuts(
            self.hwnd,
            self.input.is_focused() && self.controls.remote_keys,
        );
    }

    pub(super) fn configure_input(&mut self) {
        let locked = self.controls.lock_mouse && !self.controls.view_only;
        send(self.input.set_pointer_mode(if locked {
            PointerMode::Locked
        } else {
            PointerMode::Free
        }));
        send(
            self.input
                .set_capture_system_keys(self.controls.remote_keys && !self.controls.view_only),
        );
        self.sync_input(false);
        self.update_capture();
    }

    pub(super) fn release(&mut self) {
        self.released = true;
        self.desktop.release();
        self.sync_input(false);
        write_event(json!({"type":"release"}));
    }

    pub(super) fn relative_motion(&mut self, delta: (f64, f64)) {
        if self.controls.lock_mouse {
            self.sync_input(false);
            if let Some(event) = self.input.relative_moved(delta.0, delta.1) {
                self.desktop.preempt();
                send([event]);
            }
        }
    }

    pub(super) fn window_input(&mut self, event: WindowEvent) {
        self.sync_input(false);
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(event) = self.input.pointer_moved(position.x, position.y) {
                    self.desktop.preempt();
                    send([event]);
                }
            }
            WindowEvent::CursorLeft { .. } => send(self.input.pointer_left()),
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                let Some(button) = MouseButton::from_winit(button) else { return };
                embedded_input::prepare_button(
                    &mut self.input,
                    Some(self.hwnd),
                    button,
                    pressed,
                    self.controls.lock_mouse,
                );
                if pressed {
                    if !self.visible {
                        return;
                    }
                    self.desktop.preempt();
                    if !self.active {
                        write_event(json!({"type":"focus"}));
                        return;
                    }
                    self.released = false;
                    self.sync_input(true);
                    if !self.input.is_focused() {
                        return;
                    }
                }
                send(self.input.button(button, pressed));
                if pressed && button == MouseButton::Left && !self.controls.lock_mouse {
                    surface::position_ime(&self.window, &self.input);
                }
            }
            WindowEvent::MouseWheel { delta, .. } if self.input.is_focused() => {
                self.desktop.preempt();
                send(surface::scroll(&self.input, delta));
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if self.input.is_focused() => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                let pressed = event.state == ElementState::Pressed;
                self.desktop.preempt();
                if self.composing && pressed {
                    return;
                }
                let key = if pressed && event.repeat {
                    self.input.key_repeat(code)
                } else {
                    self.input.key(code, pressed)
                };
                if let Some(key) = key {
                    // Ctrl+Alt+Shift releases the mouse and system key capture locally.
                    if matches!(key, InputEvent::Key { modifiers, .. } if modifiers & 7 == 7)
                        && pressed
                    {
                        self.release();
                        return;
                    }
                    send([key]);
                }
            }
            WindowEvent::Ime(winit::event::Ime::Preedit(text, _)) if self.input.is_focused() => {
                surface::position_ime(&self.window, &self.input);
                self.composing = !text.is_empty();
                self.desktop.preempt();
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) if self.input.is_focused() => {
                self.composing = false;
                self.desktop.preempt();
                if !text.is_empty() && text.len() <= 65536 && !text.contains('\0') {
                    for part in crate::desktop::text_parts(&text) {
                        write_event(json!({"type":"input","event":{"type":"text","text":part}}));
                    }
                }
            }
            WindowEvent::Ime(winit::event::Ime::Disabled) => self.composing = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Offline TD-09 trace. Only synthetic transitions and ordinal numbers
    // reach diagnostics, no coordinates or key/text payloads.
    #[test]
    fn drag_order_through_capture_leave_and_interrupted_focus() {
        let mut input = InputRouter::default();
        input.set_video_rect(VideoRect::new(0., 0., 1282., 722.));
        input.focus_changed(true);
        input.pointer_moved(373., 196.);
        let mut events = input.button(MouseButton::Left, true);
        events.extend(input.pointer_moved(320., 196.));
        events.extend(input.pointer_left());
        events.extend(input.pointer_moved(-1., 196.));
        events.extend(input.focus_changed(false));
        events.extend(input.button(MouseButton::Left, false));
        let summary = events.into_iter().map(encode).enumerate().map(|(i, packet)| {
            let kind = match packet["type"].as_str() {
                Some("moveAbsolute") => "move",
                Some("button") if packet["pressed"] == true => "down",
                Some("button") if packet["pressed"] == false => "up",
                _ => "unknown",
            };
            (i + 1, kind)
        }).collect::<Vec<_>>();
        assert_eq!(summary, [(1, "move"), (2, "down"), (3, "move"), (4, "move"), (5, "up")]);
        assert!(!input.has_active_drag());
    }

    #[test]
    fn controller_slots_and_full_analog_range_are_preserved() {
        let pad = GamepadState {
            buttons: 0x3001,
            left_trigger: 255,
            right_trigger: 0,
            left_x: i16::MIN,
            left_y: i16::MAX,
            right_x: 1,
            right_y: -2,
        };
        assert_eq!(
            pad_event(3, Some(pad)),
            json!({"type":"input","event":{
                "type":"gamepad","slot":3,"pad":{"buttons":12289,"leftTrigger":255,"rightTrigger":0,
                    "leftX":-32768,"leftY":32767,"rightX":1,"rightY":-2}
            }})
        );
        assert_eq!(
            pad_event(3, None),
            json!({"type":"input","event":{"type":"gamepad","slot":3,"pad":null}})
        );
    }

    #[test]
    fn key_flags_and_mouse_codes_are_stable_across_the_bridge() {
        assert_eq!(
            encode(InputEvent::Button {
                button: MouseButton::Right,
                pressed: true
            }),
            json!({"type":"button","button":3,"pressed":true})
        );
        assert_eq!(
            encode(InputEvent::Key {
                virtual_key: 0xa3,
                pressed: false,
                modifiers: 16,
                flags: 1
            }),
            json!({"type":"key","virtualKey":163,"pressed":false,"modifiers":16,"flags":1})
        );
    }
}
