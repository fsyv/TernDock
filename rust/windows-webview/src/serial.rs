use std::os::windows::io::AsRawHandle;

use windows::Win32::{
    Devices::Communication::{
        DCB, DCB_PARITY, GetCommState, MARKPARITY, ONE5STOPBITS, SPACEPARITY, SetCommState,
    },
    Foundation::HANDLE,
};
use windows::core::Result;

struct ExtendedFormat {
    one_and_half_stop_bits: bool,
    parity: Option<DCB_PARITY>,
}

impl ExtendedFormat {
    fn from_options(stop_bits: Option<f64>, parity: Option<&str>) -> Self {
        Self {
            one_and_half_stop_bits: stop_bits == Some(1.5),
            parity: match parity {
                Some("mark") => Some(MARKPARITY),
                Some("space") => Some(SPACEPARITY),
                _ => None,
            },
        }
    }

    fn apply(&self, state: &mut DCB) {
        if self.one_and_half_stop_bits {
            state.StopBits = ONE5STOPBITS;
        }
        if let Some(parity) = self.parity {
            state.Parity = parity;
        }
    }
}

/// Configures additional Windows serial formats on a port already opened by the Rust driver.
pub fn set_extended_format(
    port: &impl AsRawHandle,
    stop_bits: Option<f64>,
    parity: Option<&str>,
) -> Result<()> {
    let format = ExtendedFormat::from_options(stop_bits, parity);
    if !format.one_and_half_stop_bits && format.parity.is_none() {
        return Ok(());
    }
    let handle = HANDLE(port.as_raw_handle());
    let mut state = DCB {
        DCBlength: size_of::<DCB>() as u32,
        ..DCB::default()
    };
    // SAFETY: The caller keeps the serial port and its handle alive throughout both calls.
    unsafe { GetCommState(handle, &mut state)? };
    format.apply(&mut state);
    // SAFETY: `state` was initialized by the driver and only its format fields were modified.
    unsafe { SetCommState(handle, &state) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Devices::Communication::{EVENPARITY, ONESTOPBIT};

    #[test]
    fn extends_only_the_requested_fields_of_the_driver_configuration() {
        let base = DCB {
            BaudRate: 19_200,
            ByteSize: 5,
            Parity: EVENPARITY,
            StopBits: ONESTOPBIT,
            _bitfield: 0b1111,
            XonLim: 31,
            XoffLim: 47,
            ..DCB::default()
        };
        for (bits, parity, expected_bits, expected_parity) in [
            (Some(1.5), Some("mark"), ONE5STOPBITS, MARKPARITY),
            (Some(1.0), Some("space"), ONESTOPBIT, SPACEPARITY),
            (Some(1.5), Some("even"), ONE5STOPBITS, EVENPARITY),
            (None, None, ONESTOPBIT, EVENPARITY),
        ] {
            let mut state = base;
            ExtendedFormat::from_options(bits, parity).apply(&mut state);
            assert_eq!(
                state,
                DCB {
                    StopBits: expected_bits,
                    Parity: expected_parity,
                    ..base
                }
            );
        }
    }
}
