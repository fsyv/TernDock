use super::*;

// Give a restarting Sunshine service time to bind its ports. The delays
// are independent of a single targeted display repair for each live stream.
// The service and user desktop can come back separately after Windows sign-in.
// Reserve a longer window only if this player already delivered a desktop.
const RETRY_DELAYS: [u64; 12] = [1, 2, 4, 6, 8, 9, 10, 10, 10, 10, 10, 10];
const RECOVERY_WINDOW: Duration = Duration::from_secs(90);
const STABLE_PLAYBACK: Duration = Duration::from_secs(10);
const OPEN_TIMEOUT: Duration = Duration::from_secs(35);
const OPEN_NOTICE: Duration = Duration::from_secs(8);

fn explain_failure(error: String) -> String {
    if error.contains("could not find a working display capture path and video encoder") {
        "主机无法采集或编码桌面。请检查远端显示器和视频编码器。远端处于 RDP 会话时，可在基地版 Sunshine 中尝试 WGC 采集和软件编码。".into()
    } else {
        error
    }
}

fn retry_same_output(resuming: bool, fixed: bool, selected: &str, target: &DisplayTarget) -> bool {
    !fixed
        && match target {
            DisplayTarget::Default => resuming && selected.is_empty(),
            // A first launch may have created the VDD before returning a
            // recoverable 503. Never fall back to a different display.
            DisplayTarget::VirtualSecondary => selected == deskferry_sunshine::VIRTUAL_SECONDARY_ID,
            _ => false,
        }
}

#[derive(Default)]
pub(super) struct Retries {
    attempted: usize,
    had_frame: bool,
    recovery_started: Option<Instant>,
    stable_since: Option<Instant>,
    final_resume_pending: bool,
}

impl Retries {
    pub(super) fn quick_probe(&self) -> bool {
        // Windows may retire multiple sockets before the replacement desktop
        // is ready. Fall back to the normal timeout for slow connections.
        self.had_frame && (1..=2).contains(&self.attempted)
    }

    fn limit(&self) -> usize {
        if self.had_frame {
            RETRY_DELAYS.len()
        } else {
            3
        }
    }

    fn schedule(&mut self, probe_elapsed: Duration) -> Option<Duration> {
        self.schedule_at(Instant::now(), probe_elapsed)
    }

    fn schedule_at(&mut self, now: Instant, probe_elapsed: Duration) -> Option<Duration> {
        if self.final_resume_pending || self.attempted >= self.limit() {
            return None;
        }
        let start = *self.recovery_started.get_or_insert(now);
        let remaining = RECOVERY_WINDOW.checked_sub(now.saturating_duration_since(start))?;
        if remaining.is_zero() {
            return None;
        }
        // Space read-only probes from their start, instead of adding a full
        // backoff to an already timed-out request. Keep a small cooldown.
        let delay = Duration::from_secs(RETRY_DELAYS[self.attempted])
            .saturating_sub(probe_elapsed)
            .max(Duration::from_millis(250))
            .min(remaining);
        self.attempted += 1;
        Some(delay)
    }

    fn ready(&mut self, now: Instant) {
        // The last default-only fallback may not be retried until it has
        // actually produced a frame. A later disconnect is a new interruption.
        self.final_resume_pending = false;
        self.had_frame = true;
        self.stable_since = Some(now);
    }

    fn decoded(&mut self, now: Instant) {
        if self
            .stable_since
            .is_some_and(|start| now.duration_since(start) >= STABLE_PLAYBACK)
        {
            self.attempted = 0;
            self.recovery_started = None;
            self.stable_since = None;
        }
    }

    // Only an explicit refusal proves the previous Resume didn't start.
    // Never clear this guard on a timeout or a dropped reply.
    fn rejected_resume(&mut self) -> bool {
        std::mem::take(&mut self.final_resume_pending)
    }
}

pub(super) use deskferry_stream::BlackWatch;

pub(super) struct Opening {
    started: Instant,
    notified: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum OpenState {
    Waiting,
    Notify,
    Expired,
}

impl Opening {
    fn new(started: Instant) -> Self {
        Self {
            started,
            notified: false,
        }
    }

    fn check(&mut self, now: Instant) -> OpenState {
        let elapsed = now.duration_since(self.started);
        if elapsed >= OPEN_TIMEOUT {
            OpenState::Expired
        } else if !self.notified && elapsed >= OPEN_NOTICE {
            self.notified = true;
            OpenState::Notify
        } else {
            OpenState::Waiting
        }
    }
}

impl Session {
    /// Check before a desktop command too, since it can arrive between two
    /// frame-loop polls. Release automated keys before forwarding the pad.
    pub(super) fn poll_gamepads(&mut self) -> bool {
        if !self.settings.gamepad || !self.accepts_session_input() || !self.input_target_ready() {
            return false;
        }
        let changes = self.gamepads.poll();
        let manual = self.gamepads.has_manual_input();
        if manual {
            self.preempt_desktop();
        }
        if let Some(connection) = &mut self.connection {
            let _ = self.gamepads.forward(connection, changes);
        }
        manual
    }

    pub(super) fn disconnect(&mut self) {
        let _ = self.release_desktop();
        if self.ready {
            // Revoke session-owned device access before waiting for shutdown.
            // Status messages also cover harmless notices, e.g. screenshots.
            emit(json!({"type":"reconnecting"}));
        }
        self.connect_cancel.store(true, Ordering::Release);
        self.release_session_input();
        self.gamepads.reset();
        SOUND.stop(self.sink.id);
        if let Some(mut connection) = self.connection.take() {
            connection.shutdown();
        }
        self.abr = AdaptiveBitrate::new();
        self.video.take();
        self.video_size = None;
        self.first_frame = false;
        self.ready = false;
        self.opening = None;
        self.retries.stable_since = None;
        self.keyframe_requested = false;
        self.resize_deadline = None;
        self.metrics = Metrics::default();
        self.retry_at = None;
        self.start_retry = None;
        self.switch_at = None;
    }

    pub(super) fn restart(&mut self) {
        self.restart_stream(None);
    }

