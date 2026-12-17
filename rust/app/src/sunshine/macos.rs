//! macOS hosts Moonlight in process. Its global transport state is protected by
//! an exclusive lease. No native input event or capture targets the local desktop.
mod capture;
mod controls;
#[path = "../../../sunshine-player/src/desktop_input.rs"]
mod input;

use super::{AppLock, Session, error, hosts};
use deskferry_stream::{
    AgentClipboard, AgentClipboardKind, AudioConfig, Clipboard, ClipboardKind, Config, Connection,
    Frame, Sink, Status, VIDEO_H264, VideoConfig, macos::Media,
};
use deskferry_sunshine::{DisplayTarget, LaunchOptions};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tauri::Manager;

static PLAYER: Mutex<()> = Mutex::new(());

#[derive(Default, Clone, Copy)]
struct Video {
    size: (u32, u32),
    hardware: bool,
    count: u64,
    decode_ms: f64,
}

struct Output {
    surface: Arc<Media>,
    video: Mutex<Video>,
    hardware: bool,
    verified: AtomicBool,
    ended: AtomicBool,
    volume: AtomicU8,
    clipboard: Mutex<Option<String>>,
}

impl Output {
    fn receive_text(&self, bytes: &[u8]) {
        if self.verified.load(Ordering::Acquire)
            && !bytes.is_empty()
            && bytes.len() <= 60_000
            && let Ok(text) = std::str::from_utf8(bytes)
            && !text.contains('\0')
        {
            *self.clipboard.lock().unwrap() = Some(text.into());
        }
    }
}

impl Sink for Output {
    fn video_setup(&self, config: VideoConfig) -> bool {
        config.format == VIDEO_H264
            && (1..=8192).contains(&config.width)
            && (1..=8192).contains(&config.height)
    }

    fn video(&self, frame: Frame<'_>) -> bool {
        let start = Instant::now();
        let Some((w, h, hardware)) = self.surface.decode(frame.data, self.hardware) else {
            return false;
        };
        let mut video = self.video.lock().unwrap();
        video.count += 1;
        video.size = (w, h);
        video.hardware = hardware;
        video.decode_ms = start.elapsed().as_secs_f64() * 1000.0;
        true
    }

    fn status(&self, status: Status) {
        if matches!(status, Status::Terminated(_)) {
            self.ended.store(true, Ordering::Release);
        }
    }

    fn audio_setup(&self, config: AudioConfig) -> bool {
        if config.sample_rate == 48000
            && config.channels == 2
            && config.streams == 1
            && config.coupled_streams == 1
        {
            self.surface.setup_audio(config.samples_per_frame);
        }
        // Keep the video session usable when the audio device is unavailable.
        true
    }

    fn audio(&self, packet: &[u8]) {
        if self.verified.load(Ordering::Acquire) && !packet.is_empty() {
            self.surface
                .audio(packet, self.volume.load(Ordering::Relaxed));
        }
    }

    fn clipboard(&self, item: Clipboard<'_>) {
        if item.kind == ClipboardKind::Text {
            self.receive_text(item.data);
        }
    }

    fn clipboard_raw(&self, packet: &[u8]) {
        if let Ok(item) = AgentClipboard::decode(packet)
            && item.kind == AgentClipboardKind::Text
        {
            self.receive_text(item.bytes);
        }
    }
}

fn number(config: &Value, key: &str, range: std::ops::RangeInclusive<u32>) -> Result<u32, String> {
    config[key]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|n| range.contains(n))
        .ok_or_else(|| format!("无效的串流参数 {key}"))
}

fn volume(config: &Value) -> u8 {
    if config["audio"] == true {
        config["volume"].as_u64().unwrap_or(100).min(100) as u8
    } else {
        0
    }
}

fn validate(config: &Value) -> Result<(), String> {
    for (field, range) in [
        ("width", 320..=8192),
        ("height", 200..=8192),
        ("fps", 1..=480),
        ("bitrate", 1..=1000),
    ] {
        number(config, field, range)?;
    }
    if !matches!(config["codec"].as_str(), Some("auto" | "h264"))
        || config["hdr"] == true
        || config["chroma444"] == true
    {
        return Err(
            "macOS 当前支持 H.264 SDR 4:2:0，请选择自动或 H.264，关闭 HDR 和 4:4:4。".into(),
        );
    }
    if config["microphone"] == true {
        return Err("macOS 串流暂不支持麦克风，请在主机设置中关闭。".into());
    }
    Ok(())
}

