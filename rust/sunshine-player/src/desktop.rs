//! Private, generation-bound requests from the supervisor. Read the decoder
//! and send directly to Moonlight. Never touch the local desktop or clipboard.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};

#[path = "desktop_input.rs"]
mod input;
mod native;
mod native_input;
use input::{Action, INVALID, MANUAL, QUIET_TIME, STALE};
#[cfg(test)]
use input::{HOLD_TIMEOUT, axis};
pub(super) use input::{State, text_parts};
pub(super) use native::NativeControl;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Request {
    request_id: String,
    desktop_generation: Option<u64>,
    op: String,
    #[serde(default)]
    event: Value,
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
