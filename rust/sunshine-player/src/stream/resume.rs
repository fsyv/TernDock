//! A Windows unlock may replace the entire display layout and even restart
//! Sunshine. Treat the automatic selection as a lease on one live stream.
use super::*;
use deskferry_sunshine::{DisplayTopology, VIRTUAL_SECONDARY_ID};

#[derive(Clone, Default)]
pub(super) struct DisplayRecovery {
    pub(super) return_display: Option<String>,
    pub(super) temporary_virtual: bool,
    pub(super) single_virtual: bool,
    pub(super) resuming: bool,
}

impl DisplayRecovery {
    fn interrupt(&mut self, selected: &str, pinned: bool, target: &mut DisplayTarget) -> bool {
        if pinned || (!selected.is_empty() && selected != VIRTUAL_SECONDARY_ID) {
            self.single_virtual = false;
            self.resuming = false;
            return false;
        }
        self.resuming = true;
        self.single_virtual &= selected == VIRTUAL_SECONDARY_ID && *target == DisplayTarget::VirtualSecondary;
        self.temporary_virtual = false;
        self.return_display = None;
        *target = if selected == VIRTUAL_SECONDARY_ID {
            DisplayTarget::VirtualSecondary
        } else {
            DisplayTarget::Default
        };
        true
    }
}

impl Recovery {
    pub(crate) fn restoring_single_virtual(&self) -> bool {
        self.is_resuming() && self.display_state.single_virtual && !self.application
            && self.options.display == DisplayTarget::VirtualSecondary
    }

    pub(crate) fn resume_after_interruption(&mut self, profile: &Profile) -> bool {
        if !self.display_state.interrupt(
            &profile.display_id,
            self.fixed_display.is_some(),
            &mut self.options.display,
        ) {
            return false;
        }
        // Do not reuse a stale primary size or request the previous output by ID.
        self.displays.clear();
        true
    }

    pub(crate) fn is_resuming(&self) -> bool {
        self.display_state.resuming
            && self.fixed_display.is_none()
            && matches!(
                self.options.display,
                DisplayTarget::Default | DisplayTarget::VirtualSecondary
            )
    }

    pub(crate) fn confirm_recovery(&mut self) {
        self.display_state.resuming = false;
        self.virtual_requested = Arc::default();
    }
}

// A restarting server can temporarily report BUSY without a current game.
// Launch only on an explicitly free instance. Never replace another app.
pub(super) fn check_desktop(current: Option<u32>, state: &str, app: u32) -> Result<(), OpenError> {
    match current {
        Some(id) if id != app => Err(OpenError::Display(
            "主机正在运行其他应用，已停止自动恢复。".into(),
        )),
        Some(_) if state.ends_with("_SERVER_BUSY") => Ok(()),
        None if state.ends_with("_SERVER_FREE") => Ok(()),
        _ => Err(OpenError::Retry("主机正在恢复桌面会话。".into())),
    }
}