    pub(super) fn restart_stream(&mut self, retry: Option<stream::StartRetry>) {
        self.disconnect();
        self.capture_generation = self.capture_generation.wrapping_add(1);
        self.connect_cancel = Arc::new(AtomicBool::new(false));
        let Some(window) = &self.window else { return };
        let monitor = Monitor::read(window, self.settings.profile.follow_refresh);
        self.monitor_watch = MonitorWatch::new(monitor);
        if let Err(reason) = self
            .recovery
            .configure(window, &self.settings.profile, monitor)
        {
            let _ = self.proxy.send_event(Event::Connected(
                self.capture_generation,
                Err(stream::OpenError::Display(reason)),
            ));
            return;
        }
        self.last_frame = Instant::now();
        self.opening = Some(Opening::new(self.last_frame));
        if retry == Some(stream::StartRetry::RebuildDesktop) {
            status("正在重新建立桌面串流…");
        } else if self.retries.attempted > 0 {
            status(&format!(
                "正在连接主机（第 {} / {} 次）…",
                self.retries.attempted,
                self.retries.limit()
            ));
        } else {
            status("正在连接远程桌面…");
        }
        self.open_stream(retry);
    }

    fn check_monitor(&mut self, now: Instant) {
        if !self.ready || !self.active || self.switch_at.is_some() || self.resize_deadline.is_some()
        {
            return;
        }
        let Some(window) = &self.window else { return };
        let profile = &self.settings.profile;
        let Some(monitor) = self.monitor_watch.poll(now, window, profile.follow_refresh) else {
            return;
        };
        let mut next = self.recovery.clone();
        if next.configure(window, profile, Some(monitor)).is_ok()
            && self.recovery.monitor_changes_mode(&next)
        {
            // No persistence or rollback for a monitor move. Re-read after
            // shutdown in case the parent has already moved again.
            self.restart();
        }
    }

    fn reconfigure(&mut self) {
        self.switch_at = None;
        if self.input_target_ready()
            && let Some(previous) = &self.rollback
        {
            let next = &self.settings.profile;
            let mut changed = previous.clone();
            changed.width = next.width;
            changed.height = next.height;
            changed.quality = next.quality;
            changed.bitrate = next.bitrate;
            changed.auto_bitrate = next.auto_bitrate;
            // The Foundation control channel supports in-place resolution and
            // bitrate requests. Confirm a mode change against a decoded frame.
            if changed == *next
                && next.resolution == Resolution::Fixed
                && !next.chroma_444
                && !next.hdr10
                && let Some(link) = &self.connection
            {
                let size = (next.width, next.height);
                let resize = self.video_size != Some(size);
                let rate = next.bitrate_kbps(self.recovery.options.fps);
                // Selecting the same number manually must still restore it if
                // adaptive bitrate has backed off below the requested ceiling.
                let rate_changed = rate != self.recovery.bitrate_kbps
                    || (previous.auto_bitrate && !next.auto_bitrate);
                if (!resize || link.set_resolution(size.0, size.1).is_ok())
                    && (!rate_changed || link.set_bitrate(rate).is_ok())
                {
                    self.recovery.bitrate_kbps = rate;
                    self.recovery.options.width = size.0;
                    self.recovery.options.height = size.1;
                    if previous.auto_bitrate != next.auto_bitrate
                        || (next.auto_bitrate && rate_changed)
                    {
                        self.configure_abr();
                    }
                    if resize {
                        self.resize_deadline = Some(Instant::now() + Duration::from_secs(4));
                    } else {
                        self.rollback = None;
                    }
                    return;
                }
            }
        }
        // Frame rate, codec, microphone and display changes require renegotiation.
        self.restart();
    }

    fn restore_profile(&mut self) -> bool {
        let Some(old) = self.rollback.take() else {
            return false;
        };
        let mut patch = json!(old);
        if old.auto_bitrate {
            patch["bitrate"] = json!(0);
        }
        emit(json!({"type":"patch","patch":patch}));
        self.settings.profile = old;
        true
    }

    fn connection_failed(&mut self, events: &ActiveEventLoop, error: String) {
        crate::recovery_log::failure(&error);
        self.connection_failed_after_probe(events, error, Duration::ZERO);
    }

    fn connection_failed_after_probe(
        &mut self,
        events: &ActiveEventLoop,
        error: String,
        probe_elapsed: Duration,
    ) {
        let interrupted = self.ready;
        self.disconnect();
        let error = explain_failure(error);
        if self.restore_profile() {
            status(&format!("无法应用新的串流参数，正在恢复上次设置。{error}"));
            self.retry_at = Some(Instant::now() + Duration::from_millis(350));
        } else if self.settings.auto_reconnect
            && let Some(delay) = self.retries.schedule(probe_elapsed)
        {
            if interrupted
                || (self.recovery.options.display == DisplayTarget::VirtualSecondary
                    && self.settings.profile.display_id == deskferry_sunshine::VIRTUAL_SECONDARY_ID)
            {
                // Probe again even when the prior attempt had no first frame.
                // A new VDD may now exist and can be resumed by stable ID.
                self.recovery
                    .resume_after_interruption(&self.settings.profile);
            }
            let progress = if self.recovery.is_resuming() {
                if self.settings.profile.display_id == deskferry_sunshine::VIRTUAL_SECONDARY_ID {
                    "正在等待 Sunshine 和所选虚拟副屏恢复"
                } else {
                    "正在等待主机恢复桌面"
                }
            } else {
                "正在等待 Sunshine 恢复"
            };
            status(&format!(
                "{progress}，{} 秒后第 {} / {} 次重连。",
                delay.as_millis().div_ceil(1000),
                self.retries.attempted,
                self.retries.limit()
            ));
            self.retry_at = Some(Instant::now() + delay);
        } else {
            let message = if self.settings.auto_reconnect && self.retries.attempted > 0 {
                format!(
                    "已尝试重连 {} 次。请确认主机上的 Sunshine 已启动后重新连接。{error}",
                    self.retries.attempted
                )
            } else {
                error
            };
            emit(json!({"type":"error","message":message}));
            self.close(events);
        }
    }

