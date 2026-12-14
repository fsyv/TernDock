//! The supervisor decides which pane is visible. Only a visible, focused
//! native window is allowed to inject input, capture audio, or sync clipboard.
use super::*;

pub(super) enum PendingPaste {
    Uploading,
    ReadyAt { sequence: u32, at: Instant },
}

pub(super) enum ClipboardPoll {
    Unchanged,
    WaitForHost(u32, Duration),
    Uploading,
    Failed,
}

/// Send a shortcut without leaving a partially sent modifier held.
/// Each tuple supplies the key and modifiers after key-down and key-up.
fn shortcut(keys: &[(u16, u8, u8)], mut send: impl FnMut(u16, bool, u8) -> bool) -> bool {
    let mut down = 0;
    for &(key, modifiers, _) in keys {
        if !send(key, true, modifiers) {
            break;
        }
        down += 1;
    }
    let mut ok = down == keys.len();
    for &(key, _, modifiers) in keys[..down].iter().rev() {
        if !send(key, false, modifiers) && !send(key, false, modifiers) {
            ok = false;
        }
    }
    ok
}

impl Session {
    pub(super) fn sync_native_focus(&mut self, request: bool) {
        let focused = self.active
            && self.visible
            && !self.released
            && self
                .clipboard_hwnd()
                .is_some_and(|hwnd| embedded_input::focused(hwnd, request));
        if focused == self.focused {
            return;
        }
        self.focused = focused;
        if focused {
            self.resume_session_input();
        } else {
            self.release_session_input();
        }
    }

    pub(super) fn release(&mut self) {
        self.released = true;
        self.focused = false;
        self.release_session_input();
        emit(json!({"type":"release"}));
    }

    pub(super) fn apply_controls(&mut self) {
        SOUND.set_volume((self.settings.volume as f32 / 100.0).clamp(0.0, 1.0));
        SOUND.set_muted(!self.settings.audio || !self.visible);
        let control = !self.settings.view_only;
        self.locked = control && self.settings.lock_mouse;
        let mode = if self.locked {
            PointerMode::Locked
        } else {
            PointerMode::Free
        };
        let changes = self.input.set_pointer_mode(mode);
        self.forward_all(changes);
        let changes = self
            .input
            .set_capture_system_keys(control && self.settings.remote_keys);
        self.forward_all(changes);
        let clipboard_enabled = control && self.settings.clipboard;
        if clipboard_enabled && self.clipboard.is_none() {
            self.clipboard = ClipboardSync::for_playback(std::process::id()).ok();
        } else if !clipboard_enabled {
            self.clipboard = None;
            self.discard_incoming_clipboard();
            self.clipboard_upload_id = None;
            self.pending_paste = None;
        }
        if let Some(connection) = &mut self.connection {
            if !control || !self.settings.gamepad || !self.settings.rumble {
                let _ = self.gamepads.suspend(connection);
            }
            let flags = connection.host_features().unwrap_or_default();
            // In view-only mode the remote pointer must remain in the video.
            let local_cursor = control && !self.locked;
            self.host_cursor_mode = flags & HOST_CURSOR_SHAPE != 0
                && connection.set_local_cursor(local_cursor).is_ok()
                && local_cursor;
            self.clipboard_capabilities = ClipboardCapabilities::from_host_features(flags);
        }
        if let Some(video) = &mut self.video {
            video.configure(self.settings.scaling, self.settings.game_mode);
        }
        self.resize();
        self.resume_session_input();
    }

    pub(super) fn input_target_ready(&self) -> bool {
        self.first_frame && self.connection.is_some()
    }

    pub(super) fn accepts_session_input(&self) -> bool {
        !self.settings.view_only && self.active && self.focused && !self.released
    }

    pub(super) fn release_session_input(&mut self) {
        self.stop_microphone();
        let events = self.input.focus_changed(false);
        self.forward_all(events);
        if let Some(connection) = &mut self.connection {
            let _ = self.gamepads.suspend(connection);
        }
        self.clear_pending_edit();
        // Ignore any late blob reference, even after input is re-enabled.
        self.clipboard_upload_id = None;
        if let Some(clipboard) = &mut self.clipboard {
            clipboard.set_focus(self.clipboard_owner, false);
        }
        if let Some(link) = &self.connection {
            let _ = link.set_clipboard_owner(false);
        }
        self.refresh_grab();
    }

