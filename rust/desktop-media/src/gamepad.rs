//! XInput polling and motor ownership for the focused stream window.

use std::{
    io,
    time::{Duration, Instant},
};

use crate::{GAMEPAD_SLOTS as SLOTS, GamepadSink, GamepadState, Rumble};
use windows_sys::Win32::{
    Foundation::{ERROR_DEVICE_NOT_CONNECTED, ERROR_SUCCESS},
    UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE, XINPUT_GAMEPAD_RIGHT_SHOULDER,
        XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_RIGHT_THUMB_DEADZONE, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_TRIGGER_THRESHOLD, XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE,
        XINPUT_VIBRATION, XInputGetState, XInputSetState,
    },
};

const UNCONNECTED_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STANDARD_BUTTONS: u16 = XINPUT_GAMEPAD_DPAD_UP
    | XINPUT_GAMEPAD_DPAD_DOWN
    | XINPUT_GAMEPAD_DPAD_LEFT
    | XINPUT_GAMEPAD_DPAD_RIGHT
    | XINPUT_GAMEPAD_START
    | XINPUT_GAMEPAD_BACK
    | XINPUT_GAMEPAD_LEFT_THUMB
    | XINPUT_GAMEPAD_RIGHT_THUMB
    | XINPUT_GAMEPAD_LEFT_SHOULDER
    | XINPUT_GAMEPAD_RIGHT_SHOULDER
    | XINPUT_GAMEPAD_A
    | XINPUT_GAMEPAD_B
    | XINPUT_GAMEPAD_X
    | XINPUT_GAMEPAD_Y;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GamepadChange {
    pub slot: u8,
    pub state: Option<GamepadState>,
}

#[derive(Default)]
pub struct Gamepads {
    sampled: [Option<GamepadState>; SLOTS],
    acknowledged: [Option<GamepadState>; SLOTS],
    last_probe: [Option<Instant>; SLOTS],
    motors_active: [bool; SLOTS],
    accepts_rumble: bool,
}

impl Gamepads {
    /// Poll the four XInput slots for the focused session. Unacknowledged
    /// changes are retried on the next poll.
    pub fn poll(&mut self) -> impl Iterator<Item = GamepadChange> + use<> {
        self.accepts_rumble = true;
        let now = Instant::now();
        let changes: [Option<GamepadChange>; SLOTS] = std::array::from_fn(|slot| {
            let should_probe = self.sampled[slot].is_some()
                || self.last_probe[slot]
                    .is_none_or(|last| now.duration_since(last) >= UNCONNECTED_POLL_INTERVAL);
            if should_probe {
                self.last_probe[slot] = Some(now);
                self.sampled[slot] = read_slot(slot);
                if self.sampled[slot].is_none() && self.motors_active[slot] {
                    let _ = self.set_motors(slot, 0, 0);
                }
            }
            let state = self.sampled[slot];
            (state != self.acknowledged[slot]).then_some(GamepadChange {
                slot: slot as u8,
                state,
            })
        });
        changes.into_iter().flatten()
    }

    pub fn acknowledge(&mut self, change: GamepadChange) {
        if let Some(slot) = self.acknowledged.get_mut(usize::from(change.slot)) {
            *slot = change.state;
        }
    }

    /// A held control still belongs to the user after its packet was sent.
    /// Apply XInput's radial dead zones only to arbitration, never to the stream.
    pub fn has_manual_input(&self) -> bool {
        let moved = |x: i16, y: i16, deadzone: u16| {
            i64::from(x).pow(2) + i64::from(y).pow(2) > i64::from(deadzone).pow(2)
        };
        self.sampled.iter().flatten().any(|pad| {
            pad.buttons != 0
                || u16::from(pad.left_trigger.max(pad.right_trigger))
                    > XINPUT_GAMEPAD_TRIGGER_THRESHOLD
                || moved(pad.left_x, pad.left_y, XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE)
                || moved(
                    pad.right_x,
                    pad.right_y,
                    XINPUT_GAMEPAD_RIGHT_THUMB_DEADZONE,
                )
        })
    }