    fn start_failed(
        &mut self,
        events: &ActiveEventLoop,
        message: String,
        code: &str,
        retry: Option<stream::StartRetry>,
    ) {
        if self.rollback.is_some() {
            self.connection_failed(events, message);
            return;
        }
        // Use the event loop's timer so closing the tab or changing settings
        // cancels recovery. A normal reconnect may already have consumed a
        // network retry before the first display rejection arrives.
        if self.settings.auto_reconnect
            && let Some(action) = retry
            && self.start_budget.take(&self.recovery.options.display)
        {
            crate::recovery_log::failure(&message);
            self.disconnect();
            self.start_retry = Some(action);
            let delay = if action == stream::StartRetry::Relaunch {
                status("上次的桌面会话已结束，正在检查能否重新启动桌面…");
                Duration::ZERO
            } else {
                status("正在等待主机更新显示器…");
                deskferry_sunshine::DISPLAY_INVENTORY_CACHE + Duration::from_millis(100)
            };
            self.retry_at = Some(Instant::now() + delay);
            return;
        }
        // A newly restarted service can answer HTTP before its desktop is
        // usable. Maintain the user's selection within the remaining budget.
        // Only an explicitly selected virtual screen can request the VDD again.
        if self.settings.auto_reconnect
            && retry.is_some()
            && retry_same_output(
                self.recovery.is_resuming(),
                self.recovery.fixed_display.is_some(),
                &self.settings.profile.display_id,
                &self.recovery.options.display,
            )
        {
            self.connection_failed(events, message);
            return;
        }
        crate::recovery_log::failure(&message);
        emit(json!({"type":"error","message":explain_failure(message),"startCode":code}));
        self.close(events);
    }

    // A positive rejection can use a gentler VDD activation. An unconfirmed
    // capture may only attach to an already active screen, never create again.
    fn recover_virtual(&mut self, retry: stream::StartRetry) -> bool {
        if !self.settings.auto_reconnect
            || self.settings.profile.display_id != deskferry_sunshine::VIRTUAL_SECONDARY_ID
            || !self
                .recovery
                .matches_desktop(&self.settings.profile.display_id)
            || self.switch_at.is_some()
            || (retry == stream::StartRetry::ReuseVirtual && self.rollback.is_some())
            || (retry == stream::StartRetry::VirtualActive
                && self.recovery.restoring_single_virtual())
            || !self.start_budget.take_virtual(retry)
        {
            return false;
        }
        self.disconnect();
        self.recovery
            .resume_after_interruption(&self.settings.profile);
        self.start_retry = Some(retry);
        // Capture verification already waited a full inventory cache cycle.
        // Give Sunshine time to release the old stream before reading live paths.
        let delay = if retry == stream::StartRetry::ReuseVirtual {
            Duration::from_millis(1100)
        } else {
            deskferry_sunshine::DISPLAY_INVENTORY_CACHE + Duration::from_millis(100)
        };
        self.retry_at = Some(Instant::now() + delay);
        status("正在重新确认虚拟屏状态…");
        true
    }

    fn connected(
        &mut self,
        events: &ActiveEventLoop,
        result: Result<Connection, stream::OpenError>,
    ) {
        match result {
            Err(stream::OpenError::ProbeTimeout(error, elapsed)) => {
                self.connection_failed_after_probe(events, error, elapsed);
            }
            Err(stream::OpenError::UnconfirmedStart) => {
                // A rollback is local only. A second launch could duplicate a
                // display or interrupt the session already started by the host.
                self.restore_profile();
                crate::recovery_log::record("start-unconfirmed");
                emit(json!({
                    "type": "error",
                    "startCode": "START_UNCONFIRMED",
                    "message": "无法确认串流是否已启动。已停止自动重试，请检查主机上的 Sunshine 会话后重新连接。"
                }));
                self.close(events);
            }
            Err(stream::OpenError::Start(error)) => {
                if matches!(error, deskferry_sunshine::Error::VirtualTopology { .. })
                    && self.recover_virtual(stream::StartRetry::VirtualActive)
                {
                    crate::recovery_log::record("virtual-topology-rejected");
                    return;
                }
                let retry = stream::StartRetry::for_error(&error);
                // Once the targeted display adjustment has been attempted,
                // let Windows finish switching desktops. Subsequent attempts
                // recheck the identity, running app and current display; they
                // cannot create another automatic VDD or cancel a session.
                if self.settings.auto_reconnect
                    && self.rollback.is_none()
                    && self.switch_at.is_none()
                    && self.settings.profile.display_id.is_empty()
                    && self.recovery.matches_desktop("")
                    && self.recovery.options.display == DisplayTarget::Default
                    && (retry.is_none() || self.start_budget != stream::StartBudget::Available)
                    && stream::StartRetry::can_wait_for_capture(&error, self.retries.had_frame)
                {
                    crate::recovery_log::record("waiting-for-capture");
                    self.recovery.resume_after_interruption(&self.settings.profile);
                    let sole_virtual = self.retries.rejected_resume();
                    self.connection_failed(events, error.to_string());
                    if sole_virtual && self.retry_at.is_some() {
                        self.start_retry = Some(stream::StartRetry::ContinueDefault);
                        self.retries.final_resume_pending = true;
                    }
                    return;
                }
                let code = match &error {
                    deskferry_sunshine::Error::DisplayDeferred { .. } => "DISPLAY_CONFIG_DEFERRED",
                    deskferry_sunshine::Error::NoActiveDisplay { .. } => "NO_ACTIVE_DISPLAY",
                    deskferry_sunshine::Error::NoAppToResume => "NO_APP_TO_RESUME",
                    _ => "START_FAILED",
                };
                self.start_failed(events, error.to_string(), code, retry);
            }
            Err(stream::OpenError::Unavailable(error)) => {
                self.start_failed(events, error, "DISPLAY_UNAVAILABLE", None);
            }
            Err(stream::OpenError::UnconfirmedVirtualCapture(error)) => {
                if self.recover_virtual(stream::StartRetry::ReuseVirtual) {
                    crate::recovery_log::record("virtual-awaiting-readback");
                } else {
                    self.start_failed(events, error, "DISPLAY_UNAVAILABLE", None);
                }
            }
            Err(stream::OpenError::UnconfirmedAutomaticCapture(error)) => {
                // Headless recovery may have skipped the initial 503. It has
                // already spent the one automatic display negotiation.
                self.start_budget.take(&self.recovery.options.display);
                // Never reuse frames from the unverified connection. A fresh
                // default Resume must pass the live layout and desktop checks.
                if self.settings.auto_reconnect
                    && self.settings.profile.display_id.is_empty()
                    && self.rollback.is_none()
                    && self.switch_at.is_none()
                    && self.start_budget.continue_default(
                        &self.recovery.options.display,
                        self.recovery.fixed_display.is_some(),
                    )
                {
                    self.disconnect();
                    self.retries.final_resume_pending = true;
                    self.start_retry = Some(stream::StartRetry::ContinueDefault);
                    status("正在等待主机确认桌面画面…");
                    // CapturePlan::verify has already waited out the full
                    // inventory cache. Only allow the previous RTSP session
                    // to drain before checking the sole active output again.
                    self.retry_at = Some(Instant::now() + Duration::from_millis(1100));
                } else {
                    self.start_failed(events, error, "DISPLAY_UNAVAILABLE", None);
                }
            }
            Err(stream::OpenError::Display(error)) => {
                // Retrying a rejected topology change can repeatedly re-create
                // the VDD. A failed in-session change may still roll back once.
                if self.rollback.is_some() {
                    self.connection_failed(events, error);
                } else {
                    emit(json!({"type":"error","message":error}));
                    self.close(events);
                }
            }
            Err(stream::OpenError::Retry(error)) => {
                // A termination callback queues its own event with the exact
                // host code. Let that event handle a simultaneous open failure.
                if self.sink.generation != self.capture_generation
                    || !self.sink.terminated.load(Ordering::Acquire)
                {
                    self.connection_failed(events, error);
                }
            }
            Ok(connection) => {
                self.opening = None;
                self.connection = Some(connection);
                if self.sink.terminated.load(Ordering::Acquire) {
                    return;
                }
                self.last_frame = Instant::now();
                self.apply_controls();
                self.report_ready();
            }
        }
    }

