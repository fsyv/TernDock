use super::*;
use terndock_desktop_media::{GAMEPAD_SLOTS, GamepadSink, GamepadState};
use winit::keyboard::{Key, KeyCode, NamedKey};

// Windows navigation keys share scan codes with the number pad. Some
// keyboards and forwarded events omit the extended bit. Respect the OS
// navigation intent without remapping printable keys or keyboard layouts.
fn navigation_key(code: KeyCode, logical: &Key) -> KeyCode {
    use KeyCode::*;
    match (code, logical) {
        (Numpad0, Key::Named(NamedKey::Insert)) => Insert,
        (Numpad1, Key::Named(NamedKey::End)) => End,
        (Numpad2, Key::Named(NamedKey::ArrowDown)) => ArrowDown,
        (Numpad3, Key::Named(NamedKey::PageDown)) => PageDown,
        (Numpad4, Key::Named(NamedKey::ArrowLeft)) => ArrowLeft,
        (Numpad6, Key::Named(NamedKey::ArrowRight)) => ArrowRight,
        (Numpad7, Key::Named(NamedKey::Home)) => Home,
        (Numpad8, Key::Named(NamedKey::ArrowUp)) => ArrowUp,
        (Numpad9, Key::Named(NamedKey::PageUp)) => PageUp,
        (NumpadDecimal, Key::Named(NamedKey::Delete)) => Delete,
        _ => code,
    }
}

pub(super) type HeldKeys = std::collections::HashMap<KeyCode, KeyCode>;

// NumLock or Shift can change the logical key before key-up. Keep the
// original mapping until the last physical key with that meaning is up.
fn routed_key(
    held: &mut HeldKeys,
    physical: KeyCode,
    logical: &Key,
    pressed: bool,
    repeat: bool,
) -> Option<KeyCode> {
    if !pressed {
        let code = held.remove(&physical)?;
        return (!held.values().any(|&other| other == code)).then_some(code);
    }
    if repeat {
        return held.get(&physical).copied();
    }
    Some(*held.entry(physical).or_insert_with(|| navigation_key(physical, logical)))
}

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

// A locked button may precede the first real mouse delta. Mark that gesture
// without moving the pointer or borrowing an old absolute position.
const LOCKED_GESTURE: InputEvent = InputEvent::MoveRelative { dx: 0, dy: 0 };

fn button_events(router: &mut InputRouter, button: MouseButton, pressed: bool, locked: bool) -> Vec<InputEvent> {
    let mut events = router.button(button, pressed);
    if locked && pressed && !events.is_empty() {
        events.insert(0, LOCKED_GESTURE);
    }
    events
}

// Keep at most one button transition pair on this surface while the controller
// acknowledges activation. Never queue relative motion, drags or key presses.
pub(super) struct Activation {
    started: Instant,
    target: InputEvent,
    button: MouseButton,
    released: bool,
}

/// Only the current activation can request a second focus check. Expire on
/// stalls so a delayed event cannot reclaim focus from a later interaction.
pub(super) fn focus_retry(pending: &mut Option<Instant>, now: Instant) -> bool {
    let Some(start) = *pending else { return false };
    let age = now.saturating_duration_since(start);
    if age < Duration::from_millis(60) {
        return false;
    }
    *pending = None;
    age <= Duration::from_millis(200)
}