fn needs_reopen(old: &Value, new: &Value) -> bool {
    [
        "width",
        "height",
        "resolution",
        "fps",
        "followRefresh",
        "displayId",
        "hostAudio",
        "audio",
        "hardware",
        "bitrate",
        "autoBitrate",
        "quality",
    ]
    .iter()
    .any(|key| old[*key] != new[*key])
}

#[derive(PartialEq)]
enum Next {
    Closed,
    Restart,
    Interrupted,
}

// A launch GET has side effects. A malformed or lost response is not
// evidence that the app failed to start, and must not trigger another launch.
fn launch_failure(reason: &deskferry_sunshine::Error) -> Value {
    use deskferry_sunshine::Error;
    let code = match reason {
        Error::DisplayDeferred { .. } => "DISPLAY_CONFIG_DEFERRED",
        Error::NoActiveDisplay { .. } => "NO_ACTIVE_DISPLAY",
        Error::VirtualTopology { .. } => "DISPLAY_UNAVAILABLE",
        Error::NoAppToResume => "NO_APP_TO_RESUME",
        Error::Network { source, .. } if source.is_connect() => "START_FAILED",
        Error::Timeout(_) | Error::Network { .. } | Error::Response(_) => {
            return json!({
                "type":"error", "startCode":"START_UNCONFIRMED",
                "message":"无法确认串流是否已启动。已停止自动重试，请检查主机上的 Sunshine 会话后重新连接。"
            });
        }
        _ => "START_FAILED",
    };
    json!({"type":"error","startCode":code,"message":reason.to_string()})
}

impl super::View {
    fn has_played_app(&self) -> bool {
        // connection_id is minted on ready and survives reconnecting.
        !self.stopped && self.input["appId"].is_u64() && !self.connection_id.is_nil()
    }
}

impl Session {
    fn current(&self) -> bool {
        !self.view.lock().unwrap().stopped && self.app.state::<AppLock>().require_unlocked().is_ok()
    }

    fn notify_player(self: &Arc<Self>, event: Value) {
        self.handle_output(event, 0);
    }

