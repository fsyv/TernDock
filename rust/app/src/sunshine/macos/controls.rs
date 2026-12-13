use super::{
    AgentClipboard, AgentClipboardKind, Connection, Duration, Instant, Output, Session, Value,
    error,
    input::{Action, INVALID, MANUAL, QUIET_TIME, STALE, State},
    json,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use deskferry_stream::{AGENT_CLIPBOARD_OUTGOING_LIMIT, GamepadState};
use serde::Deserialize;
use std::{fs, io::Write, sync::Arc};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Controls {
    user: State,
    agent: State,
    focus: bool,
    pad: bool,
    clipboard: Option<arboard::Clipboard>,
    previous: Option<[u8; 32]>,
    next_poll: Option<Instant>,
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

impl Controls {
    pub(super) fn release(&mut self, link: &mut Connection) -> Result<(), String> {
        self.agent.release(|up| up.send(link, (0, 0)))?;
        self.release_manual(link)
    }

    // A minimized viewer relinquishes local devices, not an independently
    // authorized protocol action running in the background.
    fn release_manual(&mut self, link: &mut Connection) -> Result<(), String> {
        self.user.release(|up| up.send(link, (0, 0)))?;
        self.pad = false;
        link.release_gamepads().map_err(error)?;
        self.blur(link);
        Ok(())
    }

    fn blur(&mut self, link: &Connection) {
        self.focus = false;
        self.clipboard = None;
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
        if !self.focus || config["viewOnly"] != false || config["clipboard"] != true {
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
        if self.clipboard.is_none() {
            // Focus establishes a baseline. Never send pre-existing local text
            // or remote changes received before this view had input ownership.
            let Ok(mut clipboard) = arboard::Clipboard::new() else {
                return Ok(());
            };
            self.previous = clipboard.get_text().ok().as_deref().map(digest);
            self.clipboard = Some(clipboard);
            output.clipboard.lock().unwrap().take();
            let _ = link.set_clipboard_owner(true);
            return Ok(());
        }
        let clipboard = self.clipboard.as_mut().unwrap();
        let incoming = output.clipboard.lock().unwrap().take();
        if let Some(text) = incoming {
            let hash = digest(&text);
            if self.previous != Some(hash) && clipboard.set_text(text).is_ok() {
                self.previous = Some(hash);
            }
        } else if let Ok(text) = clipboard.get_text() {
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
        config: &Value,
        size: (u32, u32),
        event: Value,
    ) -> Result<(), String> {
        if config["viewOnly"] != false {
            return Err("仅观看模式已禁止输入。".into());
        }
        if event["type"] == "blur" {
            return self.release_manual(link);
        }
        if event["type"] == "focus" {
            self.focus = true;
            return Ok(());
        }
        if !self.focus {
            return Ok(());
        }
        self.preempt(session, link)?;
        match event["type"].as_str() {
            Some("gamepad") if config["gamepad"] == true => {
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
                self.pad = state.is_some_and(|s| s != GamepadState::default());
                link.send_gamepad(0, state).map_err(error)
            }
            Some("relative") if config["lockMouse"] == true => {
                let (dx, dy): (i16, i16) =
                    serde_json::from_value(event["delta"].clone()).map_err(error)?;
                link.mouse_move(dx, dy).map_err(error)
            }
            _ => self
                .user
                .dispatch(&Action::parse(event)?, |action| action.send(link, size)),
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
                if self.pad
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
        output: &Output,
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
            Some("screenshot") => save_frame(output),
            Some("manualInput") if targeting_current => {
                let event = msg["event"].take();
                if let Err(reason) = self.manual(session, link, cfg, size, event) {
                    self.release(link)?;
                    session.notify_player(json!({"type":"status","message":reason}));
                }
                return Ok(());
            }
            Some("paste" | "ctrlAltDel") if cfg["viewOnly"] == false => {
                self.preempt(session, link)?;
                if msg["type"] == "paste" {
                    let text = arboard::Clipboard::new()
                        .and_then(|mut c| c.get_text())
                        .map_err(error);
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
                let mut reply = result.unwrap_or_else(|reason| json!({"ok":false,"error":reason}));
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