    pub(super) fn resume_session_input(&mut self) {
        let ready = self.accepts_session_input() && self.input_target_ready();
        let changes = self.input.focus_changed(ready);
        self.forward_all(changes);
        if let Some(link) = &self.connection {
            let _ = link.set_clipboard_owner(ready && self.settings.clipboard);
        }
        if ready
            && self.settings.profile.microphone
            && self.microphone.is_none()
            && self.recovery.stream_options.microphone
        {
            self.start_microphone();
        } else if !ready || !self.settings.profile.microphone {
            self.stop_microphone();
        }
        if let Some(clipboard) = &mut self.clipboard {
            clipboard.set_focus(self.clipboard_owner, ready);
        }
        self.refresh_grab();
    }
    pub(super) fn refresh_grab(&mut self) {
        let lock = self.locked && self.input.is_focused() && self.input_target_ready();
        self.confinement
            .update(self.clipboard_hwnd().filter(|_| lock));
        self.update_cursor();
    }

    pub(super) fn update_cursor(&self) {
        if let Some(window) = &self.window {
            let accepts_input = self.input.is_focused() && self.input_target_ready();
            let locked = self.locked && accepts_input;
            let remote_hidden = self.host_cursor_mode
                && !self.host_cursor_visible
                && accepts_input
                && self.input.pointer_over_video();
            window.set_cursor_visible(!locked && !remote_hidden);
        }
    }

    fn clear_pending_edit(&mut self) {
        self.control = false;
        self.shift = false;
        self.alt = false;
        self.ime_composing = false;
        self.pending_paste = None;
        self.suppress_paste_key = false;
        self.discard_incoming_clipboard();
    }

    fn forward(&self, event: InputEvent) {
        if self.settings.view_only || !self.input_target_ready() {
            return;
        }
        let Some(connection) = &self.connection else {
            return;
        };
        match event {
            InputEvent::MoveAbsolute {
                x,
                y,
                width,
                height,
            } => {
                let _ = connection.mouse_position(x, y, width, height);
            }
            InputEvent::MoveRelative { dx, dy } => {
                let _ = connection.mouse_move(dx, dy);
            }
            InputEvent::Button { button, pressed } => {
                let _ = connection.mouse_button(button as u8, pressed);
            }
            InputEvent::Scroll { delta, horizontal } => {
                let _ = if horizontal {
                    connection.scroll(0, delta)
                } else {
                    connection.scroll(delta, 0)
                };
            }
            InputEvent::Key {
                virtual_key,
                pressed,
                modifiers,
                flags,
            } => {
                let _ = connection.key_with_flags(virtual_key & 0xff, pressed, modifiers, flags);
            }
        }
    }

    fn forward_all(&self, events: impl IntoIterator<Item = InputEvent>) {
        for event in events {
            self.forward(event);
        }
    }

    pub(super) fn resize(&mut self) {
        let Some(window) = &self.window else { return };
        let area = window.inner_size();
        let (x, y) = (f64::from(area.width), f64::from(area.height));
        self.input.set_video_rect(
            self.video_size
                .and_then(|(w, h)| match self.settings.scaling {
                    Scaling::Stretch => VideoRect::new(0.0, 0.0, x, y),
                    Scaling::Original if area.width >= w && area.height >= h => VideoRect::new(
                        f64::from((area.width - w) / 2),
                        f64::from((area.height - h) / 2),
                        f64::from(w),
                        f64::from(h),
                    ),
                    _ => VideoRect::fit(x, y, w, h),
                }),
        );
        self.refresh_grab();
    }

    pub(super) fn paste(&self) {
        if self.settings.view_only || !self.input_target_ready() {
            return;
        }
        if let (Some(hwnd), Some(link)) = (self.clipboard_hwnd(), &self.connection) {
            match clipboard::read_text_to_type(hwnd.get() as *mut _) {
                Ok(Some(text)) => {
                    if let Err(err) = link.text(&text) {
                        status(&err.to_string());
                    }
                }
                Ok(None) => status("剪贴板没有可粘贴的文本。"),
                Err(_) => status("无法读取剪贴板。"),
            }
        }
    }

