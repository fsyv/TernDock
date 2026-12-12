use std::ffi::c_void;

use super::{Connection, StreamError, with_sink};

pub(crate) const SLOTS: usize = 4;

/// Standard XInput state. Axes preserve the full signed XInput range, including
/// positive upward Y. Triggers are unsigned values between 0 and 255.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GamepadState {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

/// Motor speeds persist until the host changes them or both are set to zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rumble {
    pub slot: u8,
    pub low_frequency: u16,
    pub high_frequency: u16,
}

/// Host request intended for clients with explicit trigger-motor support.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TriggerRumble {
    pub slot: u8,
    pub left: u16,
    pub right: u16,
}

impl Connection {
    /// Send a changed XInput state or disconnect the indicated slot with None.
    /// Slot numbers correspond to Windows XInput user indexes 0 through 3.
    pub fn send_gamepad(
        &mut self,
        slot: u8,
        state: Option<GamepadState>,
    ) -> Result<(), StreamError> {
        let index = usize::from(slot);
        if index >= SLOTS {
            return Err(StreamError::Invalid("gamepad slot"));
        }
        let previous = self.gamepads[index];
        if previous == state {
            return Ok(());
        }

        let active = active_mask(&self.gamepads);
        let bit = 1 << slot;
        let connected = state.is_some();
        let mask = if connected {
            active | bit
        } else {
            active & !bit
        };
        if previous.is_none() {
            self.command(|stream| unsafe { deskferry_stream_gamepad_arrival(stream, slot, mask) })?;
            // Announcement includes a neutral state. Remember it even if
            // queuing the following state fails and needs to be retried.
            self.gamepads[index] = Some(GamepadState::default());
            if self.gamepads[index] == state {
                return Ok(());
            }
        }

        let packet = state.unwrap_or_default();
        self.command(|stream| unsafe {
            deskferry_stream_gamepad_state(
                stream,
                slot,
                mask,
                packet.buttons,
                packet.left_trigger,
                packet.right_trigger,
                packet.left_x,
                packet.left_y,
                packet.right_x,
                packet.right_y,
            )
        })?;
        self.gamepads[index] = state;
        Ok(())
    }

    /// Clear this stream's remote controllers. The caller should clear any
    /// local XInput rumble it owns when switching focus or closing the session.
    pub fn release_gamepads(&mut self) -> Result<(), StreamError> {
        let mut result = Ok(());
        for slot in 0..SLOTS as u8 {
            if let Err(error) = self.send_gamepad(slot, None)
                && result.is_ok()
            {
                result = Err(error);
            }
        }
        result
    }
}

fn active_mask(slots: &[Option<GamepadState>; SLOTS]) -> u16 {
    slots.iter().enumerate().fold(0, |mask, (index, state)| {
        mask | (u16::from(state.is_some()) << index)
    })
}

pub(crate) extern "C" fn rumble(user: *mut c_void, slot: u16, low: u16, high: u16) {
    if usize::from(slot) < SLOTS {
        let effect = Rumble {
            slot: slot as u8,
            low_frequency: low,
            high_frequency: high,
        };
        with_sink(user, |sink| sink.rumble(effect));
    }
}

pub(crate) extern "C" fn rumble_triggers(user: *mut c_void, slot: u16, left: u16, right: u16) {
    if usize::from(slot) < SLOTS {
        let effect = TriggerRumble {
            slot: slot as u8,
            left,
            right,
        };
        with_sink(user, |sink| sink.rumble_triggers(effect));
    }
}

unsafe extern "C" {
    fn deskferry_stream_gamepad_arrival(stream: *mut c_void, slot: u8, mask: u16) -> i32;
    fn deskferry_stream_gamepad_state(
        stream: *mut c_void,
        slot: u8,
        mask: u16,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        left_x: i16,
        left_y: i16,
        right_x: i16,
        right_y: i16,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::Sink;

    #[derive(Default)]
    struct MotorRecorder(Mutex<Vec<Rumble>>);

    impl Sink for MotorRecorder {
        fn rumble(&self, effect: Rumble) {
            self.0.lock().unwrap().push(effect);
        }
    }

    #[test]
    fn preserves_sparse_xinput_slot_mask() {
        let mut slots = [
            None,
            Some(GamepadState::default()),
            None,
            Some(GamepadState::default()),
        ];
        assert_eq!(active_mask(&slots), 0b1010);
        slots[1] = None;
        assert_eq!(active_mask(&slots), 0b1000);
    }

    #[test]
    fn forwards_motor_strength_and_ignores_out_of_range_slots() {
        let recorder = Arc::new(MotorRecorder::default());
        let mut sink: Arc<dyn Sink> = recorder.clone();
        let user = std::ptr::from_mut(&mut sink).cast();
        rumble(user, 3, u16::MAX, 123);
        rumble(user, 3, 0, 0);
        rumble(user, 256, u16::MAX, u16::MAX);
        assert_eq!(
            *recorder.0.lock().unwrap(),
            [
                Rumble {
                    slot: 3,
                    low_frequency: u16::MAX,
                    high_frequency: 123
                },
                Rumble {
                    slot: 3,
                    low_frequency: 0,
                    high_frequency: 0
                },
            ],
        );
    }
}
