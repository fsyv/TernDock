use serde::Deserialize;

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Input {
    Pointer {
        x: u16,
        y: u16,
        buttons: u8,
    },
    Key {
        keysym: u32,
        down: bool,
    },
    QemuKey {
        keysym: u32,
        keycode: u32,
        down: bool,
    },
    Resize {
        width: u16,
        height: u16,
    },
    Clipboard {
        text: String,
    },
    Viewport {
        x: u16,
        y: u16,
        width: u16,
        height: u16,
    },
    Refresh {
        #[serde(default)]
        incremental: bool,
    },
    Pause {
        #[serde(default)]
        paused: bool,
    },
    SetEncodings {
        quality: String,
    },
    SetReadOnly {
        #[serde(default)]
        read_only: bool,
    },
    Xvp {
        action: String,
    },
}

impl Input {
    pub(super) fn binary(packet: &[u8]) -> Option<Self> {
        let (&opcode, data) = packet.split_first()?;
        let flag = |at| data.get(at).is_some_and(|value| *value != 0);
        let u16_at = |at| Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?));
        let u32_at = |at| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
        let text = || String::from_utf8_lossy(data);
        Some(match opcode {
            0x10 => Self::Pointer {
                x: u16_at(0)?,
                y: u16_at(2)?,
                buttons: *data.get(4)?,
            },
            0x11 if data.len() >= 5 => Self::Key {
                keysym: u32_at(0)?,
                down: flag(4),
            },
            0x12 if data.len() >= 9 => Self::QemuKey {
                keysym: u32_at(0)?,
                keycode: u32_at(4)?,
                down: flag(8),
            },
            0x13 => Self::Resize {
                width: u16_at(0)?,
                height: u16_at(2)?,
            },
            0x14 => Self::Clipboard {
                text: text().into_owned(),
            },
            0x15 => Self::Refresh {
                incremental: flag(0),
            },
            0x16 => Self::Pause { paused: flag(0) },
            0x17 => Self::SetEncodings {
                quality: text().trim().to_owned(),
            },
            0x18 => Self::SetReadOnly { read_only: flag(0) },
            0x1a if data.len() == 8 => Self::Viewport {
                x: u16_at(0)?,
                y: u16_at(2)?,
                width: u16_at(4)?,
                height: u16_at(6)?,
            },
            0x19 => Self::Xvp {
                action: text().trim().to_owned(),
            },
            _ => return None,
        })
    }
}