    pub(super) fn ctrl_alt_del(&mut self) {
        if self.settings.view_only {
            return;
        }
        if !self.input_target_ready() {
            status("串流尚未就绪，无法发送 Ctrl + Alt + Delete。");
            return;
        }
        self.clear_pending_edit();
        let changes = self.input.release_all();
        self.forward_all(changes);
        if let Some(link) = &self.connection {
            let keys = [(0xa2, 2, 0), (0xa4, 6, 2), (0x2e, 6, 6)];
            if shortcut(&keys, |vk, down, mods| link.key(vk, down, mods).is_ok()) {
                status("已发送 Ctrl + Alt + Delete，请查看远端是否响应。");
            } else {
                status("发送 Ctrl + Alt + Delete 失败，请检查串流连接。");
            }
        }
    }

    pub(super) fn clipboard_hwnd(&self) -> Option<NonZeroIsize> {
        let RawWindowHandle::Win32(handle) = self.window.as_ref()?.window_handle().ok()?.as_raw()
        else {
            return None;
        };
        Some(handle.hwnd)
    }

    pub(super) fn discard_incoming_clipboard(&mut self) {
        self.clipboard_download_id = self.clipboard_download_id.wrapping_add(1);
        self.queued_clipboard = None;
    }

    pub(super) fn poll_clipboard(&mut self, purpose: LocalCopyPurpose) -> ClipboardPoll {
        if !self.accepts_session_input()
            || !self.input_target_ready()
            || !(self.clipboard_capabilities.text || self.clipboard_capabilities.png)
        {
            return ClipboardPoll::Unchanged;
        }
        if self.clipboard_upload_id.is_some() {
            return ClipboardPoll::Uploading;
        }
        let Some(hwnd) = self.clipboard_hwnd() else {
            return ClipboardPoll::Unchanged;
        };
        let (Some(connection), Some(clipboard)) = (&self.connection, &mut self.clipboard) else {
            return ClipboardPoll::Unchanged;
        };
        if let Some((payload, expected_sequence)) = self.queued_clipboard.take()
            && matches!(
                clipboard.apply_remote(
                    self.clipboard_owner,
                    hwnd,
                    &payload,
                    Some(expected_sequence),
                ),
                Err(ClipboardError::Busy)
            )
        {
            self.queued_clipboard = Some((payload, expected_sequence));
            return ClipboardPoll::Failed;
        }
        let item = match clipboard.poll_local(self.clipboard_owner, hwnd, purpose) {
            Ok(Some(item)) => item,
            Ok(None) if purpose == LocalCopyPurpose::Paste => {
                return match clipboard.recent_send_delay(self.clipboard_owner, hwnd) {
                    Ok(Some((sequence, delay))) => ClipboardPoll::WaitForHost(sequence, delay),
                    Ok(None) => ClipboardPoll::Unchanged,
                    Err(_) => ClipboardPoll::Failed,
                };
            }
            Ok(None) => return ClipboardPoll::Unchanged,
            Err(_) => return ClipboardPoll::Failed,
        };
        let (mime, kind) = if item.payload.is_png() {
            (ClipboardMime::Png, AgentClipboardKind::Png)
        } else {
            (ClipboardMime::Text, AgentClipboardKind::Text)
        };
        if !self.clipboard_capabilities.supports(mime) {
            let _ = clipboard.skip_local(self.clipboard_owner, hwnd, item.token);
            return ClipboardPoll::Unchanged;
        }
        if item.payload.bytes().len() <= AGENT_CLIPBOARD_OUTGOING_LIMIT.saturating_sub(10) {
            let command = AgentClipboard {
                kind,
                token: 0,
                bytes: item.payload.bytes(),
            };
            return match clipboard.send_local(self.clipboard_owner, hwnd, item.token, || {
                connection.send_agent_clipboard(command).is_ok()
            }) {
                Ok(true) => ClipboardPoll::WaitForHost(item.token.sequence(), HOST_PASTE_DELAY),
                _ => ClipboardPoll::Failed,
            };
        }
        let upload_id = NEXT_STREAM.fetch_add(1, Ordering::Relaxed);
        self.clipboard_upload_id = Some(upload_id);
        let proxy = self.proxy.clone();
        let service = self.recovery.client.clone();
        std::thread::spawn(move || {
            let payload = match item.payload {
                ClipboardPayload::Text(text) => text.into_bytes(),
                ClipboardPayload::Png(image) => image,
            };
            let answer = service
                .upload_clipboard_blob(mime, payload)
                .map_err(|err| err.to_string());
            let _ = proxy.send_event(Event::ClipboardUpload(upload_id, item.token, answer));
        });
        ClipboardPoll::Uploading
    }

