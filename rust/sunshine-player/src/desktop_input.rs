//! GameStream input validation, coordinate mapping and held-control ownership.
//! Shared by the Windows player and the native macOS session worker.
use deskferry_stream::Connection;
use serde::Deserialize;
use serde_json::Value;
use std::time::{Duration, Instant};

pub(super) const QUIET_TIME: Duration = Duration::from_millis(350);
// The supervisor times out an individual command after eight seconds. A
// renderer that stops responding mid-drag must not leave the button held.
pub(super) const HOLD_TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const STALE: &str = "串流画面已变化，请重新截图后操作。";
pub(super) const MANUAL: &str = "用户正在操作远程桌面，已停止自动输入。";
pub(super) const INVALID: &str = "无效的远程桌面操作。";

// Both macOS stream backends report manual takeover to the same renderer.
// A stale view or a missing ACK must not be classified as user input.
#[cfg(target_os = "macos")]
pub(super) fn desktop_failure(reason: String) -> Value {
    serde_json::json!({"ok": false, "manualInput": reason == MANUAL, "error": reason})
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Action {
    Move { x: f64, y: f64 },
    Button { button: u8, down: bool },
    Key { vk: u8, down: bool, modifiers: u8 },
    Text { text: String },
    Scroll { vertical: i16, horizontal: i16 },
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Control {
    Key(u8),
    Button(u8),
}

impl Action {
    pub(super) fn parse(value: Value) -> Result<Self, String> {
        Self::parse_with_buttons(value, 3)
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn parse_native_user(value: Value) -> Result<Self, String> {
        Self::parse_with_buttons(value, 5)
    }

    fn parse_with_buttons(value: Value, max_button: u8) -> Result<Self, String> {
        let action: Self = serde_json::from_value(value).map_err(|_| INVALID)?;
        let valid = match &action {
            Self::Move { x, y } => (0.0..=1000.0).contains(x) && (0.0..=1000.0).contains(y),
            Self::Button { button, .. } => (1..=max_button).contains(button),
            Self::Key { vk, .. } => *vk != 0,
            Self::Text { text } => !text.is_empty() && text.len() <= 65536 && !text.contains('\0'),
            Self::Scroll { .. } => true,
        };
        valid.then_some(action).ok_or_else(|| INVALID.into())
    }

    pub(super) fn send(&self, link: &Connection, size: (u32, u32)) -> Result<(), String> {
        match self {
            Self::Move { x, y } => {
                let (width, height) = size;
                link.mouse_position(
                    axis(*x, width),
                    axis(*y, height),
                    width as i16,
                    height as i16,
                )
            }
            Self::Button { button, down } => link.mouse_button(*button, *down),
            Self::Key {
                vk,
                down,
                modifiers,
            } => link.key(u16::from(*vk), *down, *modifiers),
            Self::Text { text } => link.text(text),
            Self::Scroll {
                vertical,
                horizontal,
            } => link.scroll(*vertical, *horizontal),
        }
        .map_err(|e| e.to_string())
    }
}

pub(super) fn axis(value: f64, size: u32) -> i16 {
    (value * f64::from(size.saturating_sub(1)) / 1000.0).round() as i16
}

#[path = "desktop_text.rs"]
mod desktop_text;
pub(crate) use desktop_text::text_parts;

#[derive(Default)]
pub(crate) struct State {
    pub(super) held: Vec<(Control, u8)>,
    pub(super) manual: Option<Instant>,
    last_input: Option<Instant>,
    #[cfg(windows)]
    pub(super) pending_snapshot: bool,
}

impl State {
    /// A WebKit repeat must never create ownership after a focus or target change.
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn key_repeat(&self, vk: u8, modifiers: u8) -> Option<Action> {
        if matches!(vk, 0x10..=0x12 | 0x5b | 0x5c | 0xa0..=0xa5)
            || !self.held.contains(&(Control::Key(vk), modifiers & 0x10))
        {
            return None;
        }
        Some(Action::Key { vk, down: true, modifiers })
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        !self.held.is_empty()
            && self
                .last_input
                .is_some_and(|at| now.duration_since(at) >= HOLD_TIMEOUT)
    }

    pub(super) fn dispatch(
        &mut self,
        action: &Action,
        send: impl FnOnce(&Action) -> Result<(), String>,
    ) -> Result<(), String> {
        self.last_input = Some(Instant::now());
        let (control, down, extension) = match *action {
            Action::Button { button, down } => (Control::Button(button), down, 0),
            Action::Key {
                vk,
                down,
                modifiers,
            } => (Control::Key(vk), down, modifiers & 0x10),
            _ => return send(action),
        };
        // Both Return keys use VK_RETURN. Holding the main key must not
        // suppress keypad Enter or allow its up to release the main one.
        let owned = self.held.iter().position(|(id, ext)| {
            *id == control && (control != Control::Key(0x0d) || *ext == extension)
        });
        // Ignore duplicate downs and never send an up for a user's key.
        if owned.is_some() == down {
            return Ok(());
        }
        send(action)?;
        if let Some(index) = owned {
            self.held.remove(index);
        } else {
            self.held.push((control, extension));
        }
        Ok(())
    }

    pub(super) fn release(
        &mut self,
        mut send: impl FnMut(&Action) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut result = Ok(());
        for (control, extension) in self.held.drain(..).rev() {
            let up = match control {
                Control::Button(button) => Action::Button {
                    button,
                    down: false,
                },
                Control::Key(vk) => Action::Key {
                    vk,
                    down: false,
                    modifiers: extension,
                },
            };
            if let Err(error) = send(&up).or_else(|_| send(&up)) {
                result = Err(error);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_only_manual_interruption_reports_takeover() {
        for reason in [MANUAL, STALE, INVALID] {
            let reply = desktop_failure(reason.to_string());
            assert_eq!(reply["ok"], false);
            assert_eq!(reply["manualInput"], reason == MANUAL);
            assert_eq!(reply["error"], reason);
        }
    }

    #[test]
    fn desktop_text_respects_utf8_and_host_line_endings() {
        let text = format!(
            "{}\r\n{}{}",
            "a".repeat(8191),
            "中🦀".repeat(5000),
            "\x01".repeat(9000)
        );
        let parts: Vec<_> = text_parts(&text).collect();
        assert_eq!(parts[0].len(), 8191);
        assert!(parts[1].starts_with("\r\n"));
        assert!(
            parts
                .iter()
                .all(|part| !part.is_empty() && part.len() <= 8192)
        );
        assert_eq!(parts.concat(), text);
        assert_eq!(text_parts("").count(), 0);
    }

    #[test]
    fn side_buttons_are_native_manual_only_and_release_in_reverse_order() {
        let mut state = State::default();
        for button in [4, 5, 6] {
            let value = serde_json::json!({"type":"button","button":button,"down":true});
            assert!(Action::parse(value.clone()).is_err());
            let parsed = Action::parse_native_user(value);
            if button == 6 {
                assert!(parsed.is_err());
            } else {
                let down = parsed.unwrap();
                state.dispatch(&down, |_| Ok(())).unwrap();
                state.dispatch(&down, |_| panic!("duplicate button")).unwrap();
            }
        }
        let mut buttons = vec![];
        state.release(|up| {
            let Action::Button { button, down: false } = up else { panic!() };
            buttons.push(*button);
            Ok(())
        }).unwrap();
        assert_eq!(buttons, [5, 4]);
    }

    #[test]
    fn a_repeat_cannot_acquire_a_key_or_duplicate_release_obligations() {
        let mut state = State::default();
        let key = Action::Key { vk: 13, down: true, modifiers: 16 };
        assert_eq!(state.key_repeat(13, 16), None);
        state.dispatch(&key, |_| Ok(())).unwrap();
        state.dispatch(&key, |_| panic!("duplicate down")).unwrap();
        assert_eq!(state.key_repeat(13, 0), None);
        assert_eq!(state.key_repeat(13, 16), Some(key));
        assert_eq!(state.held.len(), 1);
        state.dispatch(&Action::Key { vk: 0xa0, down: true, modifiers: 1 }, |_| Ok(())).unwrap();
        assert_eq!(state.key_repeat(0xa0, 1), None);
        state.release(|_| Ok(())).unwrap();
        assert_eq!(state.key_repeat(13, 16), None);
    }

    #[test]
    fn main_and_keypad_return_can_be_held_and_released_independently() {
        let mut held = State::default();
        let mut sent = Vec::new();
        for (down, modifiers) in [(true, 2), (true, 18), (false, 0), (false, 0)] {
            held.dispatch(
                &Action::Key {
                    vk: 13,
                    down,
                    modifiers,
                },
                |key| {
                    if let Action::Key {
                        down, modifiers, ..
                    } = key
                    {
                        sent.push((*down, *modifiers));
                    }
                    Ok(())
                },
            )
            .unwrap();
        }
        assert_eq!(sent, [(true, 2), (true, 18), (false, 0)]);
        assert_eq!(held.held.len(), 1);
        held.release(|key| {
            assert_eq!(
                *key,
                Action::Key {
                    vk: 13,
                    down: false,
                    modifiers: 16
                }
            );
            Ok(())
        })
        .unwrap();
        assert!(held.held.is_empty());
    }
}