pub(super) fn may_create_virtual(layout: &DisplayTopology) -> bool {
    // A sole active VDD is already a usable default. Asking for another
    // ensure_secondary during sign-in can change which desktop is active.
    layout.can_use_virtual_without_physical_display() && layout.active_displays().next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Lines, Write};
    use std::process::{Child, ChildStdout, Command, Stdio};

    fn fixture(mode: &str) -> (Child, Lines<BufReader<ChildStdout>>, Recovery) {
        let mut peer = Command::new("node")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["../check-sunshine-recovery.mjs", mode])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(peer.stdout.take().unwrap()).lines();
        let (port, app, pairing): (u16, u32, Vec<u8>) =
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        let remote = Recovery::prepare(&format!("127.0.0.1:{port}"), app, false, &pairing).unwrap();
        (peer, lines, remote)
    }

    #[test]
    #[ignore = "requires Windows, Node and the local certificate fixture"]
    fn handoff_timeouts_never_launch_or_consume_a_virtual_display_request() {
        let (mut peer, _lines, mut remote) = fixture("--handoff-fixture");
        assert!(remote.resume_after_interruption(&Profile::default()));
        for path in ["serverinfo", "displays"] {
            let attempt = remote.open(
                &AtomicBool::new(false),
                None,
                OpenPolicy {
                    quick_probe: true,
                    early_virtual: true,
                    ..Default::default()
                },
            );
            assert!(
                matches!(attempt, Err(OpenError::ProbeTimeout(reason, _)) if reason.contains(path))
            );
            assert!(!remote.virtual_requested.load(Ordering::Acquire));
        }
        drop(peer.stdin.take());
        assert!(peer.wait().unwrap().success());
    }

    // Exercise the actual HTTPS client, selector and capture readback together.
    // No RTSP stream or real host credentials are required.
    #[test]
    #[ignore = "requires Windows, Node and the local certificate fixture"]
    fn unlock_reuses_then_recreates_only_the_requested_virtual_output() {
        let (mut peer, mut lines, mut remote) = fixture("--unlock-fixture");
        let profile = Profile {
            display_id: VIRTUAL_SECONDARY_ID.to_string(),
            width: 3840,
            height: 2160,
            ..Profile::default()
        };
        remote.options.width = profile.width;
        remote.options.height = profile.height;
        remote.options.fps = profile.fps;
        let stop = AtomicBool::new(false);
        for (change, expected) in [("", "vdd-a"), ("restart", "vdd-b"), ("other-app", "")] {
            if !change.is_empty() {
                writeln!(peer.stdin.as_mut().unwrap(), "{change}").unwrap();
                assert_eq!(lines.next().unwrap().unwrap(), "ok");
            }
            assert!(remote.resume_after_interruption(&profile));
            let opened = remote.open(&stop, None, OpenPolicy::default());
            if expected.is_empty() {
                assert!(matches!(opened, Err(OpenError::Display(_))));
                break;
            }
            let Ok((_, plan)) = opened else {
                panic!("could not open {expected}");
            };
            let Ok(display) = plan.verify(&remote.client, &stop, &stop) else {
                panic!("could not confirm {expected}");
            };
            remote.display_verified(display);
            assert!(remote.displays.iter().any(|d| d.id == expected));
            assert_eq!(remote.display_state.return_display.as_deref(), Some("main"));
            remote.confirm_recovery();
        }
        drop(peer.stdin.take());
        assert!(peer.wait().unwrap().success());
    }

    #[test]
    fn disconnect_forgets_temporary_outputs_and_stale_primary_before_the_first_retry() {
        for mut target in [
            DisplayTarget::VirtualSecondary,
            DisplayTarget::Named("previous-primary".into()),
            DisplayTarget::Default,
        ] {
            let mut state = DisplayRecovery {
                temporary_virtual: true,
                single_virtual: true,
                return_display: Some("previous-primary".into()),
                resuming: false,
            };
            assert!(state.interrupt("", false, &mut target));
            assert!(state.resuming);
            assert!(!state.temporary_virtual);
            assert!(!state.single_virtual);
            assert!(state.return_display.is_none());
            assert_eq!(target, DisplayTarget::Default);
        }
    }

    #[test]
    fn named_targets_and_service_pins_never_switch_to_an_automatic_resume() {
        for (selection, pinned, mut target) in [
            ("", true, DisplayTarget::Named("pinned".into())),
            ("DISPLAY2", false, DisplayTarget::Named("DISPLAY2".into())),
            (
                VIRTUAL_SECONDARY_ID,
                true,
                DisplayTarget::Named("pinned".into()),
            ),
        ] {
            let before = target.clone();
            let mut state = DisplayRecovery {
                resuming: true,
                return_display: Some("original".into()),
                ..Default::default()
            };
            assert!(!state.interrupt(selection, pinned, &mut target));
            assert!(!state.resuming);
            assert_eq!(state.return_display.as_deref(), Some("original"));
            assert_eq!(target, before);
        }
    }

    #[test]
    fn only_the_verified_solo_virtual_session_resumes_without_reordering_outputs() {
        for (selected, prior, expected) in [
            (VIRTUAL_SECONDARY_ID, DisplayTarget::VirtualSecondary, true),
            (VIRTUAL_SECONDARY_ID, DisplayTarget::Default, false),
            ("", DisplayTarget::VirtualSecondary, false),
            ("pinned", DisplayTarget::VirtualSecondary, false),
        ] {
            let mut state = DisplayRecovery { single_virtual: true, ..Default::default() };
            let mut target = prior;
            state.interrupt(selected, false, &mut target);
            assert_eq!(state.single_virtual, expected);
        }
    }

    #[test]
    fn explicit_virtual_destination_survives_a_restart_without_pinning_the_old_primary() {
        let mut state = DisplayRecovery {
            return_display: Some("old".into()),
            ..Default::default()
        };
        let mut target = DisplayTarget::VirtualSecondary;
        assert!(state.interrupt(VIRTUAL_SECONDARY_ID, false, &mut target));
        assert!(state.resuming);
        assert!(state.return_display.is_none());
        assert_eq!(target, DisplayTarget::VirtualSecondary);
    }

    #[test]
    fn restart_waits_for_a_definite_desktop_or_free_service() {
        let busy = "SUNSHINE_SERVER_BUSY";
        let free = "SUNSHINE_SERVER_FREE";
        assert!(check_desktop(Some(7), busy, 7).is_ok());
        assert!(check_desktop(None, free, 7).is_ok());
        assert!(matches!(
            check_desktop(None, busy, 7),
            Err(OpenError::Retry(_))
        ));
        assert!(matches!(
            check_desktop(None, "", 7),
            Err(OpenError::Retry(_))
        ));
        assert!(matches!(
            check_desktop(Some(8), busy, 7),
            Err(OpenError::Display(_))
        ));
    }
}
