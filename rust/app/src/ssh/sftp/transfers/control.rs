use std::sync::Arc;

use tauri::{Emitter, Manager, WebviewWindow};
use tokio::sync::watch;

use super::{TRANSFER_EVENT, TransferError, TransferKey, Transfers, failed};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum ResumeStage {
    #[default]
    Direct,
    Download,
    Upload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Running,
    Pausing,
    Paused,
    Resuming,
    Committing,
    Cancelled,
    Suspended,
    Finished,
}

impl Phase {
    pub(super) fn stopped(self) -> bool {
        matches!(self, Self::Cancelled | Self::Suspended | Self::Finished)
    }
}

#[derive(Clone)]
pub(super) struct State {
    pub(super) phase: Phase,
    pub(super) epoch: u64,
    pub(super) checkpoint: u64,
    pub(super) fingerprint: Option<String>,
    pub(super) reason: Option<String>,
    pub(super) stage: ResumeStage,
    pub(super) downloaded: u64,
    pub(super) uploaded: u64,
    queued: bool,
}

impl State {
    pub(super) fn add_checkpoint(&self, payload: &mut Value) {
        payload["checkpointBytes"] = json!(self.checkpoint);
        payload["sourceFingerprint"] = json!(self.fingerprint);
        payload["resumeStage"] = json!(self.stage);
        if self.stage != ResumeStage::Direct {
            payload["downloadCheckpointBytes"] = json!(self.downloaded);
            payload["uploadCheckpointBytes"] = json!(self.uploaded);
        }
    }
}

pub(super) struct Control {
    resumable: bool,
    state: watch::Sender<State>,
}

impl Control {
    pub(super) fn new(resumable: bool, queued: bool, epoch: u64, checkpoint: u64) -> Self {
        let (state, _) = watch::channel(State {
            phase: Phase::Running,
            epoch,
            checkpoint,
            fingerprint: None,
            reason: None,
            stage: ResumeStage::Direct,
            downloaded: 0,
            uploaded: 0,
            queued,
        });
        Self { resumable, state }
    }

    pub(super) fn snapshot(&self) -> State {
        self.state.borrow().clone()
    }

    pub(super) fn may_admit(&self) -> bool {
        self.state.borrow().phase == Phase::Running
    }

    pub(super) fn admit(&self) {
        self.state.send_modify(|state| state.queued = false);
    }

    pub(super) fn stop(&self, window_closed: bool) {
        self.state.send_if_modified(|state| {
            if state.phase.stopped() || state.phase == Phase::Committing {
                return false;
            }
            state.phase = if window_closed && self.resumable {
                Phase::Suspended
            } else {
                Phase::Cancelled
            };
            true
        });
    }

    pub(super) async fn stopped(&self) -> TransferError {
        let mut state = self.state.subscribe();
        let phase = state
            .wait_for(|state| state.phase.stopped())
            .await
            .map(|state| state.phase);
        if matches!(phase, Ok(Phase::Suspended)) {
            TransferError::Suspended
        } else {
            TransferError::Cancelled
        }
    }

    pub(super) fn finish(&self) -> State {
        let result = self.snapshot();
        self.state
            .send_modify(|state| state.phase = Phase::Finished);
        result
    }

    pub(super) async fn wait_to_finish(&self) {
        let _ = self
            .state
            .subscribe()
            .wait_for(|state| state.phase == Phase::Finished)
            .await;
    }

    pub(super) fn try_commit(&self) -> bool {
        self.state.send_if_modified(|state| {
            if state.phase != Phase::Running {
                return false;
            }
            state.phase = Phase::Committing;
            true
        })
    }

    pub(super) fn checkpoint(&self, bytes: u64, fingerprint: Option<String>) {
        self.state.send_modify(|state| {
            state.checkpoint = bytes;
            match state.stage {
                ResumeStage::Direct => state.fingerprint = fingerprint,
                ResumeStage::Download => {
                    state.downloaded = bytes;
                    state.fingerprint = fingerprint;
                }
                ResumeStage::Upload => state.uploaded = bytes,
            }
        });
    }

    pub(super) fn relay_stage(
        &self,
        stage: ResumeStage,
        downloaded: u64,
        uploaded: u64,
        fingerprint: Option<String>,
    ) {
        self.state.send_modify(|state| {
            state.stage = stage;
            state.downloaded = downloaded;
            state.uploaded = uploaded;
            state.checkpoint = if stage == ResumeStage::Upload {
                uploaded
            } else {
                downloaded
            };
            state.fingerprint = fingerprint;
        });
    }

    pub(super) fn acknowledge_pause(&self, epoch: u64) {
        self.state.send_if_modified(|state| {
            if state.phase != Phase::Pausing || state.epoch != epoch {
                return false;
            }
            state.phase = Phase::Paused;
            true
        });
    }

    pub(super) fn acknowledge_resume(&self, epoch: u64, verification: Result<(), String>) {
        self.state.send_if_modified(|state| {
            if state.phase != Phase::Resuming || state.epoch != epoch {
                return false;
            }
            match verification {
                Ok(()) => state.phase = Phase::Running,
                Err(reason) => {
                    state.reason = Some(reason);
                    state.phase = Phase::Paused;
                }
            }
            true
        });
    }