    pub(super) fn supervise(
        self: &Arc<Self>,
        rx: mpsc::Receiver<Value>,
        peers: Vec<Value>,
    ) -> Result<(), String> {
        let _exclusive = PLAYER
            .try_lock()
            .map_err(|_| "macOS 一次只能打开一路 Sunshine 串流，请先关闭原串流。")?;
        let mut generation = 0_u64;
        let mut retries = 0;
        let mut identity = None;
        let mut recovery = capture::Recovery::default();
        while self.current() {
            generation += 1;
            let input = self.view.lock().unwrap().input.clone();
            validate(&input["config"])?;
            let prepared = match hosts::prepare(&self.app, &input, &peers) {
                Ok(host) => host,
                Err(reason) if retries > 0 && retries < 6 => {
                    self.notify_player(json!({"type":"status","message":reason}));
                    retries += 1;
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
                Err(reason) => return Err(reason),
            };
            let id = (
                prepared.info.id.clone(),
                prepared.info.capture_output_id.clone(),
                prepared.app_id,
            );
            if identity.get_or_insert_with(|| id.clone()) != &id {
                return Err("Sunshine 主机、固定输出或应用入口已改变，请重新打开会话。".into());
            }
            if retries > 0 && input.get("appId").is_some() && prepared.info.current_app.is_none() {
                // Only an authenticated, identity-checked idle host can end an
                // app window. A failed first launch must remain actionable.
                if self.view.lock().unwrap().has_played_app() {
                    self.close_if_current();
                    break;
                }
                return Err("应用已结束，请从远程应用中重新打开。".into());
            }
            let started = Instant::now();
            let result = self.play(
                &rx,
                prepared,
                input["config"].clone(),
                generation,
                &mut recovery,
            );
            if let Some(media) = self.view.lock().unwrap().surface.take() {
                media.hide();
            }
            if !self.current() {
                break;
            }
            match result? {
                Next::Closed => break,
                Next::Restart => retries = 0,
                Next::Interrupted => {
                    if started.elapsed() >= Duration::from_secs(30) {
                        retries = 0;
                    }
                    if self.view.lock().unwrap().input["config"]["autoReconnect"] != true
                        || retries >= 6
                    {
                        return Err("Sunshine 串流已中断，请检查主机后重连。".into());
                    }
                    retries += 1;
                }
            }
            self.notify_player(json!({"type":"reconnecting"}));
            if retries != 0 {
                std::thread::sleep(Duration::from_secs(3));
            }
        }
        Ok(())
    }

    fn play(
        self: &Arc<Self>,
        rx: &mpsc::Receiver<Value>,
        host: hosts::Prepared,
        mut config: Value,
        generation: u64,
        recovery: &mut capture::Recovery,
    ) -> Result<Next, String> {
        let mut options = LaunchOptions {
            app_id: host.app_id,
            width: number(&config, "width", 320..=8192)?,
            height: number(&config, "height", 200..=8192)?,
            fps: number(&config, "fps", 1..=480)?,
            display: DisplayTarget::Default,
            play_audio_on_host: config["hostAudio"] == true,
        };
        if config["resolution"] == "local" || config["followRefresh"] == true {
            let owner = self.view.lock().unwrap().owner.clone();
            let window = self
                .app
                .get_webview_window(&owner)
                .ok_or("串流窗口已关闭。")?;
            let [width, height, fps] =
                deskferry_stream::macos::screen_mode(super::window_id(&window)?)
                    .ok_or("无法确认本机显示器参数，请选择固定分辨率和帧率。")?;
            if config["resolution"] == "local" {
                options.width = width.clamp(320, 8192) & !1;
                options.height = height.clamp(200, 8192) & !1;
            }
            if config["followRefresh"] == true && fps > 0 {
                options.fps = fps.min(480);
            }
        }
        let plan = match capture::prepare(&host, &config, &mut options, recovery) {
            Ok(plan) => plan,
            Err(message) => {
                self.notify_player(
                    json!({"type":"error","startCode":"DISPLAY_UNAVAILABLE","message":message}),
                );
                return Ok(Next::Closed);
            }
        };
        let watch_desktop = host.info.capture_output_id.is_none()
            && self.view.lock().unwrap().input.get("appId").is_none()
            && matches!(
                plan,
                capture::Plan::Default
                    | capture::Plan::Headless(_)
                    | capture::Plan::ResumeHeadless(_)
            );
        let mut black = deskferry_stream::BlackWatch::default();
        let requested_mbps = if config["autoBitrate"] == true {
            let quality = match config["quality"].as_str() {
                Some("smooth") => 0.65,
                Some("high") => 1.5,
                _ => 1.0,
            };
            deskferry_stream::automatic_bitrate_mbps(
                options.width,
                options.height,
                options.fps,
                quality,
                false,
            )
        } else {
            number(&config, "bitrate", 1..=1000)?
        };
        if !self.current() {
            return Ok(Next::Closed);
        }
        let launch = match host.client.start(&host.info, &options) {
            Ok(launch) => launch,
            Err(deskferry_sunshine::Error::DisplayDeferred {
                recoverable: true, ..
            }) if config["autoReconnect"] == true => return Ok(Next::Interrupted),
            Err(reason) => {
                self.notify_player(launch_failure(&reason));
                return Ok(Next::Closed);
            }
        };
        if !self.current() {
            return Ok(Next::Closed);
        }
        let output = Arc::new(Output {
            surface: Arc::new(Media::new().ok_or("无法初始化 macOS 播放器。")?),
            video: Mutex::default(),
            hardware: config["hardware"] != false,
            verified: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            volume: AtomicU8::new(volume(&config)),
            clipboard: Mutex::default(),
        });
        let stream = Config {
            host: host.address,
            app_version: host.info.app_version,
            gfe_version: Some(host.info.gfe_version),
            rtsp_url: launch.rtsp_url,
            server_codec_modes: host.info.codec_modes,
            width: options.width,
            height: options.height,
            fps: options.fps,
            bitrate_kbps: requested_mbps * 1000,
            remote_input_key: launch.input_key,
            remote_input_iv: launch.input_iv,
            audio: config["audio"] == true,
        };
        let mut link = match Connection::start(stream, output.clone()) {
            Ok(link) => link,
            Err(reason) if generation > 1 && config["autoReconnect"] == true => {
                self.notify_player(json!({"type":"status","message":error(reason)}));
                return Ok(Next::Interrupted);
            }
            Err(reason) => return Err(error(reason)),
        };
        if !self.current() {
            return Ok(Next::Closed);
        }
        let returning = match plan.verify(&host.client, || {
            !self.current() || output.ended.load(Ordering::Acquire)
        }) {
            Ok(returning) => returning,
            Err(_)
                if self.current()
                    && matches!(plan, capture::Plan::Headless(_))
                    && config["autoReconnect"] == true
                    && recovery.resume_started(host.app_id) =>
            {
                self.notify_player(json!({"type":"status",
                    "message":"正在重新核对临时虚拟屏和运行中的应用…"}));
                return Ok(Next::Interrupted);
            }
            Err(message) => {
                self.notify_player(
                    json!({"type":"error","startCode":"DISPLAY_UNAVAILABLE","message":message}),
                );
                return Ok(Next::Closed);
            }
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while output.video.lock().unwrap().count == 0 {
            if !self.current() {
                return Ok(Next::Closed);
            }
            if output.ended.load(Ordering::Acquire) {
                return Ok(Next::Interrupted);
            }
            if Instant::now() > deadline {
                self.notify_player(json!({"type":"error","startCode":"NO_FIRST_FRAME",
                    "message":"VideoToolbox 未收到可解码的 H.264 首帧。"}));
                return Ok(Next::Closed);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        recovery.verified(returning);
        self.view.lock().unwrap().surface = Some(output.surface.clone());
        output.verified.store(true, Ordering::Release);
        let mut desktop_generation = generation << 32;
        self.notify_player(json!({"type":"ready","desktopGeneration":desktop_generation}));
        self.place()?;
        let mut controls = controls::Controls::default();
        let mut stats = Instant::now();
        let mut previous_bytes = None;
        let initial = *output.video.lock().unwrap();
        let mut count = initial.count;
        let mut submitted = output.surface.submitted_frames();
        let mut size = initial.size;
        let mut last_frame = Instant::now();
        while self.current() {
            if output.ended.load(Ordering::Acquire) {
                return Ok(Next::Interrupted);
            }
            let video = *output.video.lock().unwrap();
            if video.size != size {
                // The next approval must refer to the newly decoded desktop.
                self.notify_player(json!({"type":"desktopPreempt"}));
                controls.release(&mut link)?;
                black = Default::default();
                desktop_generation += 1;
                self.notify_player(json!({"type":"ready","desktopGeneration":desktop_generation}));
                size = video.size;
                self.place()?;
            }
            if stats.elapsed() >= Duration::from_secs(1) {
                let elapsed = stats.elapsed();
                let decoded_fps = (video.count - count) as f64 / elapsed.as_secs_f64();
                let enqueued = output.surface.submitted_frames();
                let submitted_fps = (enqueued - submitted) as f64 / elapsed.as_secs_f64();
                submitted = enqueued;
                if video.count != count {
                    last_frame = Instant::now();
                }
                if last_frame.elapsed() >= Duration::from_secs(12) {
                    return Ok(Next::Interrupted);
                }
                let new_frame = video.count != count;
                count = video.count;
                stats = Instant::now();
                let net = link.network_stats().map_err(error)?;
                let bitrate = net.video_mbps(previous_bytes, elapsed);
                previous_bytes = Some(net.video_bytes);
                if watch_desktop
                    && config["viewOnly"] == false
                    && new_frame
                    && black.sample(bitrate.is_some_and(|rate| rate > 3.0), || {
                        output.surface.is_black()
                    })
                {
                    let _ = link.request_keyframe();
                }
                let audio_output = (config["audio"] == true)
                    .then(|| json!({"state":output.surface.audio_status()}));
                self.notify_player(json!({"type":"stats","width":size.0,"height":size.1,"codec":"H.264",
                    "audioOutput":audio_output,"blackDesktop":black.confirmed(),
                    "hardware":video.hardware,"decodedFps":decoded_fps,"submittedFps":submitted_fps,"decodeMs":video.decode_ms,
                    "loss":net.video_frame_loss_percent,"latency":net.control_rtt_ms,"bitrate":bitrate,
                    "targetBitrate":requested_mbps,"requestedBitrate":requested_mbps}));
            }
            controls.tick(self, &link, &output, &config)?;
            let mut msg = match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Ok(Next::Closed),
            };
            if !self.current() {
                break;
            }
            match msg["type"].as_str() {
                Some("stop") => break,
                Some("reconnect") => return Ok(Next::Restart),
                Some("rebuildDesktop") => {
                    // Consent only covers the desktop and generation that showed the prompt.
                    let stale = || {
                        if !self.current() || output.ended.load(Ordering::Acquire) {
                            return true;
                        }
                        let view = self.view.lock().unwrap();
                        !view.ready
                            || view.desktop_generation != desktop_generation
                            || view.input["config"]["viewOnly"] != false
                            || view.input.get("appId").is_some()
                            || output.video.lock().unwrap().size != size
                    };
                    if !watch_desktop
                        || !black.confirmed()
                        || msg["generation"].as_u64() != Some(desktop_generation)
                        || stale()
                        || !output.surface.is_black()
                    {
                        self.notify_player(
                            json!({"type":"status","message":"桌面状态已变化，已取消重建。"}),
                        );
                        continue;
                    }
                    controls.release(&mut link)?;
                    let apps = host.client.apps().map_err(error)?;
                    let mut desktops = apps.iter().filter(|app| app.is_desktop());
                    if desktops.next().map(|app| app.id) != Some(host.app_id)
                        || desktops.next().is_some()
                        || stale()
                        || !output.surface.is_black()
                    {
                        self.notify_player(
                            json!({"type":"status","message":"主机桌面已变化，已取消重建。"}),
                        );
                        continue;
                    }
                    self.notify_player(json!({"type":"desktopPreempt"}));
                    // Ending video is expected while cancel_checked waits for the host to go idle.
                    host.client
                        .cancel_checked(&host.info.id, host.app_id, || !self.current())?;
                    *recovery = Default::default();
                    return Ok(Next::Restart);
                }
                Some("configure") => {
                    let next = msg["config"].take();
                    let result = validate(&next);
                    let reopen = needs_reopen(&config, &next);
                    if result.is_ok() {
                        if reopen
                            || ["gamepad", "viewOnly", "clipboard", "lockMouse"]
                                .iter()
                                .any(|key| next[*key] != config[*key])
                        {
                            controls.release(&mut link)?;
                        }
                        output.volume.store(volume(&next), Ordering::Release);
                    }
                    self.notify_player(json!({"type":"configReply","requestId":msg["requestId"],
                        "ok":result.is_ok(),"error":result.as_ref().err()}));
                    if result.is_ok() && self.view.lock().unwrap().input["config"] == next {
                        if next["viewOnly"] != config["viewOnly"] {
                            black = Default::default();
                        }
                        config = next;
                        if reopen {
                            return Ok(Next::Restart);
                        }
                        self.place()?;
                    }
                }
                _ => controls.command(
                    self,
                    &mut link,
                    &output,
                    &config,
                    desktop_generation,
                    size,
                    msg,
                )?,
            }
        }
        Ok(Next::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn macos_idle_host_only_finishes_a_previously_playing_remote_app() {
        let mut view = super::super::View {
            input: json!({"appId": 7}),
            ..Default::default()
        };
        assert!(!view.has_played_app());
        assert!(view.accept_player_event(&json!({"type":"ready"})));
        assert!(view.accept_player_event(&json!({"type":"reconnecting"})));
        assert!(view.has_played_app());
        view.input = json!({});
        assert!(!view.has_played_app());
        view.input = json!({"appId": 7});
        view.stopped = true;
        assert!(!view.has_played_app());
    }

    #[test]
    fn macos_launch_classification_preserves_remote_app_recovery_hints() {
        use deskferry_sunshine::Error;
        for reason in [
            Error::Response("launch"),
            Error::Response("sessionUrl0"),
            Error::Timeout("resume"),
        ] {
            let event = launch_failure(&reason);
            assert_eq!(event["type"], "error");
            assert_eq!(event["startCode"], "START_UNCONFIRMED");
        }
        for (reason, code) in [
            (
                Error::NoActiveDisplay { stage: "launch" },
                "NO_ACTIVE_DISPLAY",
            ),
            (Error::NoAppToResume, "NO_APP_TO_RESUME"),
            (
                Error::VirtualTopology { stage: "resume" },
                "DISPLAY_UNAVAILABLE",
            ),
            (
                Error::DisplayDeferred {
                    stage: "launch",
                    recoverable: false,
                },
                "DISPLAY_CONFIG_DEFERRED",
            ),
        ] {
            let event = launch_failure(&reason);
            assert_eq!(event["startCode"], code);
            assert_eq!(event["message"], reason.to_string());
        }
    }

    #[test]
    fn macos_config_rejects_unimplemented_codecs_and_reopens_only_on_transport_changes() {
        let mut cfg = json!({"width":1920,"height":1080,"fps":60,"bitrate":20,"codec":"auto"});
        assert!(validate(&cfg).is_ok());
        let original = cfg.clone();
        cfg["viewOnly"] = json!(true);
        assert!(!needs_reopen(&original, &cfg));
        cfg["fps"] = json!(120);
        assert!(needs_reopen(&original, &cfg));
        cfg["codec"] = json!("av1");
        assert!(validate(&cfg).is_err());
    }
}