    fn report_ready(&mut self) {
        if self.ready || !self.input_target_ready() {
            return;
        }
        self.ready = true;
        self.retries.ready(Instant::now());
        self.recovery.confirm_recovery();
        self.start_budget = stream::StartBudget::default();
        if self.switch_at.is_none() {
            self.rollback = None;
        }
        self.metrics = Metrics {
            active: true,
            received_at_sample_start: self.sink.received_frames.load(Ordering::Relaxed),
            dropped_at_sample_start: self.sink.dropped_frames.load(Ordering::Relaxed),
            previous_bytes: self
                .connection
                .as_ref()
                .and_then(|c| c.network_stats().ok())
                .map(|n| n.video_bytes),
            ..Metrics::default()
        };
        self.resume_session_input();
        emit(json!({"type":"ready", "desktopGeneration":self.capture_generation}));
    }

    fn stream_event(&mut self, event_loop: &ActiveEventLoop, event: StreamEvent) {
        match event {
            StreamEvent::Setup(settings) => {
                if let Err(err) = self.open_video(settings) {
                    self.connection_failed(event_loop, err);
                }
            }
            StreamEvent::Video => {
                if let Err(err) = self.present() {
                    self.connection_failed(event_loop, err);
                }
            }
            StreamEvent::Status(Status::Terminated(-1)) if !self.first_frame => {
                self.start_failed(
                    event_loop,
                    "主机在首帧前中断了串流（-1）。请检查主机的活动显示器、采集方式和编码器。"
                        .into(),
                    "NO_FIRST_FRAME",
                    Some(stream::StartRetry::NoFrame),
                );
            }
            StreamEvent::Status(Status::Terminated(code)) => {
                self.connection_failed(event_loop, format!("主机已中断串流 ({code})"));
            }
            StreamEvent::Status(_) => {}
            StreamEvent::Cursor { visible, shape } => {
                self.host_cursor_visible = visible;
                if let (Some(window), Some(shape)) = (&self.window, shape)
                    && let Ok(cursor) = CustomCursor::from_rgba(
                        shape.data,
                        shape.width,
                        shape.height,
                        shape.hotspot_x,
                        shape.hotspot_y,
                    )
                {
                    window.set_cursor(event_loop.create_custom_cursor(cursor));
                }
                self.update_cursor();
            }
            StreamEvent::AudioError(err) => status(&err),
            StreamEvent::Rumble(rumble)
                if self.settings.gamepad
                    && self.settings.rumble
                    && self.accepts_session_input()
                    && self.input_target_ready() =>
            {
                let _ = self.gamepads.rumble(rumble);
            }
            StreamEvent::Rumble(_) => {}
            StreamEvent::Clipboard(payload) => {
                self.discard_incoming_clipboard();
                self.receive_clipboard(payload, None);
            }
            StreamEvent::ClipboardReference(reference) => self.fetch_clipboard(reference),
        }
    }

    fn open_video(&mut self, setup: VideoConfig) -> Result<(), String> {
        let Some(window) = self.window.as_ref() else {
            return Ok(());
        };
        let raw = window.window_handle().map_err(|e| e.to_string())?;
        let RawWindowHandle::Win32(handle) = raw.as_raw() else {
            return Err("远程窗口缺少 Win32 HWND".into());
        };

        self.video.take();
        // The video device is dropped before its window in Session::close.
        self.video = Some(
            unsafe {
                Video::open(
                    handle.hwnd.get() as *mut _,
                    setup.width,
                    setup.height,
                    setup.format as u32,
                    self.settings.profile.hardware,
                )
            }
            .map_err(|e| e.to_string())?,
        );
        self.video_size = Some((setup.width, setup.height));
        self.codec = if setup.format & 0xf000 != 0 {
            "AV1"
        } else if setup.format & 0x0f00 != 0 {
            "HEVC"
        } else {
            "H.264"
        };
        if let Some(video) = &mut self.video {
            video.configure(self.settings.scaling, self.settings.game_mode);
        }
        self.resize();
        Ok(())
    }

