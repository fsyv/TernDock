use std::collections::{BTreeMap, BTreeSet};

use winit::{event, keyboard::KeyCode};

const SHIFT: u8 = 0x01;
const CTRL: u8 = 0x02;
const ALT: u8 = 0x04;
const META: u8 = 0x08;
const EXTENDED: u8 = 0x10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointerMode {
    #[default]
    Free,
    Locked,
}

#[derive(Clone, Copy, Debug, Ord, PartialOrd, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Middle = 2,
    Right = 3,
    X1 = 4,
    X2 = 5,
}

impl MouseButton {
    pub fn from_winit(button: event::MouseButton) -> Option<Self> {
        use event::MouseButton::*;
        Some(match button {
            Left => Self::Left,
            Middle => Self::Middle,
            Right => Self::Right,
            Back => Self::X1,
            Forward => Self::X2,
            Other(_) => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    MoveAbsolute {
        x: i16,
        y: i16,
        width: i16,
        height: i16,
    },
    MoveRelative {
        dx: i16,
        dy: i16,
    },
    Button {
        button: MouseButton,
        pressed: bool,
    },
    Scroll {
        delta: i16,
        horizontal: bool,
    },
    Key {
        virtual_key: u8,
        pressed: bool,
        modifiers: u8,
        flags: u8,
    },
}

/// The actual presented picture, expressed in physical pixels relative to the window's client
/// area. Use the same rectangle for video and input so letterboxes and toolbar space stay local.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoRect {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl VideoRect {
    pub fn new(left: f64, top: f64, width: f64, height: f64) -> Option<Self> {
        (left.is_finite()
            && top.is_finite()
            && width.is_finite()
            && height.is_finite()
            && (left + width).is_finite()
            && (top + height).is_finite()
            && width >= 2.0
            && height >= 2.0)
            .then_some(Self {
                left,
                top,
                width,
                height,
            })
    }

    pub fn fit(
        client_width: f64,
        client_height: f64,
        video_width: u32,
        video_height: u32,
    ) -> Option<Self> {
        Self::fit_below(client_width, client_height, video_width, video_height, 0)
    }

    pub fn fit_below(
        client_width: f64,
        client_height: f64,
        video_width: u32,
        video_height: u32,
        inset: u32,
    ) -> Option<Self> {
        let video_area_height = client_height - f64::from(inset);
        if video_width == 0
            || video_height == 0
            || !client_width.is_finite()
            || !video_area_height.is_finite()
            || video_area_height < 2.0
        {
            return None;
        }

        let scale = (client_width / f64::from(video_width))
            .min(video_area_height / f64::from(video_height));
        let width = (f64::from(video_width) * scale).round();
        let height = (f64::from(video_height) * scale).round();
        Self::new(
            ((client_width - width) / 2.0).floor(),
            f64::from(inset) + ((video_area_height - height) / 2.0).floor(),
            width,
            height,
        )
    }

    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.left && x < self.left + self.width && y >= self.top && y < self.top + self.height
    }

    fn map(self, x: f64, y: f64) -> InputEvent {
        fn map_axis(position: f64, origin: f64, size: f64) -> (i16, i16) {
            let reference = size.round().clamp(2.0, f64::from(i16::MAX)) as i16;
            let fraction = ((position - origin) / (size - 1.0)).clamp(0.0, 1.0);
            let mapped = (fraction * f64::from(reference - 1)).round() as i16;
            (mapped, reference)
        }

        let (x, width) = map_axis(x, self.left, self.width);
        let (y, height) = map_axis(y, self.top, self.height);
        InputEvent::MoveAbsolute {
            x,
            y,
            width,
            height,
        }
    }
}

/// One instance per remote view. Cursor motion never changes keyboard focus.
#[derive(Debug, Default)]
pub struct InputRouter {
    video: Option<VideoRect>,
    pointer: Option<(f64, f64)>,
    // Fraction of the presented video, not of the client area or monitor.
    ime_anchor: Option<(f64, f64)>,
    buttons: BTreeSet<MouseButton>,
    keys: BTreeMap<u16, WindowsKey>,
    focused: bool,
    capture_system_keys: bool,
    mode: PointerMode,
}

impl InputRouter {
    pub fn set_video_rect(&mut self, rect: Option<VideoRect>) {
        self.video = rect;
    }