    pub(super) fn fetch_clipboard(&mut self, reference: ClipboardReference) {
        if !self.accepts_session_input()
            || !self.input_target_ready()
            || !self.clipboard_capabilities.supports(reference.mime)
        {
            return;
        }
        let Some(sequence) = self.foreground_clipboard_sequence() else {
            return;
        };
        self.discard_incoming_clipboard();
        let id = self.clipboard_download_id;
        let proxy = self.proxy.clone();
        let service = self.recovery.client.clone();
        std::thread::spawn(move || {
            if let Ok(bytes) = service.download_clipboard_blob(&reference) {
                let result = match reference.mime {
                    ClipboardMime::Text => ClipboardPayload::from_text_bytes(&bytes),
                    ClipboardMime::Png => ClipboardPayload::from_png_bytes(&bytes),
                };
                if let Ok(item) = result {
                    let _ = proxy.send_event(Event::ClipboardDownload(id, sequence, item));
                }
            }
        });
    }

    fn foreground_clipboard_sequence(&self) -> Option<u32> {
        self.clipboard
            .as_ref()?
            .foreground_sequence(self.clipboard_owner, self.clipboard_hwnd()?)
    }

    pub(super) fn receive_clipboard(
        &mut self,
        payload: ClipboardPayload,
        expected_sequence: Option<u32>,
    ) {
        if !self.accepts_session_input() || !self.input_target_ready() || self.connection.is_none()
        {
            return;
        }
        let Some(sequence) = self.foreground_clipboard_sequence() else {
            return;
        };
        if expected_sequence.is_some_and(|expected| expected != sequence) {
            return;
        }
        let mime = if payload.is_png() {
            ClipboardMime::Png
        } else {
            ClipboardMime::Text
        };
        if self.clipboard_capabilities.supports(mime) {
            self.queued_clipboard = Some((payload, sequence));
            self.poll_clipboard(LocalCopyPurpose::Synchronize);
        }
    }

    pub(super) fn wait_for_paste(&mut self, sequence: u32, delay: Duration) {
        self.pending_paste = Some(PendingPaste::ReadyAt {
            sequence,
            at: Instant::now() + delay,
        });
    }

    pub(super) fn show_paste_retry(&mut self) {
        self.pending_paste = None;
        let message = "这次粘贴未发送，请重新按 Ctrl+V";
        status(message);
    }

    pub(super) fn deliver_waiting_paste(&mut self) {
        let Some(PendingPaste::ReadyAt { sequence, at }) = self.pending_paste else {
            return;
        };
        if !self.accepts_session_input() || !self.input_target_ready() || Instant::now() < at {
            return;
        }
        self.pending_paste = None;
        if self.foreground_clipboard_sequence() != Some(sequence) {
            self.show_paste_retry();
            return;
        }
        // A clipboard upload may outlast the normal manual-input grace time.
        self.preempt_desktop();
        let Some(connection) = &self.connection else {
            return;
        };
        let keys = [(0xa2, 2, 0), (0x56, 2, 2)];
        let start = usize::from(self.input.control_held());
        if !shortcut(&keys[start..], |vk, down, mods| {
            connection.key(vk, down, mods).is_ok()
        }) {
            self.show_paste_retry();
        }
    }