    fn present(&mut self) -> Result<(), String> {
        let Some(window) = &self.window else {
            return Ok(());
        };
        let visible = self.metrics.active
            && self.visible
            && self.clipboard_hwnd().is_some_and(embedded_input::visible);
        let Some(video) = &mut self.video else {
            return Ok(());
        };
        let area = window.inner_size();
        let batch = {
            let mut buffer = self.sink.buffer.lock().map_err(|err| err.to_string())?;
            buffer.wake_pending = false;
            std::mem::take(&mut buffer.frames)
        };
        let mut before = visible.then(|| video.presentation_counts());
        if !visible {
            self.metrics.cadence.interrupt();
        }
        let mut batch = batch.into_iter();
        while let Some(frame) = batch.next() {
            if frame.reset {
                video.reset();
            }
            let render_started = Instant::now();
            match video.submit_with_color(
                &frame.bytes,
                area.width,
                area.height,
                0,
                FrameColor {
                    hdr_active: frame.hdr_active,
                    color_space: frame.color_space,
                },
            ) {
                Ok(count) => {
                    // In both player modes measure completed submissions, even
                    // if one UI wake-up drains multiple queued pictures. Keep
                    // the normal path at one pair of counter reads per batch.
                    if self.benchmark.is_some()
                        && let Some(prev) = &mut before
                    {
                        let after = video.presentation_counts();
                        self.metrics.record_present(*prev, after, true);
                        *prev = after;
                    }
                    if count > 0 {
                        self.consecutive_errors = 0;
                        self.last_frame = render_started;
                        self.retries.decoded(render_started);
                        self.keyframe_requested = false;
                    }
                    if self.abr.enabled {
                        self.abr.frames = self.abr.frames.saturating_add(count);
                    }
                    if self.metrics.active && count > 0 {
                        self.metrics.record_decode(
                            count,
                            render_started.elapsed(),
                            self.benchmark.is_some(),
                        );
                    }
                    if count > 0 && !self.first_frame {
                        self.first_frame = true;
                    }
                }
                Err(err) => {
                    if self.abr.enabled {
                        self.abr.discarded = self.abr.discarded.saturating_add(1);
                    }
                    self.consecutive_errors += 1;
                    if self.consecutive_errors >= 16 {
                        return Err(err.to_string());
                    }
                    let mut buffer = self.sink.buffer.lock().map_err(|err| err.to_string())?;
                    buffer.await_keyframe = true;
                    self.sink.dropped_frames.fetch_add(
                        (1 + batch.len() + buffer.frames.len()) as u64,
                        Ordering::Relaxed,
                    );
                    buffer.frames.clear();
                    if let Some(connection) = &self.connection {
                        let _ = connection.request_keyframe();
                    }
                    break;
                }
            }
        }
        if self.benchmark.is_none()
            && let Some(before) = before
        {
            self.metrics
                .record_present(before, video.presentation_counts(), false);
        }
        if let Some(size) = video.presented_size() {
            if self.video_size != Some(size) {
                self.video_size = Some(size);
                self.resize();
            }
            if self.resize_deadline.is_some()
                && size == (self.recovery.options.width, self.recovery.options.height)
            {
                self.resize_deadline = None;
                if self.switch_at.is_none() {
                    self.rollback = None;
                }
            }
        }
        self.report_ready();
        Ok(())
    }

    fn tick_metrics(&mut self) -> Option<Instant> {
        if !self.metrics.active || !self.first_frame {
            return None;
        }
        let connection = self.connection.as_ref()?;
        let next = self.metrics.period_start + Duration::from_secs(1);
        let now = Instant::now();
        if now < next {
            return Some(next);
        }
        let elapsed = now - self.metrics.period_start;
        let frames = self.metrics.frames;
        let received = self.sink.received_frames.load(Ordering::Relaxed);
        let received_per_second = received.saturating_sub(self.metrics.received_at_sample_start)
            as f64
            / elapsed.as_secs_f64();
        let frames_per_second = self.metrics.displayed as f64 / elapsed.as_secs_f64();
        let render_ms = self.metrics.render_time.as_secs_f64() * 1000.0 / f64::from(frames.max(1));
        let network = connection.network_stats().ok();
        let previous_bytes = self.metrics.previous_bytes;
        let bitrate = network
            .as_ref()
            .and_then(|n| n.video_mbps(previous_bytes, elapsed));
        let watch_desktop = self
            .recovery
            .matches_desktop(&self.settings.profile.display_id)
            && !self.settings.view_only;
        if watch_desktop && frames > 0 {
            let watch = &mut self.metrics.black;
            let prompted = watch.confirmed();
            if watch.sample(bitrate.is_some_and(|rate| rate > 3.0), || {
                self.video.as_mut().is_some_and(Video::is_black)
            }) {
                crate::recovery_log::record(if prompted { "wake-keyframe" } else { "black-keyframe" });
                let _ = connection.request_keyframe();
            }
            if prompted != watch.confirmed() {
                crate::recovery_log::record(if prompted {
                    "picture-restored"
                } else {
                    "black-confirmed"
                });
            }
        } else if !watch_desktop {
            self.metrics.black = BlackWatch::default();
        }
        let target =
            if self.settings.profile.auto_bitrate && self.abr.enabled && self.abr.current > 0 {
                self.abr.current
            } else {
                self.recovery.bitrate_kbps
            };
        let latency = network
            .as_ref()
            .and_then(|n| n.control_rtt_ms)
            .unwrap_or_default();
        let loss = network
            .map(|n| {
                n.fec_packet_sample
                    .map(|p| p.percent())
                    .unwrap_or(n.video_frame_loss_percent)
            })
            .unwrap_or_default();
        let (width, height) = self.video_size.unwrap_or_default();
        let hardware = self.video.as_ref().is_some_and(Video::hardware);
        let dropped = self.sink.dropped_frames.load(Ordering::Relaxed);
        if let Some(collector) = &mut self.benchmark {
            let sample = self.metrics.sample(
                elapsed,
                received,
                dropped,
                network,
                (width, height),
                hardware,
            );
            if !collector.append(sample) {
                self.benchmark = None;
            }
        }
        emit(
            json!({"type":"stats","fps":frames_per_second,"receivedFps":received_per_second,
            "latency":latency,"bitrate":bitrate,"decodeMs":render_ms,
            "blackDesktop":self.metrics.black.confirmed(),
            "targetBitrate":f64::from(target) / 1000.0,
            "requestedBitrate":f64::from(self.recovery.bitrate_kbps) / 1000.0,
            "hostMaxBitrate":self.abr.host_max_kbps.map(|v| f64::from(v) / 1000.0),
            "loss":loss,"codec":self.codec,"width":width,"height":height,
            "hardware":hardware,
            "audioOutput": SOUND.status(self.sink.id)}),
        );
        if !self.abr.attempted
            && self.settings.profile.auto_bitrate
            && connection
                .network_stats()
                .is_ok_and(|n| n.fec_packet_sample.is_some())
        {
            self.configure_abr();
        }
        self.metrics.period_start = now;
        self.metrics.frames = 0;
        self.metrics.displayed = 0;
        self.metrics.submit_times.clear();
        self.metrics.previous_bytes = network.as_ref().map(|stats| stats.video_bytes);
        self.metrics.received_at_sample_start = received;
        self.metrics.dropped_at_sample_start = dropped;
        self.metrics.render_time = Duration::ZERO;
        Some(now + Duration::from_secs(1))
    }