    pub fn pointer_over_video(&self) -> bool {
        self.video
            .zip(self.pointer)
            .is_some_and(|(rect, (x, y))| rect.contains(x, y))
    }

    /// Windows needs a client-local caret hint. There is no remote caret
    /// metadata, so follow the last accepted selection endpoint, never hover.
    pub fn ime_position(&self) -> Option<(f64, f64)> {
        let rect = self.video?;
        let (u, v) = self.ime_anchor.unwrap_or((0.5, 0.5));
        Some((rect.left + u * rect.width, rect.top + v * rect.height))
    }

    /// A document jump invalidates the old click even if the mouse never
    /// moved. Use the corresponding edge of the picture as a fallback,
    /// leaving space for the editor chrome and the candidate list.
    pub fn ime_document_boundary(&mut self, end: bool) {
        if self.focused && self.mode == PointerMode::Free && self.video.is_some() {
            self.ime_anchor = Some((0.15, if end { 0.82 } else { 0.16 }));
        }
    }

    pub fn has_active_drag(&self) -> bool {
        !self.buttons.is_empty()
    }

    pub fn has_manual_input(&self) -> bool {
        !self.keys.is_empty() || self.has_active_drag()
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn control_held(&self) -> bool {
        self.active_modifiers() & CTRL != 0
    }

    pub fn focus_changed(&mut self, focused: bool) -> Vec<InputEvent> {
        self.focused = focused;
        if focused {
            Vec::new()
        } else {
            self.release_all()
        }
    }

    pub fn set_pointer_mode(&mut self, mode: PointerMode) -> Vec<InputEvent> {
        if self.mode == mode {
            return Vec::new();
        }
        self.mode = mode;
        self.release_buttons()
    }

    pub fn set_capture_system_keys(&mut self, capture: bool) -> Vec<InputEvent> {
        if self.capture_system_keys == capture {
            return Vec::new();
        }
        self.capture_system_keys = capture;
        self.release_keys()
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> Option<InputEvent> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }

        let was_inside = self.pointer_over_video();
        self.pointer = Some((x, y));
        let rect = self.video?;
        if self.focused
            && self.mode == PointerMode::Free
            && (rect.contains(x, y) || was_inside || !self.buttons.is_empty())
        {
            return Some(rect.map(x, y));
        }
        None
    }

    pub fn pointer_left(&mut self) -> Option<InputEvent> {
        // Windows still delivers captured motion and a matching release during a drag.
        // Keep the last position around for that release.
        if !self.has_active_drag() {
            self.pointer = None;
        }
        None
    }

    pub fn relative_moved(&self, dx: f64, dy: f64) -> Option<InputEvent> {
        if !self.focused || self.mode != PointerMode::Locked || !dx.is_finite() || !dy.is_finite() {
            return None;
        }

        let dx = dx.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        let dy = dy.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        (dx != 0 || dy != 0).then_some(InputEvent::MoveRelative { dx, dy })
    }

    pub fn button(&mut self, button: MouseButton, pressed: bool) -> Vec<InputEvent> {
        if pressed {
            if !self.focused
                || (self.mode == PointerMode::Free && !self.pointer_over_video())
                || !self.buttons.insert(button)
            {
                return Vec::new();
            }
        } else if !self.buttons.remove(&button) {
            return Vec::new();
        }

        // A click may be the first message after window activation. Send its position so the
        // host never applies the click at the previous location.
        let action = InputEvent::Button { button, pressed };
        if self.mode == PointerMode::Free
            && let Some((rect, (x, y))) = self.video.zip(self.pointer)
        {
            if button == MouseButton::Left && rect.contains(x, y) {
                self.ime_anchor = Some(((x - rect.left) / rect.width, (y - rect.top) / rect.height));
            }
            return vec![rect.map(x, y), action];
        }

        vec![action]
    }

