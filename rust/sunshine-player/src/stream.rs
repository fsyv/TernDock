//! DeskFerry's Foundation transport and bounded decode queue. The thread that
//! opens the native connection never touches the HWND or the D3D device.
use super::*;
mod capture;
mod resume;
use capture::CapturePlan;
pub(super) use capture::VerifiedDisplay;
use deskferry_sunshine::Error as HostError;
use resume::DisplayRecovery;

const HANDOFF_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);

#[derive(Default)]
struct OpenPolicy {
    quick_probe: bool,
    early_virtual: bool,
    attach_only: bool,
}

pub(crate) enum OpenError {
    Retry(String),
    ProbeTimeout(String, Duration),
    UnconfirmedStart,
    Display(String),
    UnconfirmedAutomaticCapture(String),
    UnconfirmedVirtualCapture(String),
    Unavailable(String),
    Start(HostError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartRetry {
    VirtualActive,
    ReuseVirtual,
    RebuildDesktop,
    Launch,
    ResumeAtHostMode,
    Relaunch,
    NoFrame,
    ContinueDefault,
}

/// A transport reconnect can fail during display negotiation. Allow one
/// targeted recovery independently of the network backoff counter.
#[derive(Default, Debug, PartialEq, Eq)]
pub(super) enum StartBudget {
    #[default]
    Available,
    Activated,
    AttachOnly,
    Spent,
    DefaultAttempted,
}

impl StartBudget {
    pub(super) fn take_virtual(&mut self, action: StartRetry) -> bool {
        *self = match (&*self, action) {
            (Self::Available, StartRetry::VirtualActive) => Self::Activated,
            (Self::Available | Self::Activated, StartRetry::ReuseVirtual) => Self::AttachOnly,
            _ => return false,
        };
        true
    }

    pub(super) fn take(&mut self, display: &DisplayTarget) -> bool {
        if *self != Self::Available || *display == DisplayTarget::VirtualSecondary {
            return false;
        }
        *self = Self::Spent;
        true
    }

    pub(super) fn continue_default(&mut self, display: &DisplayTarget, fixed: bool) -> bool {
        if *self != Self::Spent || fixed || *display != DisplayTarget::Default {
            return false;
        }
        *self = Self::DefaultAttempted;
        true
    }
}

impl StartRetry {
    // A service restart during Windows sign-in may expose HTTPS seconds
    // before capture becomes available. Never retry a generic 503.
    pub(super) fn can_wait_for_capture(error: &HostError, had_frame: bool) -> bool {
        match error {
            HostError::DisplayDeferred { recoverable: true, .. }
            | HostError::NoActiveDisplay { .. } => true,
            HostError::CaptureNotReady { .. } | HostError::VirtualTopology { .. } => had_frame,
            _ => false,
        }
    }

    pub(super) fn for_error(error: &HostError) -> Option<Self> {
        match error {
            HostError::DisplayDeferred {
                stage: "resume",
                recoverable: true,
            }
            | HostError::NoActiveDisplay { stage: "resume" } => Some(Self::ResumeAtHostMode),
            HostError::DisplayDeferred {
                stage: "launch",
                recoverable: true,
            }
            | HostError::NoActiveDisplay { stage: "launch" } => Some(Self::Launch),
            HostError::NoAppToResume => Some(Self::Relaunch),
            _ => None,
        }
    }

    fn allowed(&self, current_app: Option<u32>, state: &str, desktop: u32) -> bool {
        let free = current_app.is_none() && state.ends_with("_SERVER_FREE");
        match self {
            Self::Launch | Self::Relaunch | Self::RebuildDesktop => free,
            Self::ResumeAtHostMode => current_app == Some(desktop),
            Self::ContinueDefault => {
                current_app == Some(desktop) && state.ends_with("_SERVER_BUSY")
            }
            Self::VirtualActive | Self::ReuseVirtual => {
                free || (current_app == Some(desktop) && state.ends_with("_SERVER_BUSY"))
            }
            Self::NoFrame => free || current_app == Some(desktop),
        }
    }

    fn check_virtual(self, display: &DisplayTarget, fixed: bool) -> bool {
        !matches!(self, Self::Relaunch | Self::ContinueDefault)
            && !fixed
            && *display == DisplayTarget::Default
    }
}

#[derive(Clone)]
pub(super) struct Recovery {
    pub client: Arc<deskferry_sunshine::PairedHost>,
    server_id: String,
    address: String,
    displays: Vec<Display>,
    pub(super) fixed_display: Option<String>,
    application: bool,
    display_state: DisplayRecovery,
    // Worker clones share one automatic VDD request per connection. Never
    // issue a second create when the first reply was lost during sign-in.
    virtual_requested: Arc<AtomicBool>,
    pub options: LaunchOptions,
    pub bitrate_kbps: u32,
    pub stream_options: StreamOptions,
    dynamic_range: DynamicRange,
    server_codec_modes: u32,
    follow_remote: bool,
    // Moonlight Common-C owns process-global state. New negotiations must
    // wait for any cancelled attempt and its native callbacks to finish.
    gate: Arc<Mutex<()>>,
}

impl Recovery {
    pub(super) fn prepare(
        address: &str,
        app_id: u32,
        application: bool,
        pairing: &[u8],
    ) -> Result<Self, String> {
        let endpoint = settings::endpoint(address, pairing)?;
        let client = endpoint.client;
        let info = client.info().map_err(|e| e.to_string())?;
        if info.id != endpoint.server_id || !info.paired {
            return Err("主机配对失效，请重新配对。".into());
        }
        let inventory = client.displays().ok();
        let mut recovery = Self {
            client,
            application,
            server_id: endpoint.server_id,
            address: endpoint.address,
            displays: Vec::new(),
            fixed_display: info.capture_output_id,
            display_state: DisplayRecovery::default(),
            virtual_requested: Arc::default(),
            options: LaunchOptions {
                app_id,
                ..Default::default()
            },
            bitrate_kbps: 0,
            stream_options: StreamOptions::default(),
            dynamic_range: DynamicRange::Sdr,
            server_codec_modes: info.codec_modes,
            follow_remote: false,
            gate: Arc::new(Mutex::new(())),
        };
        recovery.show_displays(inventory, None);
        Ok(recovery)
    }

    pub(super) fn configure(
        &mut self,
        window: &Window,
        settings: &Profile,
        monitor: Option<Monitor>,
    ) -> Result<(), String> {
        // Keep a verified automatic fallback for this player only. A new
        // connection starts from the host's unchanged display preference.
        if self.display_state.resuming {
            // A verified VDD can disappear before we decode its first frame.
            // Re-evaluate until ready, respecting an explicit in-flight edit.
            self.resume_after_interruption(settings);
        }
        let display_id = if self.display_state.temporary_virtual && settings.display_id.is_empty() {
            deskferry_sunshine::VIRTUAL_SECONDARY_ID
        } else {
            &settings.display_id
        };
        let (target, selected) = capture::select_display(
            display_id,
            self.fixed_display.as_deref(),
            self.display_state.return_display.as_deref(),
            &self.displays,
        )?;
        let profile = settings.resolved(monitor, selected.and_then(|d| d.width.zip(d.height)));
        // The user's VDD resolution must not be applied to the physical main
        // monitor when they explicitly return to automatic display selection.
        let restoring_primary =
            display_id.is_empty() && self.display_state.return_display.is_some();
        self.follow_remote = restoring_primary
            || (profile.resolution == Resolution::Remote
                && target != DisplayTarget::VirtualSecondary);
        self.options.width = profile.width;
        self.options.height = profile.height;
        self.options.fps = profile.fps;
        self.options.play_audio_on_host = profile.host_audio;
        self.options.display = target;
        self.bitrate_kbps = profile.bitrate_kbps(profile.fps);
        self.stream_options.video_fec_percentage = Some(-1);
        self.stream_options.microphone = profile.microphone;
        let mut detected = Capability {
            sdr: VIDEO_H264,
            chroma_444: 0,
            hdr10: 0,
        };
        if (profile.codec != crate::settings::CodecPreference::H264 || profile.chroma_444)
            && let Ok(raw) = window.window_handle()
            && let RawWindowHandle::Win32(handle) = raw.as_raw()
        {
            // The stream window owns this still-live handle for the duration of the probe.
            let found = unsafe {
                crate::video::display_capabilities(
                    handle.hwnd.get() as *mut _,
                    self.options.width,
                    self.options.height,
                )
            };
            detected = Capability {
                sdr: found.sdr_formats,
                chroma_444: found.sdr_444_formats,
                hdr10: if found.hdr_active && profile.hardware {
                    found.hdr10_formats
                } else {
                    0
                },
            };
        }
        let (formats, range) =
            video_mode::choose(&profile, detected.with_host_limits(self.server_codec_modes));
        self.dynamic_range = range;
        self.stream_options.video_formats = formats;
        Ok(())
    }

    pub(super) fn monitor_changes_mode(&self, next: &Self) -> bool {
        self.options.width != next.options.width
            || self.options.height != next.options.height
            || self.options.fps != next.options.fps
            || self.stream_options.video_formats != next.stream_options.video_formats
            || self.dynamic_range != next.dynamic_range
    }

    pub(super) fn matches_desktop(&self, selected: &str) -> bool {
        self.can_rebuild_desktop()
            && if self.options.display == DisplayTarget::VirtualSecondary
                && !self.display_state.temporary_virtual
            {
                selected == deskferry_sunshine::VIRTUAL_SECONDARY_ID
            } else {
                selected.is_empty()
            }
    }

    fn can_rebuild_desktop(&self) -> bool {
        !self.application
            && self.fixed_display.is_none()
            && matches!(
                self.options.display,
                DisplayTarget::Default | DisplayTarget::VirtualSecondary
            )
    }

    fn rebuild_desktop(&self, cancel: &AtomicBool) -> Result<(), OpenError> {
        if !self.can_rebuild_desktop() {
            return Err(OpenError::Display("请从主桌面连接重试。".into()));
        }
        let apps = self
            .client
            .apps()
            .map_err(|e| OpenError::Display(e.to_string()))?;
        let mut matches = apps.iter().filter(|a| a.is_desktop());
        if matches.next().map(|a| a.id) != Some(self.options.app_id) || matches.next().is_some() {
            return Err(OpenError::Display("主机桌面已变化，已取消重建。".into()));
        }
        self.client
            .cancel_checked(&self.server_id, self.options.app_id, || {
                cancel.load(Ordering::Acquire)
            })
            .map_err(OpenError::Display)?;
        crate::recovery_log::record("desktop-rebuilt");
        Ok(())
    }

    fn open(
        &self,
        cancel: &AtomicBool,
        retry: Option<StartRetry>,
        policy: OpenPolicy,
    ) -> Result<(Config, CapturePlan), OpenError> {
        // The failed managed connection is already gone. Probe live paths
        // after cache expiry, then re-check the app and pin before Resume.
        if retry == Some(StartRetry::RebuildDesktop) {
            self.rebuild_desktop(cancel)?;
        }
        let probing = Instant::now();
        let info = if policy.quick_probe {
            // Windows may accept TCP before the replacement HTTPS service is
            // listening. Poll only serverinfo here, never replay launch/resume.
            let mut result = self.client.info_with_timeout(HANDOFF_PROBE_TIMEOUT);
            for _ in 0..3 {
                if !matches!(&result, Err(HostError::Timeout(_)))
                    && !matches!(&result, Err(HostError::Network {source,..}) if source.is_connect()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
                if cancel.load(Ordering::Acquire) { return Err(OpenError::Retry("已取消".into())); }
                result = self.client.info_with_timeout(HANDOFF_PROBE_TIMEOUT);
            }
            result
        } else {
            self.client.info()
        }
        .map_err(|err| match err {
            HostError::Network { ref source, .. } if policy.quick_probe && source.is_connect() => {
                OpenError::ProbeTimeout(err.to_string(), probing.elapsed())
            }
            HostError::Timeout(_) if policy.quick_probe => {
                crate::recovery_log::record("serverinfo-timeout");
                OpenError::ProbeTimeout(err.to_string(), probing.elapsed())
            }
            _ => OpenError::Retry(err.to_string()),
        })?;
        if info.id != self.server_id || !info.paired {
            return Err(OpenError::Display(
                "主机身份或配对状态已改变，请重新配对。".into(),
            ));
        }
        if info.capture_output_id != self.fixed_display {
            return Err(OpenError::Display(
                "该实例的固定采集输出已改变，请重新打开连接。".into(),
            ));
        }
        if self.application
            && self.is_resuming()
            && info.current_app.is_none()
            && info.state.ends_with("_SERVER_FREE")
        {
            return Err(OpenError::Display(
                "应用已结束。请从远程应用中重新打开。".into(),
            ));
        }
        if self.is_resuming()
            && !matches!(
                retry,
                Some(StartRetry::ContinueDefault | StartRetry::RebuildDesktop)
            )
        {
            resume::check_desktop(info.current_app, &info.state, self.options.app_id)?;
        } else if retry.as_ref().is_some_and(|action| {
            !action.allowed(info.current_app, &info.state, self.options.app_id)
        }) {
            return Err(OpenError::Display(
                "主机的桌面会话已改变，已停止自动重试。请检查主机状态后重新连接。".into(),
            ));
        }
        if cancel.load(Ordering::Acquire) {
            return Err(OpenError::Retry("已取消".into()));
        }
        // Read the live layout *after* serverinfo. The HTTPS service may
        // disappear for several seconds while the console is handed over.
        if retry == Some(StartRetry::ContinueDefault)
            && (self.options.display != DisplayTarget::Default
                || self.fixed_display.is_some()
                || self.display_state.temporary_virtual
                || !self
                    .client
                    .observe_display_layout()
                    .is_ok_and(|layout| layout.has_only_stable_virtual_display()))
        {
            return Err(OpenError::Display(
                "无法确认虚拟屏是唯一活动屏幕，已停止自动恢复。请检查主机显示器后重新连接。".into(),
            ));
        }
        if self.is_resuming() {
            crate::recovery_log::record("desktop-available");
        }
        let mut options = self.options.clone();
        if matches!(
            retry,
            Some(StartRetry::VirtualActive | StartRetry::ReuseVirtual)
        ) && (self.application
            || self.fixed_display.is_some()
            || options.display != DisplayTarget::VirtualSecondary)
        {
            return Err(OpenError::Display("已取消过期的虚拟屏恢复请求。".into()));
        }
        let can_try_virtual = match retry {
            Some(action) => action.check_virtual(&options.display, self.fixed_display.is_some()),
            None => {
                policy.early_virtual
                    && self.fixed_display.is_none()
                    && options.display == DisplayTarget::Default
                    && self.displays.is_empty()
                    && resume::check_desktop(info.current_app, &info.state, options.app_id).is_ok()
            }
        };
        let layout = if !can_try_virtual || self.virtual_requested.load(Ordering::Acquire) {
            None
        } else if policy.quick_probe {
            match self.client.probe_display_layout(HANDOFF_PROBE_TIMEOUT) {
                Err(err @ HostError::Timeout(_)) => {
                    // Do not issue a default Resume against a host that
                    // disappeared between serverinfo and the display probe.
                    crate::recovery_log::record("inventory-timeout");
                    return Err(OpenError::ProbeTimeout(err.to_string(), probing.elapsed()));
                }
                result => result.ok(),
            }
        } else {
            self.client.observe_display_layout().ok()
        };
        let plan = if let Some(before) = layout
            && resume::may_create_virtual(&before)
            && !cancel.load(Ordering::Acquire)
            && !self.virtual_requested.swap(true, Ordering::AcqRel)
        {
            crate::recovery_log::record("temporary-display-request");
            status("正在启用临时虚拟屏幕…");
            options.display = DisplayTarget::VirtualSecondary;
            CapturePlan::Managed {
                before,
                automatic: true,
                restoring_single: false,
            }
        } else {
            CapturePlan::prepare(self, &mut options)?
        };
        if (retry == Some(StartRetry::ReuseVirtual) || policy.attach_only)
            && self.options.display == DisplayTarget::VirtualSecondary
            && !matches!(plan, CapturePlan::ExistingVirtual(_))
        {
            return Err(OpenError::Display(
                "未找到先前启用的虚拟屏，已停止重复创建。".into(),
            ));
        }
        if (retry == Some(StartRetry::VirtualActive) || self.restoring_single_virtual())
            && options.display == DisplayTarget::VirtualSecondary
            && self.options.display == DisplayTarget::VirtualSecondary
        {
            // A rejected layout or a previously verified single VDD doesn't need
            // another attempt to reorder outputs. Verify the actual stream below.
            crate::recovery_log::record("virtual-activate");
            options.display = DisplayTarget::VirtualActive;
        }
        if cancel.load(Ordering::Acquire) {
            return Err(OpenError::Retry("已取消".into()));
        }
        let launch = if info.current_app == Some(options.app_id)
            && !matches!(
                options.display,
                DisplayTarget::VirtualSecondary | DisplayTarget::VirtualActive
            )
            && (self.follow_remote
                || self.is_resuming()
                || matches!(
                    retry,
                    Some(StartRetry::ResumeAtHostMode | StartRetry::ContinueDefault)
                )) {
            if retry == Some(StartRetry::ResumeAtHostMode) {
                status("正在尝试保留主机原有分辨率和刷新率，恢复桌面…");
            }
            self.client
                .resume_following_display_mode(&options, self.dynamic_range)
        } else {
            self.client
                .start_with_dynamic_range(&info, &options, self.dynamic_range)
        }
        .map_err(|err| match err {
            HostError::DisplayDeferred { .. }
            | HostError::CaptureNotReady { .. }
            | HostError::VirtualTopology { .. }
            | HostError::NoActiveDisplay { .. }
            | HostError::Host { .. }
            | HostError::NoAppToResume => OpenError::Start(err),
            HostError::OtherAppRunning { .. } => OpenError::Display(err.to_string()),
            // Only a failed connection attempt definitely did not reach
            // Foundation. Launch and Resume are GETs with side effects.
            HostError::Network { ref source, .. } if source.is_connect() => {
                OpenError::Retry(err.to_string())
            }
            HostError::Timeout(_) | HostError::Network { .. } | HostError::Response(_) => {
                OpenError::UnconfirmedStart
            }
            _ => OpenError::Retry(err.to_string()),
        })?;
        if self.is_resuming() {
            crate::recovery_log::record("start-confirmed");
        }
        Ok((
            Config {
                host: self.address.clone(),
                app_version: info.app_version,
                gfe_version: (!info.gfe_version.is_empty()).then_some(info.gfe_version),
                rtsp_url: launch.rtsp_url,
                server_codec_modes: info.codec_modes,
                width: self.options.width,
                height: self.options.height,
                fps: self.options.fps,
                bitrate_kbps: self.bitrate_kbps,
                remote_input_key: launch.input_key,
                remote_input_iv: launch.input_iv,
                audio: true,
            },
            plan,
        ))
    }
}

impl Session {
    pub(super) fn open_stream(&self, retry: Option<StartRetry>) {
        let proxy = self.proxy.clone();
        let recovery = self.recovery.clone();
        let cancel = self.connect_cancel.clone();
        let generation = self.capture_generation;
        let policy = OpenPolicy {
            quick_probe: self.recovery.is_resuming() && self.retries.quick_probe(),
            attach_only: self.start_budget == StartBudget::AttachOnly,
            // Respect disabled automatic recovery. A user-selected virtual
            // screen still negotiates through CapturePlan::prepare.
            early_virtual: self.settings.auto_reconnect
                && self.settings.profile.display_id.is_empty()
                && self.rollback.is_none()
                && self.start_budget == StartBudget::Available,
        };
        let spawned = std::thread::Builder::new()
            .name("sunshine-open".into())
            .spawn(move || {
                run_serialized(
                    &recovery.gate,
                    &cancel,
                    || {
                        let (config, plan) = recovery.open(&cancel, retry, policy)?;
                        let sink = Arc::new(StreamSink::new(proxy.clone(), generation));
                        sink.awaiting_display
                            .store(plan.needs_verification(), Ordering::Release);
                        if cancel.load(Ordering::Acquire)
                            || proxy
                                .send_event(Event::OpeningStream(sink.clone()))
                                .is_err()
                        {
                            return Err(OpenError::Retry("已取消".into()));
                        }
                        let connection = Connection::start_with_options(
                            config,
                            sink.clone(),
                            recovery.stream_options,
                        )
                        .map_err(|e| OpenError::Retry(e.to_string()))?;
                        if plan.needs_verification() {
                            let verified = plan
                                .verify(&recovery.client, &cancel, &sink.terminated)
                                .map_err(|error| match error {
                                    OpenError::Display(reason)
                                        if recovery.is_resuming()
                                            && !matches!(plan, CapturePlan::Managed { .. }) =>
                                    {
                                        OpenError::Retry(reason)
                                    }
                                    other => other,
                                })?;
                            let _ = proxy.send_event(Event::VerifiedDisplay(generation, verified));
                            // Never decode an inter-frame delta against a discarded frame.
                            if let Ok(mut queue) = sink.buffer.lock() {
                                queue.await_keyframe = true;
                            }
                            sink.awaiting_display.store(false, Ordering::Release);
                            let _ = connection.request_keyframe();
                        }
                        Ok(connection)
                    },
                    |result| {
                        let _ = proxy.send_event(Event::Connected(generation, result));
                    },
                );
            });
        if let Err(err) = spawned {
            let _ = self.proxy.send_event(Event::Connected(
                generation,
                Err(OpenError::Retry(format!("无法启动串流连接线程。{err}"))),
            ));
        }
    }
}

/// A failed worker must signal the event loop. Hold the gate until any
/// cancelled native connection has been dropped or delivered to its owner.
fn run_serialized<T>(
    gate: &Mutex<()>,
    cancel: &AtomicBool,
    open: impl FnOnce() -> Result<T, OpenError>,
    finish: impl FnOnce(Result<T, OpenError>),
) {
    // Only mutual exclusion is stored in this lock. A previous unwind did
    // not leave any mutable application data behind.
    let _guard = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if cancel.load(Ordering::Acquire) {
        return;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(open))
        .unwrap_or_else(|_| Err(OpenError::Retry("串流连接线程异常中断。".into())));
    if !cancel.load(Ordering::Acquire) {
        finish(result);
    }
}

pub(super) enum StreamEvent {
    Setup(VideoConfig),
    Video,
    Status(Status),
    Cursor {
        visible: bool,
        shape: Option<CursorShape>,
    },
    AudioError(String),
    Rumble(Rumble),
    Clipboard(ClipboardPayload),
    ClipboardReference(ClipboardReference),
}

pub(super) struct StreamSink {
    pub(super) proxy: EventLoopProxy<Event>,
    pub(super) buffer: Mutex<VideoQueue>,
    pub(super) received_frames: AtomicU64,
    pub(super) dropped_frames: AtomicU64,
    pub(super) id: u64,
    pub(super) generation: u64,
    pub(super) terminated: AtomicBool,
    awaiting_display: AtomicBool,
}

impl StreamSink {
    pub(super) fn new(proxy: EventLoopProxy<Event>, generation: u64) -> Self {
        Self {
            proxy,
            buffer: Mutex::new(VideoQueue::default()),
            received_frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            id: NEXT_STREAM.fetch_add(1, Ordering::Relaxed),
            generation,
            terminated: AtomicBool::new(false),
            awaiting_display: AtomicBool::new(false),
        }
    }

    fn emit(&self, event: StreamEvent) -> bool {
        if self.awaiting_display.load(Ordering::Acquire)
            && !matches!(
                event,
                StreamEvent::Setup(_) | StreamEvent::Status(_) | StreamEvent::AudioError(_)
            )
        {
            return true;
        }
        self.proxy.send_event(Event::Native(self.id, event)).is_ok()
    }
}

impl Drop for StreamSink {
    fn drop(&mut self) {
        SOUND.stop(self.id);
    }
}

pub(super) struct CursorShape {
    pub(super) data: Vec<u8>,
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) hotspot_x: u16,
    pub(super) hotspot_y: u16,
}

#[derive(Default)]
pub(super) struct VideoQueue {
    pub(super) frames: VecDeque<EncodedFrame>,
    pub(super) await_keyframe: bool,
    pub(super) wake_pending: bool,
}

pub(super) struct EncodedFrame {
    pub(super) bytes: Vec<u8>,
    pub(super) reset: bool,
    pub(super) hdr_active: bool,
    pub(super) color_space: u8,
}

impl Sink for StreamSink {
    fn video_setup(&self, setup: VideoConfig) -> bool {
        self.emit(StreamEvent::Setup(setup))
    }

    fn video(&self, frame: Frame<'_>) -> bool {
        if self.awaiting_display.load(Ordering::Acquire) {
            return true;
        }
        self.received_frames.fetch_add(1, Ordering::Relaxed);
        let Ok(mut buffer) = self.buffer.lock() else {
            return false;
        };
        if buffer.frames.len() >= 8 {
            self.dropped_frames
                .fetch_add(buffer.frames.len() as u64, Ordering::Relaxed);
            buffer.frames.clear();
            buffer.await_keyframe = true;
        }
        if buffer.await_keyframe && !frame.keyframe {
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let reset = std::mem::take(&mut buffer.await_keyframe);
        buffer.frames.push_back(EncodedFrame {
            bytes: frame.data.to_vec(),
            reset,
            hdr_active: frame.hdr_active,
            color_space: frame.color_space,
        });
        if !buffer.wake_pending {
            buffer.wake_pending = true;
            if !self.emit(StreamEvent::Video) {
                return false;
            }
        }
        true
    }

    fn status(&self, status: Status) {
        if matches!(status, Status::Terminated(_)) {
            self.terminated.store(true, Ordering::Release);
        }
        self.emit(StreamEvent::Status(status));
    }

    fn cursor(&self, cursor: Cursor<'_>) {
        let mut shape = None;
        if cursor.has_shape
            && cursor.width > 0
            && cursor.height > 0
            && cursor.width <= 256
            && cursor.height <= 256
            && cursor.hotspot_x >= 0
            && cursor.hotspot_y >= 0
            && cursor.bgra.len() == usize::from(cursor.width) * usize::from(cursor.height) * 4
        {
            let mut rgba = cursor.bgra.to_vec();
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            shape = Some(CursorShape {
                data: rgba,
                width: cursor.width,
                height: cursor.height,
                hotspot_x: cursor.hotspot_x as u16,
                hotspot_y: cursor.hotspot_y as u16,
            });
        }
        self.emit(StreamEvent::Cursor {
            visible: cursor.visible,
            shape,
        });
    }

    fn audio_setup(&self, config: AudioConfig) -> bool {
        if let Err(err) = SOUND.setup(self.id, &config) {
            self.emit(StreamEvent::AudioError(err.to_string()));
        }
        true
    }

    fn audio(&self, packet: &[u8]) {
        if !self.awaiting_display.load(Ordering::Acquire) {
            SOUND.submit(self.id, packet);
        }
    }

    fn rumble(&self, event: Rumble) {
        self.emit(StreamEvent::Rumble(event));
    }

    fn clipboard(&self, item: Clipboard<'_>) {
        let result = match item.kind {
            ClipboardKind::Empty => return,
            ClipboardKind::Text => ClipboardPayload::from_text_bytes(item.data),
            ClipboardKind::Png => ClipboardPayload::from_png_bytes(item.data),
        };
        if let Ok(item) = result {
            self.emit(StreamEvent::Clipboard(item));
        }
    }

    fn clipboard_raw(&self, packet: &[u8]) {
        let Ok(item) = AgentClipboard::decode(packet) else {
            return;
        };
        let result = match item.kind {
            AgentClipboardKind::Text => ClipboardPayload::from_text_bytes(item.bytes),
            AgentClipboardKind::Png => ClipboardPayload::from_png_bytes(item.bytes),
            AgentClipboardKind::BlobReference => {
                if let Ok(reference) = ClipboardReference::from_wire(item.bytes) {
                    self.emit(StreamEvent::ClipboardReference(reference));
                }
                return;
            }
        };
        if let Ok(item) = result {
            self.emit(StreamEvent::Clipboard(item));
        }
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn unconfirmed_automatic_capture_allows_only_one_default_resume_of_the_same_desktop() {
        let retry = StartRetry::ContinueDefault;
        assert!(retry.allowed(Some(7), "SUNSHINE_SERVER_BUSY", 7));
        assert!(!retry.allowed(Some(8), "SUNSHINE_SERVER_BUSY", 7));
        assert!(!retry.allowed(None, "SUNSHINE_SERVER_FREE", 7));
        assert!(!retry.allowed(Some(7), "", 7));
        assert!(!retry.check_virtual(&DisplayTarget::Default, false));

        let mut budget = StartBudget::default();
        assert!(!budget.continue_default(&DisplayTarget::Default, false));
        assert!(budget.take(&DisplayTarget::Default));
        assert!(!budget.continue_default(&DisplayTarget::Default, true));
        assert!(!budget.continue_default(&DisplayTarget::Named("monitor-a".into()), false));
        assert!(!budget.continue_default(&DisplayTarget::VirtualSecondary, false));
        assert!(budget.continue_default(&DisplayTarget::Default, false));
        assert!(!budget.continue_default(&DisplayTarget::Default, false));
        assert!(!budget.take(&DisplayTarget::Default));
    }

    #[test]
    fn disconnect_then_display_rejection_has_one_independent_attempt() {
        let mut budget = StartBudget::default();
        assert!(budget.take(&DisplayTarget::Default));
        assert!(!budget.take(&DisplayTarget::Default));
        assert!(!budget.take(&DisplayTarget::VirtualSecondary));
    }

    #[test]
    fn virtual_repair_is_bounded_and_never_recreates_an_unconfirmed_output() {
        let mut budget = StartBudget::default();
        assert!(budget.take_virtual(StartRetry::VirtualActive));
        assert!(!budget.take_virtual(StartRetry::VirtualActive));
        assert!(budget.take_virtual(StartRetry::ReuseVirtual));
        assert!(!budget.take_virtual(StartRetry::ReuseVirtual));
        assert!(!budget.take_virtual(StartRetry::VirtualActive));
        let mut budget = StartBudget::default();
        assert!(budget.take_virtual(StartRetry::ReuseVirtual));
        assert!(!budget.take_virtual(StartRetry::VirtualActive));
    }

    #[test]
    fn explicit_or_unconfirmed_virtual_displays_are_never_recreated_on_rejection() {
        let mut budget = StartBudget::default();
        assert!(!budget.take(&DisplayTarget::VirtualSecondary));
        assert!(budget.take(&DisplayTarget::Named("unchanged".into())));
    }

    #[test]
    fn a_panicking_attempt_or_poisoned_gate_does_not_leak_the_worker_or_lose_the_reply() {
        let gate = Mutex::new(());
        let cancel = AtomicBool::new(false);
        let _ = std::panic::catch_unwind(|| {
            let _guard = gate.lock().unwrap();
            panic!("simulated worker failure")
        });
        let mut reported = false;
        run_serialized::<()>(
            &gate,
            &cancel,
            || panic!("simulated open failure"),
            |result| {
                reported = matches!(result, Err(OpenError::Retry(_)));
            },
        );
        assert!(reported);
        let mut done = false;
        run_serialized(
            &gate,
            &cancel,
            || Ok(42),
            |result| done = matches!(result, Ok(42)),
        );
        assert!(done);
    }

    #[test]
    fn a_cancelled_generation_does_not_deliver_a_late_open_or_start_a_queued_attempt() {
        let gate = Mutex::new(());
        let cancel = AtomicBool::new(false);
        run_serialized(
            &gate,
            &cancel,
            || {
                assert!(gate.try_lock().is_err());
                cancel.store(true, Ordering::Release);
                Ok(())
            },
            |_| panic!("late reply"),
        );
        run_serialized::<()>(
            &gate,
            &cancel,
            || panic!("cancelled attempt"),
            |_| panic!("late reply"),
        );
    }

    #[test]
    fn encoder_and_topology_recovery_need_a_previously_working_stream() {
        for error in [
            HostError::CaptureNotReady { stage: "resume" },
            HostError::VirtualTopology { stage: "launch" },
        ] {
            assert!(!StartRetry::can_wait_for_capture(&error, false));
            assert!(StartRetry::can_wait_for_capture(&error, true));
        }
        for error in [
            HostError::Host { stage: "resume", status: 503, message: "other".into() },
            HostError::DisplayDeferred { stage: "resume", recoverable: false },
            HostError::Timeout("resume"),
        ] {
            assert!(!StartRetry::can_wait_for_capture(&error, true));
        }
    }

    #[test]
    fn display_recovery_never_replaces_a_pinned_target_or_another_application() {
        let deferred = |stage| HostError::DisplayDeferred {
            stage,
            recoverable: true,
        };
        let resume = StartRetry::for_error(&deferred("resume")).unwrap();
        assert_eq!(resume, StartRetry::ResumeAtHostMode);
        assert!(resume.allowed(Some(7), "SUNSHINE_SERVER_BUSY", 7));
        assert!(!resume.allowed(None, "SUNSHINE_SERVER_FREE", 7));
        let launch = StartRetry::for_error(&deferred("launch")).unwrap();
        assert_eq!(launch, StartRetry::Launch);
        assert!(launch.allowed(None, "SUNSHINE_SERVER_FREE", 7));
        assert!(!launch.allowed(Some(7), "SUNSHINE_SERVER_BUSY", 7));
        for retry in [resume, launch, StartRetry::NoFrame] {
            assert!(!retry.allowed(Some(8), "SUNSHINE_SERVER_BUSY", 7));
            assert!(retry.check_virtual(&DisplayTarget::Default, false));
            assert!(!retry.check_virtual(&DisplayTarget::Default, true));
            assert!(!retry.check_virtual(&DisplayTarget::Named("QSN-CBB".into()), false));
            assert!(!retry.check_virtual(&DisplayTarget::VirtualSecondary, false));
        }
        assert!(
            StartRetry::for_error(&HostError::DisplayDeferred {
                stage: "resume",
                recoverable: false
            })
            .is_none()
        );
        assert!(
            StartRetry::for_error(&HostError::Host {
                stage: "resume",
                status: 503,
                message: "encoder failed".into()
            })
            .is_none()
        );
    }

    #[test]
    fn expired_desktop_requires_confirmed_free_host_and_never_requests_a_virtual_display() {
        let relaunch = StartRetry::for_error(&HostError::NoAppToResume).unwrap();
        assert_eq!(relaunch, StartRetry::Relaunch);
        assert!(!relaunch.check_virtual(&DisplayTarget::Default, false));
        assert!(relaunch.allowed(None, "SUNSHINE_SERVER_FREE", 7));
        assert!(!relaunch.allowed(None, "SUNSHINE_SERVER_BUSY", 7));
        assert!(!relaunch.allowed(None, "", 7));
        assert!(!relaunch.allowed(Some(7), "SUNSHINE_SERVER_BUSY", 7));
    }
}