    fn start_microphone(&mut self) {
        if !self.recovery.stream_options.microphone {
            status("可在连接前的画质设置中允许麦克风");
            return;
        }
        let Some(connection) = &mut self.connection else {
            return;
        };
        if !connection
            .microphone_info()
            .is_ok_and(|info| info.is_some())
        {
            status("主机未开启本次连接的麦克风输入");
            return;
        }
        match Microphone::start() {
            Ok(capture) => match connection.start_microphone() {
                Ok(()) => {
                    self.microphone = Some(capture);
                    status("麦克风正在传送");
                }
                Err(err) => status(&format!("无法接通主机麦克风：{err}")),
            },
            Err(err) => status(&format!("无法打开本机麦克风：{err}")),
        }
    }

    fn stop_microphone(&mut self) {
        if let Some(mut capture) = self.microphone.take() {
            capture.stop();
            if let Some(connection) = &mut self.connection {
                let _ = connection.stop_microphone();
            }
        }
    }

    pub(super) fn forward_microphone(&mut self) {
        let (Some(capture), Some(connection)) = (&self.microphone, &mut self.connection) else {
            return;
        };
        let mut error = capture.take_error();
        if error.is_none() && capture.is_running() {
            for packet in capture.drain() {
                if let Err(err) = connection.send_microphone_opus(packet.as_bytes()) {
                    error = Some(err.to_string());
                    break;
                }
            }
        } else if error.is_none() {
            error = Some("本机录音已经停止".into());
        }
        if let Some(error) = error {
            self.stop_microphone();
            status(&format!("麦克风已关闭：{error}"));
        }
    }