    fn configure_abr(&mut self) {
        self.abr.attempted = true;
        // The host applies feedback and configuration to the same encoder.
        // Serialize them so late automatic updates cannot undo a manual choice.
        self.abr.pending_configuration = self.abr.changing || self.abr.sending_feedback;
        if self.abr.pending_configuration {
            return;
        }
        let settings = self.settings.profile.auto_bitrate.then_some(AbrSettings {
            max_bitrate_kbps: self.recovery.bitrate_kbps,
            ..AbrSettings::default()
        });
        self.abr.changing = true;
        let generation = self.capture_generation;
        let service = self.recovery.client.clone();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let result = service
                .configure_abr(settings)
                .map_err(|err| err.to_string());
            let _ = proxy.send_event(Event::AbrConfigured(generation, result));
        });
    }

    fn poll_abr(&mut self) {
        if self.abr.pending_configuration {
            self.configure_abr();
            return;
        }
        let elapsed = self.abr.since.elapsed();
        if !self.settings.profile.auto_bitrate
            || !self.abr.enabled
            || self.abr.changing
            || self.abr.sending_feedback
            || elapsed < ABR_FEEDBACK_INTERVAL
        {
            return;
        }
        let Some(network) = self
            .connection
            .as_ref()
            .and_then(|link| link.network_stats().ok())
        else {
            return;
        };
        let Some(rtt) = network.control_rtt_ms else {
            return;
        };
        let Some(sample) = network.fec_packet_sample else {
            return;
        };
        if self.abr.last_fec_sequence == Some(sample.sequence) {
            return;
        }
        self.abr.last_fec_sequence = Some(sample.sequence);
        let feedback = AbrFeedback {
            packet_loss_percent: sample.percent(),
            rtt_ms: f64::from(rtt),
            decode_fps: f64::from(self.abr.frames) / elapsed.as_secs_f64(),
            dropped_frames: self.abr.discarded,
            current_bitrate_kbps: self.abr.current,
        };
        self.abr.since = Instant::now();
        self.abr.frames = 0;
        self.abr.discarded = 0;
        self.abr.sending_feedback = true;
        let generation = self.capture_generation;
        let service = self.recovery.client.clone();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let result = service
                .send_abr_feedback(feedback)
                .map_err(|err| err.to_string());
            let _ = proxy.send_event(Event::AbrFeedback(generation, result));
        });
    }

    pub(super) fn screenshot(&mut self) {
        let Some(video) = self.video.as_mut() else {
            status("尚未收到画面。");
            return;
        };
        match video.snapshot() {
            Ok((w, h, pixels)) => {
                std::thread::spawn(move || match save_screenshot("Sunshine", w, h, &pixels) {
                    Ok(path) => status(&format!("截图已保存到 {}", path.display())),
                    Err(error) => status(&format!("无法保存截图。{error}")),
                });
            }
            Err(err) => status(&err.to_string()),
        }
    }
}

pub(super) fn save_screenshot(
    source: &'static str,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<std::path::PathBuf, String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath},
    };
    let mut raw = std::ptr::null_mut();
    let folder = unsafe {
        if SHGetKnownFolderPath(&FOLDERID_Pictures, 0, std::ptr::null_mut(), &mut raw) < 0
            || raw.is_null()
        {
            return Err("找不到图片文件夹".into());
        }
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let path = std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, len));
        CoTaskMemFree(raw.cast());
        std::path::PathBuf::from(path).join("TernDock")
    };
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = folder.join(format!("{source}-{stamp}-{}.png", std::process::id()));
    image::save_buffer(&path, pixels, width, height, image::ColorType::Rgba8)
        .map_err(|e| e.to_string())?;
    Ok(path)
}