    /// Position an absolute gesture even if the mouse has not moved since focus changed.
    pub fn absolute_target(&self) -> Option<InputEvent> {
        if self.mode != PointerMode::Free || !self.pointer_over_video() {
            return None;
        }
        let (x, y) = self.pointer?;
        Some(self.video?.map(x, y))
    }

    /// High-resolution scroll units, with 120 units per normal Windows wheel detent.
    pub fn wheel(&self, delta: i16, horizontal: bool) -> Option<InputEvent> {
        (delta != 0
            && self.focused
            && (self.mode == PointerMode::Locked || self.pointer_over_video()))
        .then_some(InputEvent::Scroll { delta, horizontal })
    }

    pub fn key(&mut self, code: KeyCode, pressed: bool) -> Option<InputEvent> {
        if !self.focused {
            return None;
        }

        let key = map_windows_key(code)?;
        if pressed {
            let local_shortcut = matches!(code, KeyCode::Tab | KeyCode::Escape | KeyCode::F4)
                && self.active_modifiers() & ALT != 0;
            if (!self.capture_system_keys && (key.modifier == META || local_shortcut))
                || self.keys.contains_key(&key.identity())
            {
                return None;
            }
            self.keys.insert(key.identity(), key);
        } else {
            self.keys.remove(&key.identity())?;
        }

        Some(key.event(pressed, self.active_modifiers()))
    }

    /// Forward an explicit OS repeat only for an already forwarded key.
    /// Ordinary duplicate downs still go through key() and stay idempotent.
    pub fn key_repeat(&self, code: KeyCode) -> Option<InputEvent> {
        let key = map_windows_key(code)?;
        if !self.focused || key.modifier != 0 || !self.keys.contains_key(&key.identity()) {
            return None;
        }
        Some(key.event(true, self.active_modifiers()))
    }

    pub fn release_all(&mut self) -> Vec<InputEvent> {
        let mut releases = self.release_buttons();
        releases.extend(self.release_keys());
        releases
    }

    pub fn release_buttons(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.buttons)
            .into_iter()
            .map(|button| InputEvent::Button {
                button,
                pressed: false,
            })
            .collect()
    }

    fn release_keys(&mut self) -> Vec<InputEvent> {
        let keys = std::mem::take(&mut self.keys);
        // Release ordinary keys before their modifiers, then clear every modifier explicitly.
        keys.values()
            .filter(|key| key.modifier == 0)
            .chain(keys.values().filter(|key| key.modifier != 0))
            .map(|key| key.event(false, 0))
            .collect()
    }