    pub(super) fn handle_window_input(&mut self, event: WindowEvent) {
        // Check the native child before dispatching the first key or button.
        // A passive focus notification must never close a WebView panel.
        self.sync_native_focus(false);
        // Only intervention in this remote surface preempts automation.
        // Movement elsewhere on the local desktop never reaches this path.
        if self.visible
            && (matches!(&event, WindowEvent::MouseInput { .. })
                || (self.accepts_session_input()
                    && matches!(
                        &event,
                        WindowEvent::KeyboardInput {
                            is_synthetic: false,
                            ..
                        } | WindowEvent::MouseWheel { .. }
                            | WindowEvent::Ime(
                                winit::event::Ime::Preedit(..) | winit::event::Ime::Commit(..)
                            )
                    )))
        {
            self.preempt_desktop();
        }
        match event {
            WindowEvent::Moved(_) if self.locked => self.refresh_grab(),
            WindowEvent::CursorMoved { position, .. } => {
                let movement = self.input.pointer_moved(position.x, position.y);
                if movement.is_some() {
                    self.preempt_desktop();
                }
                self.forward_all(movement);
                self.update_cursor();
                // After releasing input, lock_mouse is still configured but
                // the pointer is free. Let either end of the top edge reveal
                // the controls, including on wide and high-DPI displays.
                if (!self.locked || self.released)
                    && let Some(window) = &self.window
                {
                    let scale = window.scale_factor();
                    if position.y <= 10.0 * scale
                        && self
                            .last_reveal
                            .is_none_or(|at| at.elapsed() >= Duration::from_millis(500))
                    {
                        emit(json!({"type":"reveal"}));
                        self.last_reveal = Some(Instant::now());
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                let movement = self.input.pointer_left();
                self.forward_all(movement);
                self.update_cursor();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                if pressed {
                    if !self.visible {
                        return;
                    }
                    self.pending_paste = None;
                    if !self.active {
                        // An unfocused split or an open settings panel owns
                        // this click. Let TD select the pane first.
                        emit(json!({"type":"focus"}));
                        return;
                    }
                    self.released = false;
                    self.sync_native_focus(true);
                    if !self.focused {
                        return;
                    }
                    if !self.locked
                        && !self.input.pointer_over_video()
                        && let Some((x, y)) =
                            self.clipboard_hwnd().and_then(embedded_input::pointer)
                    {
                        // The first click after a show need not be preceded by
                        // WM_MOUSEMOVE. button() sends these coordinates first.
                        let _ = self.input.pointer_moved(x, y);
                    }
                }
                if let Some(button) = MouseButton::from_winit(button) {
                    let changes = self.input.button(button, pressed);
                    self.forward_all(changes);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        (f64::from(x) * 120.0, f64::from(y) * 120.0)
                    }
                    MouseScrollDelta::PixelDelta(pos) => (pos.x * 3.0, pos.y * 3.0),
                };
                let vertical = self.input.wheel(y.round() as i16, false);
                let horizontal = self.input.wheel(x.round() as i16, true);
                self.forward_all(vertical.into_iter().chain(horizontal));
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if is_synthetic {
                    return;
                }
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                let pressed = event.state == ElementState::Pressed;
                if matches!(code, KeyCode::F8 | KeyCode::F11) {
                    if pressed && !event.repeat {
                        emit(json!({"type":if code == KeyCode::F8 {"menu"} else {"fullscreen"}}));
                    }
                    return;
                }
                if !self.accepts_session_input() {
                    return;
                }
                match code {
                    KeyCode::ControlLeft | KeyCode::ControlRight => self.control = pressed,
                    KeyCode::ShiftLeft | KeyCode::ShiftRight => self.shift = pressed,
                    KeyCode::AltLeft | KeyCode::AltRight => self.alt = pressed,
                    _ => {}
                }
                if self.control && self.alt && self.shift {
                    self.release();
                    return;
                }
                if code == KeyCode::KeyV {
                    if self.suppress_paste_key {
                        self.suppress_paste_key = pressed;
                        return;
                    }
                    if pressed && self.input.control_held() && !self.ime_composing && !event.repeat
                    {
                        let intercept = match self.poll_clipboard(LocalCopyPurpose::Paste) {
                            ClipboardPoll::Unchanged => self.pending_paste.is_some(),
                            ClipboardPoll::WaitForHost(sequence, delay) => {
                                self.wait_for_paste(sequence, delay);
                                true
                            }
                            ClipboardPoll::Uploading => {
                                self.pending_paste = Some(PendingPaste::Uploading);
                                true
                            }
                            ClipboardPoll::Failed => {
                                self.show_paste_retry();
                                true
                            }
                        };
                        if intercept {
                            self.suppress_paste_key = true;
                            return;
                        }
                    }
                }
                if pressed {
                    self.pending_paste = None;
                }
                let key = if !self.ime_composing || !pressed {
                    self.input.key(code, pressed)
                } else {
                    None
                };
                self.forward_all(key);
            }
            WindowEvent::Ime(winit::event::Ime::Preedit(text, _)) => {
                self.ime_composing =
                    self.accepts_session_input() && self.input_target_ready() && !text.is_empty();
            }
            WindowEvent::Ime(winit::event::Ime::Commit(text)) => {
                self.ime_composing = false;
                self.pending_paste = None;
                if self.accepts_session_input()
                    && self.input_target_ready()
                    && let Some(connection) = &self.connection
                {
                    let _ = connection.text(&text);
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_device_input(&mut self, event: DeviceEvent) {
        if self.locked
            && let DeviceEvent::MouseMotion { delta } = event
        {
            self.sync_native_focus(false);
            let movement = self.input.relative_moved(delta.0, delta.1);
            if movement.is_some() {
                self.preempt_desktop();
            }
            self.forward_all(movement);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_unwinds_only_accepted_keys_even_if_a_modifier_fails() {
        let mut sent = Vec::new();
        assert!(!shortcut(
            &[(0xa2, 2, 0), (0xa4, 6, 2), (0x2e, 6, 6)],
            |vk, down, mods| {
                sent.push((vk, down, mods));
                vk != 0xa4
            }
        ));
        assert_eq!(sent, [(0xa2, true, 2), (0xa4, true, 6), (0xa2, false, 0)]);
    }

    #[test]
    fn shortcut_retries_failed_releases_and_still_releases_the_other_modifiers() {
        let mut sent = Vec::new();
        assert!(!shortcut(
            &[(0xa2, 2, 0), (0x56, 2, 2)],
            |vk, down, mods| {
                sent.push((vk, down, mods));
                vk != 0x56 || down
            }
        ));
        assert_eq!(
            sent,
            [
                (0xa2, true, 2),
                (0x56, true, 2),
                (0x56, false, 2),
                (0x56, false, 2),
                (0xa2, false, 0)
            ]
        );
    }
}