    /// On focus loss, clear remote buttons and axes and stop local motors.
    /// A physically connected controller remains attached to the remote session.
    pub fn suspend<S: GamepadSink>(&mut self, stream: &mut S) -> Result<(), S::Error> {
        let _ = self.stop_motors();
        let changes: [Option<GamepadChange>; SLOTS] = std::array::from_fn(|slot| {
            let neutral = GamepadState::default();
            self.acknowledged[slot]
                .filter(|state| *state != neutral)
                .map(|_| GamepadChange {
                    slot: slot as u8,
                    state: Some(neutral),
                })
        });
        self.forward(stream, changes.into_iter().flatten())
    }

    pub fn rumble(&mut self, effect: Rumble) -> io::Result<()> {
        let slot = usize::from(effect.slot);
        if slot >= SLOTS || !self.accepts_rumble || self.acknowledged[slot].is_none() {
            return Ok(());
        }
        self.set_motors(slot, effect.low_frequency, effect.high_frequency)
    }

    /// Call when replacing or dropping the connected remote session.
    pub fn reset(&mut self) {
        let _ = self.stop_motors();
        self.sampled.fill(None);
        self.acknowledged.fill(None);
        self.last_probe.fill(None);
    }

    pub fn forward<S: GamepadSink>(
        &mut self,
        stream: &mut S,
        changes: impl IntoIterator<Item = GamepadChange>,
    ) -> Result<(), S::Error> {
        let mut first_error = None;
        for change in changes {
            match stream.send(change.slot, change.state) {
                Ok(()) => self.acknowledge(change),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn stop_motors(&mut self) -> io::Result<()> {
        self.accepts_rumble = false;
        let mut first_error = None;
        for slot in 0..SLOTS {
            if self.motors_active[slot]
                && let Err(error) = self.set_motors(slot, 0, 0)
            {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn set_motors(&mut self, slot: usize, low: u16, high: u16) -> io::Result<()> {
        let vibration = XINPUT_VIBRATION {
            wLeftMotorSpeed: low,
            wRightMotorSpeed: high,
        };
        match unsafe { XInputSetState(slot as u32, &vibration) } {
            ERROR_SUCCESS => {
                self.motors_active[slot] = low != 0 || high != 0;
                Ok(())
            }
            ERROR_DEVICE_NOT_CONNECTED => {
                self.motors_active[slot] = false;
                Ok(())
            }
            error => Err(io::Error::from_raw_os_error(error as i32)),
        }
    }
}

impl Drop for Gamepads {
    fn drop(&mut self) {
        let _ = self.stop_motors();
    }
}

fn read_slot(slot: usize) -> Option<GamepadState> {
    let mut state = XINPUT_STATE::default();
    let result = unsafe { XInputGetState(slot as u32, &mut state) };
    decode_state(result, state.Gamepad)
}

fn decode_state(result: u32, pad: XINPUT_GAMEPAD) -> Option<GamepadState> {
    (result == ERROR_SUCCESS).then_some(GamepadState {
        buttons: pad.wButtons & STANDARD_BUTTONS,
        left_trigger: pad.bLeftTrigger,
        right_trigger: pad.bRightTrigger,
        left_x: pad.sThumbLX,
        left_y: pad.sThumbLY,
        right_x: pad.sThumbRX,
        right_y: pad.sThumbRY,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_connected_controllers_and_drift_do_not_block_automation() {
        let mut pads = Gamepads::default();
        assert!(!pads.has_manual_input());
        pads.sampled[0] = Some(GamepadState::default());
        pads.sampled[3] = Some(GamepadState {
            left_x: -(XINPUT_GAMEPAD_LEFT_THUMB_DEADZONE as i16),
            right_y: XINPUT_GAMEPAD_RIGHT_THUMB_DEADZONE as i16,
            left_trigger: XINPUT_GAMEPAD_TRIGGER_THRESHOLD as u8,
            right_trigger: XINPUT_GAMEPAD_TRIGGER_THRESHOLD as u8,
            ..Default::default()
        });
        assert!(!pads.has_manual_input());
    }

    #[test]
    fn held_buttons_triggers_and_radial_stick_motion_preempt_until_released() {
        let mut pads = Gamepads::default();
        for state in [
            GamepadState {
                buttons: XINPUT_GAMEPAD_A,
                ..Default::default()
            },
            GamepadState {
                left_trigger: XINPUT_GAMEPAD_TRIGGER_THRESHOLD as u8 + 1,
                ..Default::default()
            },
            GamepadState {
                right_trigger: u8::MAX,
                ..Default::default()
            },
            GamepadState {
                left_x: 6000,
                left_y: -6000,
                ..Default::default()
            },
            GamepadState {
                right_y: -(XINPUT_GAMEPAD_RIGHT_THUMB_DEADZONE as i16) - 1,
                ..Default::default()
            },
            GamepadState {
                right_x: i16::MIN,
                right_y: i16::MIN,
                ..Default::default()
            },
        ] {
            pads.sampled[2] = Some(state);
            pads.acknowledged[2] = Some(state);
            assert!(pads.has_manual_input());
            pads.sampled[2] = None;
            assert!(!pads.has_manual_input());
        }
    }

    fn raw() -> XINPUT_GAMEPAD {
        XINPUT_GAMEPAD {
            wButtons: u16::MAX,
            bLeftTrigger: u8::MAX,
            bRightTrigger: 9,
            sThumbLX: i16::MIN,
            sThumbLY: i16::MAX,
            sThumbRX: -2468,
            sThumbRY: 1024,
        }
    }

    #[test]
    fn preserves_axis_and_trigger_ranges_and_masks_reserved_buttons() {
        let state = decode_state(ERROR_SUCCESS, raw()).unwrap();
        assert_eq!(
            state,
            GamepadState {
                buttons: 0xf3ff,
                left_trigger: u8::MAX,
                right_trigger: 9,
                left_x: i16::MIN,
                left_y: i16::MAX,
                right_x: -2468,
                right_y: 1024,
            },
        );
    }

    #[test]
    fn disconnected_controller_does_not_reuse_nonzero_state() {
        assert_eq!(decode_state(ERROR_DEVICE_NOT_CONNECTED, raw()), None);
    }

    #[test]
    fn focus_loss_neutralizes_each_active_slot_and_retries_only_failed_releases() {
        #[derive(Default)]
        struct Peer(Vec<(u8, Option<GamepadState>)>);
        impl GamepadSink for Peer {
            type Error = u8;
            fn send(&mut self, slot: u8, state: Option<GamepadState>) -> Result<(), u8> {
                self.0.push((slot, state));
                if self.0.len() == 1 { Err(slot) } else { Ok(()) }
            }
        }

        let mut pads = Gamepads::default();
        let pressed = GamepadState {
            buttons: XINPUT_GAMEPAD_A,
            ..Default::default()
        };
        pads.acknowledged = [
            Some(pressed),
            None,
            Some(pressed),
            Some(GamepadState::default()),
        ];
        pads.accepts_rumble = true;
        let mut peer = Peer::default();
        assert_eq!(pads.suspend(&mut peer), Err(0));
        assert!(!pads.accepts_rumble);
        pads.suspend(&mut peer).unwrap();
        pads.suspend(&mut peer).unwrap();
        let idle = Some(GamepadState::default());
        assert_eq!(peer.0, [(0, idle), (2, idle), (0, idle)]);
        pads.reset();
        assert_eq!(pads.acknowledged, [None; SLOTS]);
    }

    #[test]
    fn enumerates_native_xinput_slots() {
        let mut pads = Gamepads::default();
        let updates: Vec<_> = pads.poll().collect();
        for update in &updates {
            assert!(usize::from(update.slot) < SLOTS);
            assert!(update.state.is_some());
            pads.acknowledge(*update);
        }
        println!(
            "Windows XInput present_slots={:?}",
            updates.iter().map(|entry| entry.slot).collect::<Vec<_>>()
        );
    }
}