    fn active_modifiers(&self) -> u8 {
        self.keys.values().fold(0, |mask, key| mask | key.modifier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute(x: i16, y: i16, width: i16, height: i16) -> InputEvent {
        InputEvent::MoveAbsolute {
            x,
            y,
            width,
            height,
        }
    }

    fn click(button: MouseButton, pressed: bool) -> InputEvent {
        InputEvent::Button { button, pressed }
    }

    fn keystroke(vk: u8, pressed: bool, modifiers: u8) -> InputEvent {
        InputEvent::Key {
            virtual_key: vk,
            pressed,
            modifiers,
            flags: 0,
        }
    }

    fn window() -> InputRouter {
        let mut router = InputRouter::default();
        router.set_video_rect(VideoRect::fit(1000.0, 800.0, 1600, 900));
        router.focus_changed(true);
        router
    }

    #[test]
    fn ime_follows_a_click_through_resizing_but_not_hover_or_black_bars() {
        let mut r = window();
        r.set_video_rect(VideoRect::new(0., 100., 800., 600.));
        r.pointer_moved(200., 250.);
        r.button(MouseButton::Left, true);
        r.pointer_moved(800., 700.);
        r.button(MouseButton::Left, false);
        r.pointer_moved(4., 10.);
        r.button(MouseButton::Left, true);
        assert_eq!(r.ime_position(), Some((200., 250.)));
        r.set_video_rect(VideoRect::new(40., 0., 400., 300.));
        assert_eq!(r.ime_position(), Some((140., 75.)));
        r.set_video_rect(None);
        assert_eq!(r.ime_position(), None);
    }

    #[test]
    fn ime_tracks_drag_end_and_keyboard_document_jumps() {
        let mut r = window();
        r.set_video_rect(VideoRect::new(50., 100., 800., 600.));
        r.pointer_moved(110., 210.);
        r.button(MouseButton::Left, true);
        r.pointer_moved(450., 550.);
        r.button(MouseButton::Left, false);
        r.pointer_moved(600., 300.);
        assert_eq!(r.ime_position(), Some((450., 550.)));
        r.ime_document_boundary(true);
        assert_eq!(r.ime_position(), Some((170., 592.)));
        r.ime_document_boundary(false);
        assert_eq!(r.ime_position(), Some((170., 196.)));
        r.focus_changed(false);
        r.ime_document_boundary(true);
        assert_eq!(r.ime_position(), Some((170., 196.)));
    }

    #[test]
    fn absolute_pointer_uses_the_presented_picture_and_ignores_black_bars() {
        let mut router = window();
        assert_eq!(router.pointer_moved(10.0, 10.0), None);
        assert!(router.button(MouseButton::Left, true).is_empty());
        assert_eq!(router.wheel(120, false), None);

        assert_eq!(
            router.pointer_moved(500.0, 118.0),
            Some(absolute(500, 0, 1000, 563))
        );
        assert_eq!(
            router.pointer_moved(999.0, 680.0),
            Some(absolute(999, 562, 1000, 563))
        );
        assert_eq!(
            router.pointer_moved(1000.0, 681.0),
            Some(absolute(999, 562, 1000, 563))
        );
        assert_eq!(router.pointer_moved(1500.0, 700.0), None);
        assert!(router.button(MouseButton::Left, true).is_empty());
    }

    #[test]
    fn changing_dpi_or_output_geometry_uses_new_physical_bounds() {
        let mut router = window();
        router.set_video_rect(VideoRect::new(150.0, 100.0, 2400.0, 1350.0));
        assert_eq!(
            router.pointer_moved(150.0, 100.0),
            Some(absolute(0, 0, 2400, 1350))
        );
        assert_eq!(
            router.pointer_moved(2549.0, 1449.0),
            Some(absolute(2399, 1349, 2400, 1350))
        );

        let huge = VideoRect::new(-5000.0, 0.0, 40_000.0, 500.0).unwrap();
        assert_eq!(huge.map(34999.0, 10.0), absolute(32766, 10, 32767, 500));
        assert!(VideoRect::fit(1000.0, 0.0, 1920, 1080).is_none());
        assert!(VideoRect::new(0.0, 0.0, f64::INFINITY, 50.0).is_none());
    }

    #[test]
    fn hovering_never_takes_focus_and_first_click_uses_the_current_position() {
        let mut router = InputRouter::default();
        router.set_video_rect(VideoRect::new(0.0, 0.0, 1600.0, 900.0));
        assert_eq!(router.pointer_moved(540.0, 88.0), None);
        assert_eq!(router.key(KeyCode::KeyA, true), None);

        router.focus_changed(true);
        assert_eq!(
            router.button(MouseButton::Left, true),
            [absolute(540, 88, 1600, 900), click(MouseButton::Left, true)]
        );
    }

    #[test]
    fn drag_leaving_the_window_clamps_motion_and_sends_one_release() {
        let mut router = window();
        router.pointer_moved(200.0, 150.0);
        assert_eq!(
            router.button(MouseButton::Left, true),
            [absolute(200, 32, 1000, 563), click(MouseButton::Left, true)]
        );
        router.pointer_left();
        assert!(router.has_active_drag());
        assert_eq!(
            router.pointer_moved(1500.0, 350.0),
            Some(absolute(999, 232, 1000, 563))
        );
        assert_eq!(router.button(MouseButton::Right, true), []);
        assert_eq!(
            router.button(MouseButton::Left, false),
            [
                absolute(999, 232, 1000, 563),
                click(MouseButton::Left, false)
            ]
        );
        assert!(router.button(MouseButton::Left, false).is_empty());
        assert_eq!(router.pointer_moved(1510.0, 350.0), None);
    }

    #[test]
    fn os_repeat_requires_the_same_held_key_and_keeps_just_one_release() {
        let mut router = window();
        assert_eq!(router.key_repeat(KeyCode::ArrowLeft), None);
        router.key(KeyCode::ShiftLeft, true);
        router.key(KeyCode::ArrowLeft, true);
        assert_eq!(router.key_repeat(KeyCode::ShiftLeft), None);
        assert_eq!(router.key(KeyCode::ArrowLeft, true), None);
        for _ in 0..2 {
            assert_eq!(
                router.key_repeat(KeyCode::ArrowLeft),
                Some(keystroke(0x25, true, SHIFT | EXTENDED))
            );
        }
        assert_eq!(
            router.focus_changed(false),
            [keystroke(0x25, false, EXTENDED), keystroke(0xa0, false, 0)]
        );
        router.focus_changed(true);
        assert_eq!(router.key_repeat(KeyCode::ArrowLeft), None);
        router.key(KeyCode::NumpadEnter, true);
        assert_eq!(router.key_repeat(KeyCode::Enter), None);
        assert_eq!(router.key_repeat(KeyCode::NumpadEnter), Some(keystroke(13, true, EXTENDED)));
    }

    #[test]
    fn focus_loss_releases_each_forwarded_button_key_and_modifier_once() {
        let mut router = window();
        router.pointer_moved(500.0, 500.0);
        router.button(MouseButton::Left, true);
        assert_eq!(
            router.key(KeyCode::ControlRight, true),
            Some(keystroke(0xa3, true, CTRL | EXTENDED))
        );
        assert_eq!(
            router.key(KeyCode::KeyV, true),
            Some(keystroke(0x56, true, CTRL))
        );
        assert_eq!(router.key(KeyCode::KeyV, true), None);
        assert_eq!(
            router.focus_changed(false),
            [
                click(MouseButton::Left, false),
                keystroke(0x56, false, 0),
                keystroke(0xa3, false, EXTENDED)
            ]
        );
        assert!(router.focus_changed(false).is_empty());
        assert!(router.release_all().is_empty());
        assert_eq!(router.key(KeyCode::KeyV, false), None);
    }

    #[test]
    fn game_keys_are_forwarded_with_or_without_system_shortcuts() {
        let mut router = window();
        for capture in [false, true] {
            router.set_capture_system_keys(capture);
            for (key, vk) in [
                (KeyCode::Escape, 0x1b),
                (KeyCode::F8, 0x77),
                (KeyCode::F11, 0x7a),
            ] {
                for down in [true, false] {
                    assert_eq!(router.key(key, down), Some(keystroke(vk, down, 0)));
                }
            }
        }
    }

    #[test]
    fn win_d_forwards_the_modifier_and_releases_it_on_capture_change() {
        let mut router = window();
        router.set_capture_system_keys(true);
        assert_eq!(
            router.key(KeyCode::SuperLeft, true),
            Some(keystroke(0x5b, true, META | EXTENDED))
        );
        assert_eq!(
            router.key(KeyCode::KeyD, true),
            Some(keystroke(0x44, true, META))
        );
        assert_eq!(
            router.key(KeyCode::KeyD, false),
            Some(keystroke(0x44, false, META))
        );
        assert_eq!(
            router.set_capture_system_keys(false),
            [keystroke(0x5b, false, EXTENDED)]
        );
        assert_eq!(router.key(KeyCode::SuperLeft, false), None);
        assert_eq!(router.key(KeyCode::SuperLeft, true), None);
    }

    #[test]
    fn local_alt_tab_stays_local_and_keypad_enter_remains_distinct() {
        let mut router = window();
        router.key(KeyCode::AltLeft, true);
        assert_eq!(router.key(KeyCode::Tab, true), None);
        assert_eq!(router.key(KeyCode::Tab, false), None);
        assert_eq!(router.key(KeyCode::SuperLeft, true), None);
        assert_eq!(
            router.key(KeyCode::Enter, true),
            Some(keystroke(0x0d, true, ALT))
        );
        assert_eq!(
            router.key(KeyCode::NumpadEnter, true),
            Some(keystroke(0x0d, true, ALT | EXTENDED))
        );
        assert_eq!(
            router.key(KeyCode::NumpadEnter, false),
            Some(keystroke(0x0d, false, ALT | EXTENDED))
        );
        assert_eq!(
            router.key(KeyCode::Enter, false),
            Some(keystroke(0x0d, false, ALT))
        );

        router.set_capture_system_keys(true);
        router.key(KeyCode::AltLeft, true);
        assert_eq!(
            router.key(KeyCode::Tab, true),
            Some(keystroke(0x09, true, ALT))
        );
    }

    #[test]
    fn locked_mode_uses_only_relative_motion_and_drops_held_buttons_on_toggle() {
        let mut router = window();
        router.pointer_moved(500.0, 500.0);
        router.button(MouseButton::Left, true);
        assert_eq!(router.relative_moved(20.0, -4.0), None);
        assert_eq!(
            router.set_pointer_mode(PointerMode::Locked),
            [click(MouseButton::Left, false)]
        );
        assert_eq!(router.pointer_moved(550.0, 454.0), None);
        assert_eq!(
            router.relative_moved(20.0, -4.0),
            Some(InputEvent::MoveRelative { dx: 20, dy: -4 })
        );
        router.focus_changed(false);
        assert_eq!(router.relative_moved(20.0, -4.0), None);
    }
}

#[derive(Clone, Copy, Debug)]
struct WindowsKey {
    code: u8,
    extended: bool,
    modifier: u8,
}

impl WindowsKey {
    fn identity(self) -> u16 {
        u16::from(self.code) | (u16::from(self.extended) << 8)
    }

    fn event(self, pressed: bool, modifiers: u8) -> InputEvent {
        InputEvent::Key {
            virtual_key: self.code,
            pressed,
            modifiers: modifiers | if self.extended { EXTENDED } else { 0 },
            flags: 0,
        }
    }
}

fn map_windows_key(key: KeyCode) -> Option<WindowsKey> {
    use KeyCode::*;

    let (code, extended, modifier) = match key {
        ShiftLeft => (0xa0, false, SHIFT),
        ShiftRight => (0xa1, false, SHIFT),
        ControlLeft => (0xa2, false, CTRL),
        ControlRight => (0xa3, true, CTRL),
        AltLeft => (0xa4, false, ALT),
        AltRight => (0xa5, true, ALT),
        SuperLeft => (0x5b, true, META),
        SuperRight => (0x5c, true, META),
        NumpadEnter => (0x0d, true, 0),
        PageUp => (0x21, true, 0),
        PageDown => (0x22, true, 0),
        End => (0x23, true, 0),
        Home => (0x24, true, 0),
        ArrowLeft => (0x25, true, 0),
        ArrowUp => (0x26, true, 0),
        ArrowRight => (0x27, true, 0),
        ArrowDown => (0x28, true, 0),
        PrintScreen => (0x2c, true, 0),
        Insert => (0x2d, true, 0),
        Delete => (0x2e, true, 0),
        ContextMenu => (0x5d, true, 0),
        NumpadDivide => (0x6f, true, 0),
        BrowserBack => (0xa6, true, 0),
        BrowserForward => (0xa7, true, 0),
        BrowserRefresh => (0xa8, true, 0),
        BrowserStop => (0xa9, true, 0),
        BrowserSearch => (0xaa, true, 0),
        BrowserFavorites => (0xab, true, 0),
        BrowserHome => (0xac, true, 0),
        AudioVolumeMute => (0xad, true, 0),
        AudioVolumeDown => (0xae, true, 0),
        AudioVolumeUp => (0xaf, true, 0),
        MediaTrackNext => (0xb0, true, 0),
        MediaTrackPrevious => (0xb1, true, 0),
        MediaStop => (0xb2, true, 0),
        MediaPlayPause => (0xb3, true, 0),
        MediaSelect => (0xb5, true, 0),
        regular => (regular_windows_key(regular)?, false, 0),
    };

    Some(WindowsKey {
        code,
        extended,
        modifier,
    })
}

fn regular_windows_key(key: KeyCode) -> Option<u8> {
    use KeyCode::*;

    Some(match key {
        KeyA => b'A',
        KeyB => b'B',
        KeyC => b'C',
        KeyD => b'D',
        KeyE => b'E',
        KeyF => b'F',
        KeyG => b'G',
        KeyH => b'H',
        KeyI => b'I',
        KeyJ => b'J',
        KeyK => b'K',
        KeyL => b'L',
        KeyM => b'M',
        KeyN => b'N',
        KeyO => b'O',
        KeyP => b'P',
        KeyQ => b'Q',
        KeyR => b'R',
        KeyS => b'S',
        KeyT => b'T',
        KeyU => b'U',
        KeyV => b'V',
        KeyW => b'W',
        KeyX => b'X',
        KeyY => b'Y',
        KeyZ => b'Z',
        Digit0 => b'0',
        Digit1 => b'1',
        Digit2 => b'2',
        Digit3 => b'3',
        Digit4 => b'4',
        Digit5 => b'5',
        Digit6 => b'6',
        Digit7 => b'7',
        Digit8 => b'8',
        Digit9 => b'9',
        Backspace => 0x08,
        Tab => 0x09,
        NumpadClear => 0x0c,
        Enter => 0x0d,
        Pause => 0x13,
        CapsLock => 0x14,
        KanaMode => 0x15,
        Escape => 0x1b,
        Convert => 0x1c,
        NonConvert => 0x1d,
        Space => 0x20,
        Numpad0 => 0x60,
        Numpad1 => 0x61,
        Numpad2 => 0x62,
        Numpad3 => 0x63,
        Numpad4 => 0x64,
        Numpad5 => 0x65,
        Numpad6 => 0x66,
        Numpad7 => 0x67,
        Numpad8 => 0x68,
        Numpad9 => 0x69,
        NumpadMultiply => 0x6a,
        NumpadAdd => 0x6b,
        NumpadComma => 0x6c,
        NumpadSubtract => 0x6d,
        NumpadDecimal => 0x6e,
        F1 => 0x70,
        F2 => 0x71,
        F3 => 0x72,
        F4 => 0x73,
        F5 => 0x74,
        F6 => 0x75,
        F7 => 0x76,
        F8 => 0x77,
        F9 => 0x78,
        F10 => 0x79,
        F11 => 0x7a,
        F12 => 0x7b,
        F13 => 0x7c,
        F14 => 0x7d,
        F15 => 0x7e,
        F16 => 0x7f,
        F17 => 0x80,
        F18 => 0x81,
        F19 => 0x82,
        F20 => 0x83,
        F21 => 0x84,
        F22 => 0x85,
        F23 => 0x86,
        F24 => 0x87,
        NumLock => 0x90,
        ScrollLock => 0x91,
        Semicolon => 0xba,
        Equal => 0xbb,
        Comma => 0xbc,
        Minus => 0xbd,
        Period => 0xbe,
        Slash => 0xbf,
        Backquote => 0xc0,
        BracketLeft => 0xdb,
        Backslash => 0xdc,
        BracketRight => 0xdd,
        Quote => 0xde,
        IntlBackslash => 0xe2,
        _ => return None,
    })
}