    pub(super) async fn phase_after(
        &self,
        epoch: u64,
        phase: Phase,
    ) -> Result<State, TransferError> {
        let mut state = self.state.subscribe();
        state
            .wait_for(|state| state.epoch != epoch || state.phase != phase)
            .await
            .map(|state| state.clone())
            .map_err(failed)
    }

    pub(super) fn request_pause(&self) -> State {
        self.state.send_modify(|state| match state.phase {
            Phase::Running | Phase::Resuming => {
                state.epoch = state.epoch.saturating_add(1);
                state.reason = None;
                state.phase = if state.queued {
                    Phase::Paused
                } else {
                    Phase::Pausing
                };
            }
            _ => {}
        });
        self.snapshot()
    }

    pub(super) fn request_resume(&self) -> State {
        self.state.send_modify(|state| match state.phase {
            Phase::Pausing | Phase::Paused => {
                state.epoch = state.epoch.saturating_add(1);
                state.reason = None;
                state.phase = if state.queued || state.phase == Phase::Pausing {
                    Phase::Running
                } else {
                    Phase::Resuming
                };
            }
            _ => {}
        });
        self.snapshot()
    }
}

fn find(window: &WebviewWindow, id: &str) -> Option<Arc<Control>> {
    let transfers = window.state::<Transfers>();
    let key: TransferKey = (window.label().into(), id.into());
    transfers
        .0
        .lock()
        .unwrap()
        .active
        .get(&key)
        .filter(|entry| entry.pausable)
        .map(|entry| entry.control.clone())
}

fn unavailable() -> Value {
    json!({ "success": false, "reason": "Transfer is no longer active" })
}

fn lifecycle(window: &WebviewWindow, id: &str, kind: &str, snapshot: &State) {
    let mut payload = json!({
            "transferId": id,
            "type": kind,
            "lifecycleEpoch": snapshot.epoch,
            "lifecycleState": match kind {
                "pausing" => "pausing",
                "paused" => "paused",
                _ if snapshot.queued => "queued",
                _ => "transferring",
            },
    });
    snapshot.add_checkpoint(&mut payload);
    let _ = window.emit(TRANSFER_EVENT, payload);
}

#[tauri::command]
pub async fn pause_transfer(window: WebviewWindow, transfer_id: String) -> Value {
    let Some(control) = find(&window, &transfer_id) else {
        return unavailable();
    };
    let initial = control.request_pause();
    let result = if initial.phase == Phase::Pausing {
        lifecycle(&window, &transfer_id, "pausing", &initial);
        match control.phase_after(initial.epoch, Phase::Pausing).await {
            Ok(result) => result,
            Err(_) => return unavailable(),
        }
    } else {
        initial.clone()
    };
    if result.phase.stopped() || result.phase == Phase::Committing {
        return unavailable();
    }
    if result.phase != Phase::Paused || result.epoch != initial.epoch {
        return json!({ "success": false, "superseded": true, "supersededBy": "resume" });
    }
    lifecycle(&window, &transfer_id, "paused", &result);
    let mut reply = json!({"success": true, "lifecycleEpoch": result.epoch});
    result.add_checkpoint(&mut reply);
    reply
}

#[tauri::command]
pub async fn resume_transfer(window: WebviewWindow, transfer_id: String) -> Value {
    let Some(control) = find(&window, &transfer_id) else {
        return unavailable();
    };
    let initial = control.request_resume();
    if initial.phase == Phase::Running && initial.queued {
        window.state::<Transfers>().0.lock().unwrap().pump();
    }
    let result = if initial.phase == Phase::Resuming {
        match control.phase_after(initial.epoch, Phase::Resuming).await {
            Ok(result) => result,
            Err(_) => return unavailable(),
        }
    } else {
        initial.clone()
    };
    if result.phase.stopped() || result.phase == Phase::Committing {
        return unavailable();
    }
    if result.epoch != initial.epoch {
        return json!({ "success": false, "superseded": true, "supersededBy": "pause" });
    }
    if let Some(reason) = result.reason {
        return json!({ "success": false, "reason": reason });
    }
    lifecycle(&window, &transfer_id, "resumed", &result);
    json!({ "success": true, "lifecycleEpoch": result.epoch })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_pause_blocks_admission_and_cancel_supersedes_resume() {
        let control = Control::new(true, true, 4, 8192);
        let paused = control.request_pause();
        assert_eq!(paused.phase, Phase::Paused);
        assert_eq!((paused.epoch, paused.checkpoint), (5, 8192));
        assert!(!control.may_admit());
        assert_eq!(control.request_resume().epoch, 6);
        assert!(control.may_admit());
        control.admit();
        let pending = control.request_pause();
        assert_eq!(pending.phase, Phase::Pausing);
        control.acknowledge_pause(pending.epoch);
        let resuming = control.request_resume();
        assert_eq!(resuming.phase, Phase::Resuming);
        control.stop(false);
        control.acknowledge_resume(resuming.epoch, Ok(()));
        assert_eq!(control.snapshot().phase, Phase::Cancelled);
        assert!(!control.try_commit());
    }
}
