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
        let action: Self = serde_json::from_value(value).map_err(|_| INVALID)?;
        let valid = match &action {
            Self::Move { x, y } => (0.0..=1000.0).contains(x) && (0.0..=1000.0).contains(y),
            Self::Button { button, .. } => (1..=3).contains(button),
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

#[derive(Default)]
pub(crate) struct State {
    pub(super) held: Vec<(Control, u8)>,
    pub(super) manual: Option<Instant>,
    last_input: Option<Instant>,
    #[cfg(windows)]
    pub(super) pending_snapshot: bool,
}

impl State {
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
        let owned = self.held.iter().position(|(id, _)| *id == control);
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
