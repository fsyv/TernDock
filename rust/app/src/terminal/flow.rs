use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::sync::{Notify, broadcast, oneshot};
use tokio::time::timeout;
use uuid::Uuid;

use super::{TerminalEvent, Terminals};
use crate::{ssh::SshSessions, stream_terminal::StreamSessions};

const HIGH_WATER_MARK: usize = 1024 * 1024;
const LOW_WATER_MARK: usize = 8 * 1024;
const DETACHED_REPLAY_LIMIT: usize = 512 * 1024;

struct State {
    home: Destination,
    popup: Option<PopupRoute>,
    returning: bool,
    home_channel_failed: bool,
    pending_exit: Option<TerminalEvent>,
    replay: VecDeque<String>,
    replay_units: usize,
    direct_paused: bool,
    leases: HashMap<String, String>,
    drains: HashMap<String, Drain>,
    unacked: usize,
    backed_up: bool,
    flushing: bool,
    closed: bool,
    #[cfg(any(windows, target_os = "macos"))]
    command_display: Option<crate::ai_capabilities::commands::DisplayFilter>,
}

struct Destination {
    label: String,
    channel: Channel<TerminalEvent>,
}

struct PopupRoute {
    destination: Destination,
    owns_lifetime: bool,
    home_paused: bool,
}

struct Drain {
    lease: Option<String>,
    done: oneshot::Sender<()>,
}

impl State {
    fn destination(&self) -> &Destination {
        self.popup
            .as_ref()
            .map_or(&self.home, |popup| &popup.destination)
    }

    fn paused(&self) -> bool {
        self.returning
            || self.direct_paused
            || match &self.popup {
                Some(popup) => self
                    .leases
                    .values()
                    .any(|owner| owner == &popup.destination.label),
                None => !self.leases.is_empty(),
            }
    }

    fn blocked(&self) -> bool {
        !self.closed && !self.flushing && (self.paused() || self.backed_up)
    }

    fn remember(&mut self, data: &str, units: usize) {
        if units == 0 {
            return;
        }
        self.replay.push_back(data.into());
        self.replay_units = self.replay_units.saturating_add(units);
        while let Some(head) = self.replay.front_mut() {
            let overflow = self.replay_units.saturating_sub(DETACHED_REPLAY_LIMIT);
            if overflow == 0 {
                break;
            }
            let mut discarded = 0;
            let mut boundary = 0;
            for character in head.chars() {
                discarded += character.len_utf16();
                boundary += character.len_utf8();
                if discarded >= overflow {
                    break;
                }
            }
            self.replay_units -= discarded;
            if boundary == head.len() {
                self.replay.pop_front();
            } else {
                head.drain(..boundary);
            }
        }
    }

    fn clear_replay(&mut self) {
        self.replay.clear();
        self.replay_units = 0;
    }
}

pub(crate) struct OutputFlow {
    state: Mutex<State>,
    blocking: Condvar,
    wake: Notify,
    protocol: &'static str,
    subscribers: OnceLock<broadcast::Sender<Arc<str>>>,
    #[cfg(any(windows, target_os = "macos"))]
    revision: AtomicU64,
    #[cfg(any(windows, target_os = "macos"))]
    input_revision: AtomicU64,
    pub(crate) zmodem: super::zmodem::Control,
}