impl Activation {
    fn begin(router: &InputRouter, button: MouseButton, locked: bool, started: Instant) -> Option<Self> {
        let target = if locked {
            LOCKED_GESTURE
        } else {
            if button != MouseButton::Left { return None; }
            router.absolute_target()?
        };
        Some(Self { started, target, button, released: false })
    }

    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) > Duration::from_millis(180)
    }

    fn complete(self, router: &mut InputRouter, locked: bool, now: Instant) -> Vec<InputEvent> {
        if !router.is_focused() || self.expired(now)
            || locked != (self.target == LOCKED_GESTURE)
            || (!locked && router.absolute_target() != Some(self.target))
        {
            return Vec::new();
        }
        let mut events = button_events(router, self.button, true, locked);
        if self.released && !events.is_empty() {
            events.extend(router.button(self.button, false));
        }
        events
    }
}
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
        if self.activation.as_ref().is_some_and(|click| {
            !self.ready || self.controls.view_only || self.released || !self.visible || click.expired(Instant::now())
        }) {
            self.activation = None;
        }
        let focused = self.ready
            && !self.controls.view_only
            && !self.released
            && self.active
            && self.visible
            && embedded_input::focused(self.hwnd, request);
        self.apply_focus(focused);
    }

    fn apply_focus(&mut self, focused: bool) {
        if self.input.is_focused() == focused {
            return;
        }
        send(self.input.focus_changed(focused));
        if focused {
            // A WebView focus retry may be the first successful activation.
            if let Some(click) = self.activation.take() {
                send(click.complete(&mut self.input, self.controls.lock_mouse, Instant::now()));
            }
        } else {
            self.activation = None;
            self.held_keys.clear();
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
        self.activation = None;
        self.focus_check = None;
        self.released = true;
        self.desktop.release();
        self.sync_input(false);
        write_event(json!({"type":"release"}));
    }

    pub(super) fn relative_motion(&mut self, delta: (f64, f64)) {
        if self.controls.lock_mouse {
            // A drag while activation was pending must not become a delayed shot.
            if delta != (0.0, 0.0) {
                self.activation = None;
            }
            self.sync_input(false);
            if let Some(event) = self.input.relative_moved(delta.0, delta.1) {
                self.desktop.preempt();
                send([event]);
            }
        }
    }

    pub(super) fn window_input(&mut self, event: WindowEvent) {
        if matches!(event, WindowEvent::Focused(false)) {
            // Focus may already have returned by the time the event is read.
            // Release the old gesture even in a fast round trip between windows.
            self.activation = None;
            self.apply_focus(false);
            return;
        }
        if matches!(event, WindowEvent::CursorLeft { .. }
            | WindowEvent::MouseInput { state: ElementState::Pressed, .. }
            | WindowEvent::KeyboardInput { .. } | WindowEvent::MouseWheel { .. }) {
            self.activation = None;
        }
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
                    self.focus_check = None;
                    if !self.visible {
                        return;
                    }
                    self.desktop.preempt();
                    if !self.active {
                        if self.ready && !self.released && !self.controls.view_only
                            && let Some(click) = Activation::begin(&self.input, button, self.controls.lock_mouse, Instant::now())
                            && embedded_input::focused(self.hwnd, true)
                        {
                            self.activation = Some(click);
                        }
                        write_event(json!({"type":"focus"}));
                        return;
                    }
                    self.released = false;
                    self.sync_input(true);
                    if !self.input.is_focused() {
                        return;
                    }
                } else if let Some(click) = &mut self.activation && button == click.button {
                    click.released = true;
                    return;
                }
                send(button_events(&mut self.input, button, pressed, self.controls.lock_mouse));
                if button == MouseButton::Left && !self.controls.lock_mouse {
                    surface::position_ime(&self.window, &self.input);
                }
            }
            WindowEvent::MouseWheel { delta, .. } if self.input.is_focused() => {
                self.focus_check = None;
                self.desktop.preempt();
                if !self.controls.lock_mouse {
                    let Some((x,y)) = embedded_input::pointer(self.hwnd) else { return };
                    let _ = self.input.pointer_moved(x, y);
                    let Some(target) = self.input.absolute_target() else { return };
                    send([target]);
                }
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
                self.focus_check = None;
                self.desktop.preempt();
                if self.composing && pressed {
                    return;
                }
                let Some(code) = routed_key(
                    &mut self.held_keys, code, &event.logical_key, pressed, event.repeat,
                ) else {
                    return;
                };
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
                    if pressed && matches!(code, KeyCode::Home | KeyCode::End)
                        && matches!(key, InputEvent::Key { modifiers, .. } if modifiers & 0x0e == 2)
                    {
                        self.input.ime_document_boundary(code == KeyCode::End);
                        surface::position_ime(&self.window, &self.input);
                    }
                    send([key]);
                }
            }
            WindowEvent::Ime(winit::event::Ime::Preedit(text, _))
                if self.input.is_focused() && self.controls.local_ime() => {
                surface::position_ime(&self.window, &self.input);
                self.composing = !text.is_empty();
                self.desktop.preempt();
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text))
                if self.input.is_focused() && self.controls.local_ime() => {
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

    #[test]
    fn input_method_is_per_window_and_independent_of_pointer_capture() {
        let normal: Controls = serde_json::from_value(json!({"viewOnly":false})).unwrap();
        let game: Controls = serde_json::from_value(json!({"viewOnly":false,"gameWindow":true})).unwrap();
        assert!(normal.local_ime());
        assert!(!game.local_ime());
        assert!(!game.lock_mouse);
        assert!(!Controls { game_mode: true, ..normal }.local_ime());
        assert!(!Controls { lock_mouse: true, ..normal }.local_ime());
        assert!(normal.local_ime());
    }

    #[test]
    fn navigation_preserves_numeric_keypad_and_layout() {
        use KeyCode::*;
        assert_eq!(navigation_key(Numpad2, &Key::Named(NamedKey::ArrowDown)), ArrowDown);
        assert_eq!(navigation_key(Numpad8, &Key::Named(NamedKey::ArrowUp)), ArrowUp);
        assert_eq!(navigation_key(Numpad2, &Key::Character("2".into())), Numpad2);
        assert_eq!(navigation_key(KeyA, &Key::Character("q".into())), KeyA);
    }

    #[test]
    fn focus_retry_is_bounded_and_consumed_once() {
        let now = Instant::now();
        let mut pending = Some(now);
        assert!(!focus_retry(&mut pending, now));
        assert!(focus_retry(&mut pending, now + Duration::from_millis(75)));
        assert!(!focus_retry(&mut pending, now + Duration::from_millis(100)));
        pending = Some(now);
        assert!(!focus_retry(&mut pending, now + Duration::from_millis(300)));
        assert!(pending.is_none());
    }

    #[test]
    fn activation_click_requires_prompt_focus_and_the_same_target() {
        let mut input = InputRouter::default();
        input.set_video_rect(VideoRect::new(0., 0., 1280., 720.));
        input.pointer_moved(201., 70.);
        let started = Instant::now();
        let target = input.absolute_target().unwrap();
        let click = || Activation { started, target, button: MouseButton::Left, released: true };
        assert!(Activation::begin(&input, MouseButton::Right, false, started).is_none());
        assert!(click().complete(&mut input, false, started).is_empty());
        input.focus_changed(true);
        assert!(click().complete(&mut input, false, started + Duration::from_millis(200)).is_empty());
        input.pointer_moved(300., 70.);
        assert!(click().complete(&mut input, false, started).is_empty());
        input.pointer_moved(201., 70.);
        assert_eq!(click().complete(&mut input, false, started), vec![
            target, InputEvent::Button { button: MouseButton::Left, pressed: true },
            target, InputEvent::Button { button: MouseButton::Left, pressed: false },
        ]);
        assert!(!input.has_active_drag());
    }

    #[test]
    fn locked_first_click_before_any_motion_marks_the_gesture_and_preserves_the_button() {
        let started = Instant::now();
        assert_eq!(encode(LOCKED_GESTURE), json!({"type":"moveRelative","dx":0,"dy":0}));
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle, MouseButton::X1, MouseButton::X2] {
            let mut input = InputRouter::default();
            input.set_pointer_mode(PointerMode::Locked);
            assert!(input.absolute_target().is_none());
            let mut click = Activation::begin(&input, button, true, started).unwrap();
            click.released = true;
            input.focus_changed(true);
            let down = InputEvent::Button { button, pressed: true };
            let up = InputEvent::Button { button, pressed: false };
            assert_eq!(click.complete(&mut input, true, started), [LOCKED_GESTURE, down, up]);
            assert!(!input.has_active_drag());
            assert_eq!(button_events(&mut input, button, true, true), [LOCKED_GESTURE, down]);
            assert!(button_events(&mut input, button, true, true).is_empty());
            assert_eq!(button_events(&mut input, button, false, true), [up]);
            assert!(button_events(&mut input, button, false, true).is_empty());
        }
    }

    #[test]
    fn locked_hold_releases_once_on_focus_or_mode_change_and_never_reaches_the_next_window() {
        let button = MouseButton::Right;
        let started = Instant::now();
        for lost_focus in [true, false] {
            let mut input = InputRouter::default();
            input.set_pointer_mode(PointerMode::Locked);
            let click = Activation::begin(&input, button, true, started).unwrap();
            input.focus_changed(true);
            assert_eq!(click.complete(&mut input, true, started), [
                LOCKED_GESTURE, InputEvent::Button { button, pressed: true },
            ]);
            assert!(input.has_active_drag());
            let release = if lost_focus { input.focus_changed(false) } else { input.set_pointer_mode(PointerMode::Free) };
            assert_eq!(release, [InputEvent::Button { button, pressed: false }]);
            assert!(button_events(&mut input, button, false, lost_focus).is_empty());
            let mut next = InputRouter::default();
            next.set_pointer_mode(PointerMode::Locked);
            next.focus_changed(true);
            assert!(button_events(&mut next, button, false, true).is_empty());
            assert!(!next.has_active_drag());
        }
    }

    #[test]
    fn activation_never_replays_after_timeout_or_across_pointer_modes() {
        let started = Instant::now();
        let mut input = InputRouter::default();
        let button = MouseButton::Left;
        assert!(Activation::begin(&input, button, false, started).is_none());
        input.set_video_rect(VideoRect::new(0., 0., 1280., 720.));
        input.pointer_moved(201., 70.);
        let absolute = Activation::begin(&input, button, false, started).unwrap();
        input.set_pointer_mode(PointerMode::Locked);
        let expired = Activation::begin(&input, button, true, started).unwrap();
        let locked = Activation::begin(&input, button, true, started).unwrap();
        input.focus_changed(true);
        assert!(expired.complete(&mut input, true, started + Duration::from_millis(181)).is_empty());
        assert!(absolute.complete(&mut input, true, started).is_empty());
        input.set_pointer_mode(PointerMode::Free);
        assert!(locked.complete(&mut input, false, started).is_empty());
        assert!(!input.has_active_drag());
    }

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