impl ApplicationHandler<Event> for Session {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        match surface::create(events, self.monitor_center) {
            Ok((window, hwnd)) => {
                self.window = Some(window);
                emit(json!({"type":"window","hwnd":hwnd.get()}));
                self.apply_controls();
                // Focus signals placement even for a hidden surface. A bounded
                // fallback also supports clients that only provide the center.
                self.retry_at = Some(Instant::now() + Duration::from_secs(1));
            }
            Err(err) => {
                emit(json!({"type":"error","message":err.to_string()}));
                self.close(events);
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        match event {
            Event::DesktopSnapshot(result) => self.desktop_snapshot_ready(result),
            Event::OpeningStream(sink)
                if sink.generation == self.capture_generation
                    && !self.connect_cancel.load(Ordering::Acquire) =>
            {
                SOUND.stop(self.sink.id);
                self.sink = sink;
                self.video_size = None;
                self.first_frame = false;
                self.consecutive_errors = 0;
                self.video.take();
            }
            Event::Native(id, event)
                if id == self.sink.id
                    && self.sink.generation == self.capture_generation
                    && !self.connect_cancel.load(Ordering::Acquire) =>
            {
                self.stream_event(event_loop, event);
            }
            Event::Connected(generation, result)
                if generation == self.capture_generation
                    && !self.connect_cancel.load(Ordering::Acquire) =>
            {
                self.connected(event_loop, result);
            }
            Event::VerifiedDisplay(generation, display)
                if generation == self.capture_generation
                    && !self.connect_cancel.load(Ordering::Acquire) =>
            {
                self.recovery.display_verified(display);
            }
            Event::OpeningStream(_)
            | Event::Native(..)
            | Event::Connected(..)
            | Event::VerifiedDisplay(..) => {}
            Event::AbrConfigured(generation, result)
                if generation == self.capture_generation && self.abr.changing =>
            {
                self.abr.changing = false;
                if self.abr.pending_configuration {
                    self.configure_abr();
                    return;
                }
                if !self.settings.profile.auto_bitrate
                    && let Some(link) = &self.connection
                    && link.set_bitrate(self.recovery.bitrate_kbps).is_err()
                {
                    // Older hosts cannot apply live rate changes. Negotiate
                    // the saved manual rate as part of the next stream.
                    self.restart();
                    return;
                }
                match result {
                    Ok(config) => {
                        self.abr.enabled = config.enabled;
                        self.abr.host_max_kbps = config.host_max_bitrate_kbps.filter(|v| *v > 0);
                        self.abr.current = config
                            .initial_bitrate_kbps
                            .filter(|_| config.bitrate_applied != Some(false))
                            .unwrap_or(self.recovery.bitrate_kbps);
                        self.abr.since = Instant::now();
                        self.abr.frames = 0;
                        self.abr.discarded = 0;
                    }
                    Err(_) => {
                        self.abr.enabled = false;
                        self.abr.host_max_kbps = None;
                    }
                }
            }
            Event::AbrConfigured(..) => {}
            Event::AbrFeedback(generation, result)
                if generation == self.capture_generation && self.abr.sending_feedback =>
            {
                self.abr.sending_feedback = false;
                if let Ok(adjustment) = result
                    && let Some(rate) = adjustment.new_bitrate_kbps
                {
                    self.abr.current = rate;
                }
            }
            Event::AbrFeedback(..) => {}
            Event::ClipboardDownload(id, sequence, payload) if id == self.clipboard_download_id => {
                self.receive_clipboard(payload, Some(sequence));
            }
            Event::ClipboardDownload(..) => {}
            Event::ClipboardUpload(id, token, result) if self.clipboard_upload_id == Some(id) => {
                self.clipboard_upload_id = None;
                let pending_paste = matches!(self.pending_paste, Some(PendingPaste::Uploading));
                let mut transferred = false;
                if self.accepts_session_input()
                    && self.input_target_ready()
                    && let Some(hwnd) = self.clipboard_hwnd()
                    && let (Some(connection), Some(clipboard), Ok(reference)) =
                        (&self.connection, &mut self.clipboard, result)
                    && let Ok(bytes) = reference.to_wire()
                {
                    let command = AgentClipboard {
                        kind: AgentClipboardKind::BlobReference,
                        token: 0,
                        bytes: &bytes,
                    };
                    transferred = clipboard
                        .send_local(self.clipboard_owner, hwnd, token, || {
                            connection.send_agent_clipboard(command).is_ok()
                        })
                        .unwrap_or(false);
                }
                if pending_paste && transferred {
                    self.wait_for_paste(token.sequence(), HOST_PASTE_DELAY);
                } else if pending_paste {
                    self.show_paste_retry();
                }
            }
            Event::ClipboardUpload(..) => {}
            Event::Command(command) => self.command(event_loop, command),
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => self.close(events),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.resize(),
            event => self.handle_window_input(event),
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: winit::event::DeviceId, event: DeviceEvent) {
        self.handle_device_input(event);
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        // A WS_CHILD does not necessarily get a winit Focused(false) event
        // when the WebView takes focus or the parent leaves the foreground.
        self.sync_native_focus(false);
        let now = Instant::now();
        // open_stream owns the native connection until Connected. A stuck
        // HTTP/RTSP call cannot be cancelled safely in-process. Terminate
        // this player rather than stacking another launch behind its lock.
        if let Some(opening) = &mut self.opening {
            match opening.check(now) {
                OpenState::Waiting => {}
                OpenState::Notify => status(&format!(
                    "仍在等待 Sunshine 准备桌面，本次连接最多等待 {} 秒…",
                    OPEN_TIMEOUT.as_secs()
                )),
                OpenState::Expired => {
                    self.connect_cancel.store(true, Ordering::Release);
                    emit(json!({"type":"error", "message": format!(
                        "连接 Sunshine 超时（{} 秒）。已停止本次连接，请确认主机已启动并可正常采集桌面后重试。",
                        OPEN_TIMEOUT.as_secs()
                    )}));
                    self.close(events);
                    return;
                }
            }
        } else if self.switch_at.is_some_and(|at| now >= at) {
            self.reconfigure();
        } else if self.retry_at.is_some_and(|at| now >= at)
            || self.resize_deadline.is_some_and(|at| now >= at)
        {
            let retry = self.start_retry.take();
            self.restart_stream(retry);
        }
        self.check_monitor(now);
        self.expire_desktop_input(now);
        let interactive = self.input_target_ready() && self.accepts_session_input();
        if interactive {
            self.forward_microphone();
            self.poll_gamepads();
            if self.settings.clipboard {
                if now >= self.clipboard_next {
                    self.clipboard_next = now + Duration::from_millis(200);
                    self.poll_clipboard(LocalCopyPurpose::Synchronize);
                }
                self.deliver_waiting_paste();
            }
        }
        self.tick_metrics();
        self.poll_abr();
        if let Some(connection) = &self.connection {
            let stalled = self.last_frame.elapsed();
            let keyframe_after = if self.first_frame {
                VIDEO_STALL_DELAY
            } else {
                FIRST_KEYFRAME_DELAY
            };
            if !self.keyframe_requested && stalled >= keyframe_after {
                let _ = connection.request_keyframe();
                self.keyframe_requested = true;
            } else if stalled >= VIDEO_STALL_DELAY + VIDEO_KEYFRAME_GRACE {
                self.connection_failed(events, "长时间未收到视频帧。".into());
            }
        }
        let interval = if interactive && (self.settings.gamepad || self.settings.profile.microphone)
        {
            8
        } else if interactive {
            32
        } else {
            100
        };
        events.set_control_flow(ControlFlow::WaitUntil(
            now + Duration::from_millis(interval),
        ));
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.disconnect();
        self.window.take();
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn restart_window_is_bounded_even_if_each_connection_produces_a_frame() {
        let mut retries = Retries::default();
        let mut now = Instant::now();
        let start = now;
        let mut elapsed = Duration::ZERO;
        for expected in RETRY_DELAYS {
            let delay = retries
                .schedule_at(start + elapsed, Duration::ZERO)
                .unwrap();
            assert_eq!(delay.as_secs(), expected);
            elapsed += delay;
            now += delay;
            retries.ready(now);
            now += Duration::from_secs(1);
            retries.decoded(now);
        }
        assert_eq!(elapsed, RECOVERY_WINDOW);
        assert!(retries.schedule(Duration::ZERO).is_none());
        retries.decoded(now + STABLE_PLAYBACK);
        assert_eq!(
            retries.schedule(Duration::ZERO),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn long_recovery_is_for_established_streams_and_counts_network_time() {
        let now = Instant::now();
        let mut retries = Retries::default();
        assert_eq!(retries.limit(), 3);
        retries.ready(now);
        assert_eq!(
            retries.schedule_at(now, Duration::ZERO),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            retries.schedule_at(now + Duration::from_secs(89), Duration::ZERO),
            Some(Duration::from_secs(1))
        );
        assert!(
            retries
                .schedule_at(now + RECOVERY_WINDOW, Duration::ZERO)
                .is_none()
        );
        retries.ready(now + RECOVERY_WINDOW);
        retries.decoded(now + RECOVERY_WINDOW + STABLE_PLAYBACK);
        assert_eq!(
            retries.schedule_at(now + RECOVERY_WINDOW + STABLE_PLAYBACK, Duration::ZERO),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn final_default_resume_must_produce_a_frame_before_a_new_interruption() {
        let mut retries = Retries::default();
        assert!(retries.schedule(Duration::ZERO).is_some());
        retries.final_resume_pending = true;
        assert!(retries.schedule(Duration::ZERO).is_none());
        retries.ready(Instant::now());
        assert_eq!(
            retries.schedule(Duration::ZERO),
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn handoff_does_not_add_two_full_backoffs_to_slow_read_only_probes() {
        let mut retries = Retries::default();
        let start = Instant::now();
        assert!(!retries.quick_probe());
        retries.ready(start);
        let mut now = start + retries.schedule_at(start, Duration::ZERO).unwrap();
        let timeout = Duration::from_millis(1200);
        for expected in [800, 2800] {
            assert!(retries.quick_probe());
            now += timeout;
            let delay = retries.schedule_at(now, timeout).unwrap();
            assert_eq!(delay, Duration::from_millis(expected));
            now += delay;
        }
        assert_eq!(now - start, Duration::from_secs(7));
        assert!(!retries.quick_probe());
        assert_eq!(
            retries.schedule_at(now, Duration::from_secs(10)),
            Some(Duration::from_millis(250))
        );
        assert_eq!(retries.schedule_at(start + RECOVERY_WINDOW, timeout), None);
        // A new connection without a frame uses normal reads even on retry.
        let mut initial = Retries::default();
        assert!(initial.schedule(Duration::ZERO).is_some());
        assert!(!initial.quick_probe());
    }

    #[test]
    fn retryable_restart_requires_the_same_automatic_or_explicit_virtual_target() {
        let virtual_id = deskferry_sunshine::VIRTUAL_SECONDARY_ID;
        let virtual_target = DisplayTarget::VirtualSecondary;
        assert!(retry_same_output(true, false, virtual_id, &virtual_target));
        assert!(retry_same_output(true, false, "", &DisplayTarget::Default));
        assert!(!retry_same_output(
            true,
            false,
            virtual_id,
            &DisplayTarget::Default
        ));
        assert!(!retry_same_output(true, false, "", &virtual_target));
        assert!(!retry_same_output(true, true, virtual_id, &virtual_target));
        assert!(retry_same_output(false, false, virtual_id, &virtual_target));
        assert!(!retry_same_output(
            false,
            false,
            "",
            &DisplayTarget::Default
        ));
        assert!(!retry_same_output(false, true, virtual_id, &virtual_target));
        assert!(!retry_same_output(false, false, "", &virtual_target));
        assert!(!retry_same_output(
            true,
            false,
            "screen",
            &DisplayTarget::Named("screen".into())
        ));
    }

    #[test]
    fn opening_issues_one_notice_and_expires_without_a_connection_handle() {
        let now = Instant::now();
        let mut opening = Opening::new(now);
        assert_eq!(opening.check(now), OpenState::Waiting);
        assert_eq!(opening.check(now + OPEN_NOTICE), OpenState::Notify);
        assert_eq!(
            opening.check(now + OPEN_NOTICE + Duration::from_secs(1)),
            OpenState::Waiting
        );
        assert_eq!(opening.check(now + OPEN_TIMEOUT), OpenState::Expired);
        let mut next = Opening::new(now + OPEN_TIMEOUT);
        assert_eq!(next.check(now + OPEN_TIMEOUT), OpenState::Waiting);
    }
}