impl OutputFlow {
    pub(crate) fn new(
        home: &str,
        output: Channel<TerminalEvent>,
        protocol: &'static str,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                home: Destination {
                    label: home.into(),
                    channel: output,
                },
                popup: None,
                returning: false,
                home_channel_failed: false,
                pending_exit: None,
                replay: VecDeque::new(),
                replay_units: 0,
                direct_paused: false,
                leases: HashMap::new(),
                drains: HashMap::new(),
                unacked: 0,
                backed_up: false,
                flushing: false,
                closed: false,
                #[cfg(any(windows, target_os = "macos"))]
                command_display: None,
            }),
            blocking: Condvar::new(),
            wake: Notify::new(),
            protocol,
            subscribers: OnceLock::new(),
            #[cfg(any(windows, target_os = "macos"))]
            revision: AtomicU64::new(0),
            #[cfg(any(windows, target_os = "macos"))]
            input_revision: AtomicU64::new(0),
            zmodem: super::zmodem::Control::default(),
        })
    }

    pub(crate) fn accepts(&self, label: &str) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.destination().label == label)
    }

    pub(crate) fn destination_label(&self) -> String {
        self.state.lock().unwrap().destination().label.clone()
    }

    pub(crate) fn attached_to(&self, label: &str) -> bool {
        self.state.lock().is_ok_and(|state| {
            state
                .popup
                .as_ref()
                .is_some_and(|popup| popup.destination.label == label)
        })
    }

    pub(crate) fn owned_by(&self, label: &str) -> bool {
        self.state.lock().is_ok_and(|state| {
            state
                .popup
                .as_ref()
                .filter(|popup| popup.owns_lifetime)
                .map_or(&state.home.label, |popup| &popup.destination.label)
                == label
        })
    }

    pub(crate) fn protocol(&self) -> &'static str {
        self.protocol
    }

    pub(crate) fn paused_for(&self, owner: &str) -> bool {
        self.state.lock().is_ok_and(|state| {
            !state.closed && !state.flushing && state.leases.values().any(|label| label == owner)
        })
    }

    pub(crate) fn rebind(
        &self,
        label: &str,
        output: Channel<TerminalEvent>,
        owns_lifetime: bool,
    ) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|error| error.to_string())?;
        if state.closed || state.flushing || state.popup.is_some() || state.pending_exit.is_some() {
            return Err("Terminal session is unavailable to attach".into());
        }
        if !state.leases.values().any(|owner| owner == label) {
            return Err("The popup has no terminal output pause lease".into());
        }
        let home_paused = state.direct_paused;
        state.returning = false;
        state.popup = Some(PopupRoute {
            destination: Destination {
                label: label.into(),
                channel: output,
            },
            owns_lifetime,
            home_paused,
        });
        state.unacked = 0;
        state.backed_up = false;
        state.direct_paused = false;
        state.drains.clear();
        Ok(())
    }

    pub(crate) fn restore(
        &self,
        label: &str,
        release_leases: bool,
        home_output: Option<Channel<TerminalEvent>>,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if state
            .popup
            .as_ref()
            .is_some_and(|popup| popup.destination.label == label)
        {
            let popup = state.popup.take().unwrap();
            state.direct_paused = popup.home_paused;
            state.unacked = 0;
            state.backed_up = false;
            state.drains.clear();
            state.returning = true;
        }
        if release_leases {
            state.leases.retain(|_, owner| owner != label);
        }
        if state.returning {
            if let Some(output) = home_output {
                state.home.channel = output;
                state.home_channel_failed = false;
            }
            // Tauri advances the previous channel's message index even when delivery fails.
            if state.home_channel_failed {
                return Err("The home terminal needs a new output channel".into());
            }
            if state.replay_units != 0 || state.pending_exit.is_none() {
                let data = state.replay.iter().map(String::as_str).collect();
                if let Err(error) = state.home.channel.send(TerminalEvent::Replay { data }) {
                    state.home_channel_failed = true;
                    return Err(error.to_string());
                }
                state.unacked = state.unacked.saturating_add(state.replay_units);
                state.backed_up = state.unacked >= HIGH_WATER_MARK;
                state.clear_replay();
            }
            if let Some(exit) = &state.pending_exit {
                if let Err(error) = state.home.channel.send(exit.clone()) {
                    state.home_channel_failed = true;
                    return Err(error.to_string());
                }
                state.pending_exit = None;
            }
            state.returning = false;
        }
        self.wake_reader();
        Ok(())
    }

    pub(crate) fn replay(&self) -> String {
        self.state
            .lock()
            .map(|state| state.replay.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    pub(crate) fn clear_replay(&self, label: &str) {
        if let Ok(mut state) = self.state.lock()
            && state
                .popup
                .as_ref()
                .is_some_and(|popup| popup.destination.label == label)
        {
            state.clear_replay();
        }
    }

    pub(crate) fn event(&self, event: TerminalEvent) -> tauri::Result<()> {
        let mut state = self.state.lock().unwrap();
        if state.returning && matches!(event, TerminalEvent::Exit { .. }) {
            state.pending_exit = Some(event);
            return Ok(());
        }
        if state.popup.is_some() {
            if matches!(event, TerminalEvent::Exit { .. }) {
                while let Some(data) = state.replay.pop_front() {
                    let _ = state.home.channel.send(TerminalEvent::Replay { data });
                }
                state.replay_units = 0;
                let _ = state.home.channel.send(event.clone());
            } else if matches!(&event, TerminalEvent::Telnet { name: "echo", .. }) {
                let _ = state.home.channel.send(event.clone());
            }
            let _ = state.destination().channel.send(event);
            return Ok(());
        }
        state.destination().channel.send(event)
    }

    fn wake_reader(&self) {
        self.blocking.notify_all();
        self.wake.notify_one();
    }

    pub(crate) async fn changed(&self) {
        self.wake.notified().await;
    }

    pub(crate) fn readable(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.closed && !state.blocked()
    }

    pub(crate) fn closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.subscribers
            .get_or_init(|| broadcast::channel(128).0)
            .subscribe()
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn update_input(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.input_revision.fetch_add(1, Ordering::AcqRel);
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn claim_command_input(&self, expected: u64) -> Option<u64> {
        self.revision.compare_exchange(expected, expected.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire).ok()?;
        Some(self.input_revision.fetch_add(1, Ordering::AcqRel).wrapping_add(1))
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn claim_command_interrupt(&self, expected: u64) -> bool {
        let claimed = self.input_revision.compare_exchange(expected, expected.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire).is_ok();
        if claimed {
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
        claimed
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn begin_command_display(
        &self,
        owner: &str,
        revision: u64,
        marker: &str,
        command: &str,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.destination().label != owner || state.blocked()
            || state.command_display.is_some()
            || self.revision.compare_exchange(revision, revision.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Err("The terminal changed before the approved command could be sent".into());
        }
        self.display(&mut state, format!("{command}\r\n"))?;
        state.command_display = Some(crate::ai_capabilities::commands::DisplayFilter::new(marker));
        Ok(())
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn end_command_display(&self, marker: &str) {
        let mut state = self.state.lock().unwrap();
        if state.command_display.as_ref().is_some_and(|filter| filter.marker() == marker) {
            state.command_display = None;
        }
    }

    fn send(&self, state: &mut State, data: String) -> Result<(), String> {
        if state.closed {
            return Err("The terminal has closed".into());
        }
        if let Some(output) = self
            .subscribers
            .get()
            .filter(|output| output.receiver_count() > 0)
        {
            let _ = output.send(Arc::from(data.as_str()));
        }
        #[cfg(any(windows, target_os = "macos"))]
        self.revision.fetch_add(1, Ordering::AcqRel);
        #[cfg(any(windows, target_os = "macos"))]
        let data = match state.command_display.as_mut() {
            Some(filter) => {
                let visible = filter.push(&data);
                if visible.is_empty() {
                    return Ok(());
                }
                visible
            }
            None => data,
        };
        self.display(state, data)
    }

    fn display(&self, state: &mut State, data: String) -> Result<(), String> {
        let units = data.encode_utf16().count();
        if !state.returning {
            state.unacked = state.unacked.saturating_add(units);
            state.backed_up |= state.unacked >= HIGH_WATER_MARK;
        }
        if state.popup.is_some() || state.returning {
            state.remember(&data, units);
            if !state.home_channel_failed {
                state.home_channel_failed = state
                    .home
                    .channel
                    .send(TerminalEvent::LogOutput { data: data.clone() })
                    .is_err();
            }
            if let Some(popup) = &state.popup {
                let _ = popup
                    .destination
                    .channel
                    .send(TerminalEvent::Output { data });
            }
            return Ok(());
        }
        state
            .destination()
            .channel
            .send(TerminalEvent::Output { data })
            .map_err(|error| error.to_string())
    }

    pub(crate) fn send_blocking(&self, data: String) -> Result<(), String> {
        let state = self.state.lock().unwrap();
        let mut state = self
            .blocking
            .wait_while(state, |state| state.blocked())
            .unwrap();
        self.send(&mut state, data)
    }

    pub(crate) fn send_pending(&self, pending: &mut Option<String>) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if !state.blocked()
            && let Some(data) = pending.take()
        {
            self.send(&mut state, data)?;
        }
        Ok(())
    }

    pub(crate) async fn send_async(&self, data: String) -> Result<(), String> {
        let mut pending = Some(data);
        loop {
            self.send_pending(&mut pending)?;
            if pending.is_none() {
                return Ok(());
            }
            self.changed().await;
        }
    }

    pub(crate) fn finish_local_output(&self) {
        self.zmodem.shutdown();
        let mut state = self.state.lock().unwrap();
        state.flushing = true;
        state.drains.clear();
        self.wake_reader();
    }

    pub(crate) fn close(&self) {
        self.zmodem.shutdown();
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.leases.clear();
        state.drains.clear();
        self.wake_reader();
    }

    fn pause(&self, owner: &str, paused: bool) {
        let mut state = self.state.lock().unwrap();
        if state.destination().label != owner {
            return;
        }
        state.direct_paused = paused;
        if !paused {
            state.drains.retain(|_, drain| drain.lease.is_some());
        }
        self.wake_reader();
    }

    fn ack(&self, owner: &str, units: usize) {
        let mut state = self.state.lock().unwrap();
        if state.destination().label != owner {
            return;
        }
        state.unacked = state.unacked.saturating_sub(units);
        if state.backed_up && state.unacked <= LOW_WATER_MARK {
            state.backed_up = false;
            self.wake_reader();
        }
    }

    fn acquire(&self, owner: &str) -> Value {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.flushing {
            return failure("Missing terminal session");
        }
        let lease = Uuid::new_v4().to_string();
        state.leases.insert(lease.clone(), owner.into());
        self.wake_reader();
        json!({ "success": true, "leaseId": lease })
    }

    fn release(&self, owner: &str, lease: &str, keep_paused: bool) -> Value {
        let mut state = self.state.lock().unwrap();
        if state.leases.get(lease).map(String::as_str) != Some(owner) {
            return failure("Invalid terminal flow pause lease");
        }
        state.leases.remove(lease);
        if state.destination().label == owner {
            state.direct_paused |= keep_paused;
        }
        state
            .drains
            .retain(|_, drain| drain.lease.as_deref() != Some(lease));
        self.wake_reader();
        json!({ "success": true })
    }

    async fn drain(&self, owner: &str, session_id: &str, lease: Option<String>) -> Value {
        let (request_id, done) = {
            let mut state = self.state.lock().unwrap();
            if lease
                .as_ref()
                .is_some_and(|lease| state.leases.get(lease).map(String::as_str) != Some(owner))
            {
                return failure("Invalid terminal flow pause lease");
            }
            if state.closed || state.flushing || !state.paused() {
                return failure("Output drain unavailable");
            }
            if state.popup.is_some() && state.destination().label != owner {
                return failure("Output drain unavailable");
            }
            let request_id = Uuid::new_v4().to_string();
            let (send, done) = oneshot::channel();
            // The same lock and ordered channel cover terminal output and the drain marker.
            if state
                .destination()
                .channel
                .send(TerminalEvent::OutputDrain {
                    session_id: session_id.into(),
                    request_id: request_id.clone(),
                })
                .is_err()
            {
                return failure("Output drain unavailable");
            }
            state
                .drains
                .insert(request_id.clone(), Drain { lease, done: send });
            (request_id, done)
        };
        let _request = DrainRegistration {
            flow: self,
            id: &request_id,
        };
        match timeout(Duration::from_secs(2), done).await {
            Ok(Ok(())) => json!({ "success": true }),
            Ok(Err(_)) => failure("Output drain unavailable"),
            Err(_) => failure("timeout"),
        }
    }
}

struct DrainRegistration<'a> {
    flow: &'a OutputFlow,
    id: &'a str,
}

impl Drop for DrainRegistration<'_> {
    fn drop(&mut self) {
        self.flow.state.lock().unwrap().drains.remove(self.id);
    }
}

fn failure(error: &str) -> Value {
    json!({ "success": false, "error": error })
}

pub(crate) fn for_session(
    app: &tauri::AppHandle,
    owner: &str,
    id: &str,
) -> Option<Arc<OutputFlow>> {
    #[cfg(windows)]
    if let Some(flow) = crate::plugin_guest::connections::output_flow(app, owner, id) {
        return Some(flow);
    }
    app.state::<Terminals>()
        .session(owner, id)
        .map(|session| Arc::clone(&session.output))
        .or_else(|| {
            app.state::<StreamSessions>()
                .get(owner, id)
                .map(|session| Arc::clone(&session.output_flow))
        })
        .or_else(|| app.state::<SshSessions>().output_flow(owner, id))
}

fn renderer_session(window: &WebviewWindow, id: &str) -> Option<Arc<OutputFlow>> {
    for_session(window.app_handle(), window.label(), id)
}

fn lease_session(window: &WebviewWindow, id: &str) -> Option<Arc<OutputFlow>> {
    renderer_session(window, id).or_else(|| {
        window
            .state::<crate::terminal_popup::TerminalPopups>()
            .attach_flow(window.label(), id)
    })
}

#[tauri::command]
pub fn flow_local(window: WebviewWindow, session_id: &str, paused: bool) {
    if let Some(flow) = renderer_session(&window, session_id) {
        flow.pause(window.label(), paused);
    }
}

#[tauri::command]
pub fn ack_local(window: WebviewWindow, session_id: &str, units: usize) {
    if let Some(flow) = renderer_session(&window, session_id) {
        flow.ack(window.label(), units);
    }
}

#[tauri::command]
pub async fn pause_terminal_and_wait(
    window: WebviewWindow,
    session_id: String,
    paused: bool,
) -> Value {
    let Some(flow) = renderer_session(&window, &session_id) else {
        return failure("Missing terminal session");
    };
    flow.pause(window.label(), paused);
    if paused {
        flow.drain(window.label(), &session_id, None).await
    } else {
        json!({ "success": true })
    }
}

#[tauri::command]
pub fn acquire_terminal_pause(window: WebviewWindow, session_id: &str) -> Value {
    lease_session(&window, session_id).map_or_else(
        || failure("Missing terminal session"),
        |flow| flow.acquire(window.label()),
    )
}

#[tauri::command]
pub async fn wait_terminal_pause(
    window: WebviewWindow,
    session_id: String,
    lease_id: String,
) -> Value {
    let Some(flow) = lease_session(&window, &session_id) else {
        return failure("Invalid terminal flow pause lease");
    };
    flow.drain(window.label(), &session_id, Some(lease_id))
        .await
}

#[tauri::command]
pub fn release_terminal_pause(
    window: WebviewWindow,
    session_id: &str,
    lease_id: &str,
    keep_paused: bool,
) -> Value {
    lease_session(&window, session_id)
        .or_else(|| {
            window
                .state::<crate::terminal_popup::TerminalPopups>()
                .home_flow(window.label(), session_id)
        })
        .map_or_else(
            || failure("Invalid terminal flow pause lease"),
            |flow| flow.release(window.label(), lease_id, keep_paused),
        )
}

#[tauri::command]
pub fn respond_terminal_drain(window: WebviewWindow, session_id: &str, request_id: &str) {
    if let Some(flow) = renderer_session(&window, session_id)
        && let Some(drain) = flow.state.lock().unwrap().drains.remove(request_id)
    {
        let _ = drain.done.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::ipc::InvokeResponseBody;

    fn recorder() -> (Channel<TerminalEvent>, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let channel = Channel::new(move |response| {
            let InvokeResponseBody::Json(value) = response else {
                panic!("Expected terminal JSON")
            };
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(&value).unwrap());
            Ok(())
        });
        (channel, events)
    }

    #[test]
    fn closing_an_attached_renderer_replays_output_without_duplicate_log_bytes() {
        let (home, home_events) = recorder();
        let (popup, popup_events) = recorder();
        let flow = OutputFlow::new("home", home, "start_local");
        let home_lease = flow.acquire("home")["leaseId"].as_str().unwrap().to_owned();
        let popup_lease = flow.acquire("popup")["leaseId"]
            .as_str()
            .unwrap()
            .to_owned();
        flow.rebind("popup", popup, true).unwrap();
        assert!(flow.owned_by("popup"));
        assert!(!flow.accepts("home"));
        assert_eq!(flow.release("home", &popup_lease, false)["success"], false);
        assert_eq!(flow.release("popup", &popup_lease, false)["success"], true);
        assert!(flow.readable(), "the home lease must not block the popup");
        flow.send_blocking("终端😀".into()).unwrap();
        assert_eq!(flow.replay(), "终端😀");
        flow.restore("popup", true, None).unwrap();
        assert!(
            !flow.readable(),
            "the original home lease resumes with the home renderer"
        );
        assert_eq!(flow.release("home", &home_lease, false)["success"], true);
        assert!(flow.readable());
        assert!(flow.owned_by("home"));
        assert_eq!(
            *popup_events.lock().unwrap(),
            [json!({"kind":"output", "data":"终端😀"})]
        );
        assert_eq!(
            *home_events.lock().unwrap(),
            [
                json!({"kind":"logOutput", "data":"终端😀"}),
                json!({"kind":"replay", "data":"终端😀"}),
            ]
        );
    }

    #[test]
    fn an_unavailable_home_replays_on_a_new_channel_before_delivering_exit() {
        let home = Channel::new(|response| {
            let InvokeResponseBody::Json(value) = response else {
                panic!("Expected terminal JSON")
            };
            let event: Value = serde_json::from_str(&value).unwrap();
            if event["kind"] == "replay" {
                return Err(tauri::Error::WebviewNotFound);
            }
            Ok(())
        });
        let (popup, _) = recorder();
        let flow = OutputFlow::new("home", home, "start_local");
        let lease = flow.acquire("popup")["leaseId"]
            .as_str()
            .unwrap()
            .to_owned();
        flow.rebind("popup", popup, true).unwrap();
        assert_eq!(flow.release("popup", &lease, false)["success"], true);
        flow.send_blocking("刚断开😀".into()).unwrap();

        assert!(flow.restore("popup", true, None).is_err());
        assert!(!flow.readable());
        assert!(flow.owned_by("home"));
        assert!(!flow.owned_by("popup"));
        assert!(flow.restore("popup", true, None).is_err());
        assert_eq!(flow.replay(), "刚断开😀");

        flow.finish_local_output();
        flow.send_blocking("结束".into()).unwrap();
        flow.close();
        flow.event(TerminalEvent::Exit {
            session_id: "session".into(),
            exit_code: Some(0),
            reason: "exited",
        })
        .unwrap();
        let (recovered, recovered_events) = recorder();
        flow.restore("popup", true, Some(recovered)).unwrap();
        assert!(flow.replay().is_empty());
        assert_eq!(
            *recovered_events.lock().unwrap(),
            [
                json!({"kind":"replay","data":"刚断开😀结束"}),
                json!({"kind":"exit","sessionId":"session","exitCode":0,"reason":"exited"}),
            ]
        );
    }

    #[test]
    fn reattaching_before_recovery_keeps_output_from_the_earlier_popup() {
        let home = Channel::new(|_| Err(tauri::Error::WebviewNotFound));
        let (old, _) = recorder();
        let flow = OutputFlow::new("home", home, "start_local");
        let lease = flow.acquire("old")["leaseId"].as_str().unwrap().to_owned();
        flow.rebind("old", old, true).unwrap();
        assert_eq!(flow.release("old", &lease, false)["success"], true);
        flow.send_blocking("earlier".into()).unwrap();
        assert!(flow.restore("old", true, None).is_err());

        let (new, new_events) = recorder();
        let lease = flow.acquire("new")["leaseId"].as_str().unwrap().to_owned();
        flow.rebind("new", new, true).unwrap();
        let (stale_home, stale_events) = recorder();
        flow.restore("old", true, Some(stale_home)).unwrap();
        assert!(flow.attached_to("new"));
        assert!(stale_events.lock().unwrap().is_empty());
        assert_eq!(flow.release("new", &lease, false)["success"], true);
        flow.send_blocking(" and current".into()).unwrap();
        assert_eq!(
            *new_events.lock().unwrap(),
            [json!({"kind":"output","data":" and current"})]
        );
        assert!(flow.restore("new", true, None).is_err());
        let (recovered, recovered_events) = recorder();
        flow.restore("new", true, Some(recovered)).unwrap();
        assert_eq!(
            *recovered_events.lock().unwrap(),
            [json!({"kind":"replay","data":"earlier and current"})]
        );
        assert!(flow.readable());
    }
}
