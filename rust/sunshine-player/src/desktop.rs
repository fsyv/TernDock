//! Private, generation-bound requests from the supervisor. Read the decoder
//! and send directly to Moonlight. Never touch the local desktop or clipboard.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};

const QUIET_TIME: Duration = Duration::from_millis(350);
// The supervisor times out an individual command after eight seconds. A
// renderer that stops responding mid-drag must not leave the button held.
const HOLD_TIMEOUT: Duration = Duration::from_secs(8);
const STALE: &str = "串流画面已变化，请重新截图后操作。";
const MANUAL: &str = "用户正在操作远程桌面，已停止自动输入。";
const INVALID: &str = "无效的远程桌面操作。";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Request {
    request_id: String,
    desktop_generation: Option<u64>,
    op: String,
    #[serde(default)]
    event: Value,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum Action {
    Move { x: f64, y: f64 },
    Button { button: u8, down: bool },
    Key { vk: u8, down: bool, modifiers: u8 },
    Text { text: String },
    Scroll { vertical: i16, horizontal: i16 },
}

#[derive(Clone, Copy, PartialEq)]
enum Control {
    Key(u8),
    Button(u8),
}

impl Action {
    fn parse(value: Value) -> Result<Self, String> {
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

    fn send(&self, link: &Connection, size: (u32, u32)) -> Result<(), String> {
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

fn axis(value: f64, size: u32) -> i16 {
    (value * f64::from(size.saturating_sub(1)) / 1000.0).round() as i16
}

#[derive(Default)]
pub(super) struct State {
    held: Vec<(Control, u8)>,
    manual: Option<Instant>,
    last_input: Option<Instant>,
    pending_snapshot: bool,
}

impl State {
    fn expired(&self, now: Instant) -> bool {
        !self.held.is_empty()
            && self
                .last_input
                .is_some_and(|at| now.duration_since(at) >= HOLD_TIMEOUT)
    }

    fn dispatch(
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

    fn release(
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

pub(super) struct Snapshot {
    request: Request,
    size: (u32, u32),
    png: Result<String, String>,
}

fn encode((width, height): (u32, u32), pixels: &[u8]) -> Result<String, String> {
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive)
        .write_image(pixels, width, height, ExtendedColorType::Rgba8)
        .map_err(|_| "远端画面编码失败。")?;
    Ok(STANDARD.encode(png))
}

type EncodedFrame = ((u32, u32), String);

impl Request {
    fn reply(self, result: Result<Option<EncodedFrame>, String>) {
        let mut response = json!({
            "type":"desktopReply", "requestId":self.request_id,
            "desktopGeneration":self.desktop_generation, "ok":result.is_ok()
        });
        match result {
            Err(message) => response["error"] = Value::String(message),
            Ok(Some(((width, height), png))) => {
                response["width"] = json!(width);
                response["height"] = json!(height);
                response["png"] = Value::String(png);
            }
            Ok(None) => {}
        }
        emit(response);
    }
}

impl Session {
    fn desktop_ready(&self, request: &Request) -> bool {
        self.ready
            && self.input_target_ready()
            && self.sink.generation == self.capture_generation
            && request.desktop_generation == Some(self.capture_generation)
            && !self.connect_cancel.load(Ordering::Acquire)
            && !self.sink.terminated.load(Ordering::Acquire)
            && self.switch_at.is_none()
            && self.resize_deadline.is_none()
    }

    pub(super) fn desktop_request(&mut self, mut request: Request) {
        if !self.desktop_ready(&request) {
            return request.reply(Err(STALE.into()));
        }
        let result = match request.op.as_str() {
            "release" => self.release_desktop(),
            "input" if self.settings.view_only => Err("仅观看模式已禁止远端输入。".into()),
            "input" => {
                let action = Action::parse(request.event.take());
                action.and_then(|action| self.desktop_input(&action))
            }
            "snapshot" if self.desktop.pending_snapshot => Err("上一次截图尚未完成。".into()),
            "snapshot" => {
                let Some(video) = self.video.as_mut() else {
                    return request.reply(Err(STALE.into()));
                };
                let (width, height, pixels) = match video.snapshot() {
                    Ok(frame) => frame,
                    Err(err) => return request.reply(Err(err.to_string())),
                };
                self.desktop.pending_snapshot = true;
                let proxy = self.proxy.clone();
                std::thread::spawn(move || {
                    let size = (width, height);
                    let png = encode(size, &pixels);
                    let _ =
                        proxy.send_event(Event::DesktopSnapshot(Snapshot { request, size, png }));
                });
                return;
            }
            _ => Err(INVALID.into()),
        };
        if result.is_err() && (request.op == "release" || self.release_desktop().is_err()) {
            self.end_failed_desktop_input();
        }
        request.reply(result.map(|_| None));
    }

    pub(super) fn desktop_snapshot_ready(&mut self, snapshot: Snapshot) {
        self.desktop.pending_snapshot = false;
        if !self.desktop_ready(&snapshot.request) || self.video_size != Some(snapshot.size) {
            return snapshot.request.reply(Err(STALE.into()));
        }
        snapshot
            .request
            .reply(snapshot.png.map(|png| Some((snapshot.size, png))));
    }

    fn desktop_input(&mut self, action: &Action) -> Result<(), String> {
        if self
            .desktop
            .manual
            .is_some_and(|at| at.elapsed() < QUIET_TIME)
            || self.input.has_manual_input()
            || self.ime_composing
            || self.pending_paste.is_some()
            || self.poll_gamepads()
        {
            return Err(MANUAL.into());
        }
        let size = self.video_size.ok_or(STALE)?;
        let link = self.connection.as_ref().ok_or(STALE)?;
        self.desktop
            .dispatch(action, |event| event.send(link, size))
    }

    pub(super) fn release_desktop(&mut self) -> Result<(), String> {
        let link = self.connection.as_ref();
        self.desktop
            .release(|up| up.send(link.ok_or(STALE)?, (0, 0)))
    }

    fn end_failed_desktop_input(&mut self) {
        // If the control channel rejected key-up twice, tear down this link
        // so the host resets its input before a human takes over.
        self.disconnect();
        emit(json!({"type":"error","message":"主机未接受按键释放，串流已断开，请重新连接。"}));
    }

    pub(super) fn expire_desktop_input(&mut self, now: Instant) {
        if self.desktop.expired(now) {
            self.preempt_desktop();
        }
    }

    pub(super) fn preempt_desktop(&mut self) {
        if !self.ready {
            return;
        }
        let previous = self.desktop.manual.replace(Instant::now());
        if !self.desktop.held.is_empty() || previous.is_none_or(|at| at.elapsed() >= QUIET_TIME) {
            if self.release_desktop().is_err() {
                self.end_failed_desktop_input();
            }
            emit(json!({"type":"desktopPreempt", "desktopGeneration":self.capture_generation}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u8, down: bool, modifiers: u8) -> Action {
        Action::Key {
            vk,
            down,
            modifiers,
        }
    }

    #[test]
    fn private_command_and_event_format_match_the_desktop_supervisor() {
        for op in ["input", "snapshot", "release"] {
            let command = json!({
                "type":"desktopRequest", "requestId":"test", "desktopGeneration":42,
                "op":op, "event":{"type":"move","x":1000,"y":0}
            });
            let Command::DesktopRequest(request) = serde_json::from_value(command).unwrap() else {
                panic!("desktop command expected");
            };
            assert_eq!(request.request_id, "test");
            assert_eq!(request.desktop_generation, Some(42));
            assert_eq!(request.op, op);
            assert_eq!(
                Action::parse(request.event).unwrap(),
                Action::Move { x: 1000.0, y: 0.0 }
            );
        }
        assert_eq!(axis(0.0, 3840), 0);
        assert_eq!(axis(500.0, 3840), 1920);
        assert_eq!(axis(1000.0, 3840), 3839);
        for value in [
            json!({"type":"move","x":1001,"y":100}),
            json!({"type":"move","x":0,"y":-1}),
            json!({"type":"key","vk":0,"modifiers":2,"down":true}),
            json!({"type":"button","button":4,"down":true}),
            json!({"type":"text","text":"test\0value"}),
            json!({"type":"scroll","vertical":65535,"horizontal":0}),
        ] {
            assert!(Action::parse(value).is_err());
        }
    }

    #[test]
    fn release_is_scoped_to_the_automation_chord_and_retries_an_interrupted_up() {
        let mut state = State::default();
        state
            .dispatch(&key(0xa2, false, 0), |_| panic!("unowned release"))
            .unwrap();
        for action in [
            key(0xa2, true, 2),
            key(0x25, true, 18),
            Action::Button {
                button: 1,
                down: true,
            },
        ] {
            state.dispatch(&action, |_| Ok(())).unwrap();
            state
                .dispatch(&action, |_| panic!("duplicate down"))
                .unwrap();
        }
        assert!(!state.expired(Instant::now()));
        assert!(state.expired(Instant::now() + HOLD_TIMEOUT));
        let mut index = 0;
        let expected = [
            Action::Button {
                button: 1,
                down: false,
            },
            Action::Button {
                button: 1,
                down: false,
            },
            key(0x25, false, 16),
            key(0xa2, false, 0),
        ];
        state
            .release(|action| {
                assert_eq!(action, &expected[index]);
                index += 1;
                if index == 1 {
                    Err("unavailable".into())
                } else {
                    Ok(())
                }
            })
            .unwrap();
        assert_eq!(index, expected.len());
        assert!(!state.expired(Instant::now() + HOLD_TIMEOUT));
        state.release(|_| panic!("duplicate release")).unwrap();
    }

    #[test]
    fn explicit_key_up_survives_a_send_error_and_user_owned_inputs_stay_separate() {
        let mut state = State::default();
        state.dispatch(&key(65, true, 0), |_| Ok(())).unwrap();
        assert!(
            state
                .dispatch(&key(65, false, 0), |_| Err("failed".into()))
                .is_err()
        );
        let mut released = false;
        state
            .release(|action| {
                assert_eq!(action, &key(65, false, 0));
                released = true;
                Ok(())
            })
            .unwrap();
        assert!(released);
        let mut manual = InputRouter::default();
        manual.focus_changed(true);
        manual.key(KeyCode::ShiftLeft, true);
        assert!(manual.has_manual_input());
        state
            .release(|_| panic!("manual keys must remain held"))
            .unwrap();
        assert!(manual.has_manual_input());
        manual.key(KeyCode::ShiftLeft, false);
        assert!(!manual.has_manual_input());
    }

    #[test]
    fn snapshot_is_a_lossless_in_memory_png() {
        let pixels = [255, 0, 77, 255, 0, 255, 9, 255];
        let png = STANDARD.decode(encode((2, 1), &pixels).unwrap()).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let image = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (2, 1));
        assert_eq!(image.as_raw().as_slice(), pixels);
    }
}
