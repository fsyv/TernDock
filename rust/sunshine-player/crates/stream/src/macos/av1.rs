//! VideoToolbox needs an av1C record even when a stream carries its sequence
//! header in-band. Only accept the low-overhead, Main 4:2:0 format negotiated
//! by the desktop player. See AV1 §5.5 and AV1-ISOBMFF §2.3.4.
pub(super) struct Config {
    pub width: u32,
    pub height: u32,
    pub record: Vec<u8>,
}

struct Bits<'a>(&'a [u8], usize);
impl Bits<'_> {
    fn read(&mut self, count: usize) -> Option<u32> {
        let mut word = 0;
        for _ in 0..count {
            let byte = *self.0.get(self.1 / 8)?;
            word = (word << 1) | u32::from((byte >> (7 - self.1 % 8)) & 1);
            self.1 += 1;
        }
        Some(word)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.read(1)? != 0)
    }
}

fn sequence(obu: &[u8], payload: &[u8]) -> Option<Config> {
    let mut b = Bits(payload, 0);
    if b.read(3)? != 0 {
        return None;
    } // Main
    b.flag()?; // still_picture
    let reduced = b.flag()?;
    let mut level = 0;
    let mut tier = 0;
    if reduced {
        level = b.read(5)?;
    } else {
        let mut delay_bits = 0;
        if b.flag()? {
            b.read(32)?;
            b.read(32)?;
            if b.flag()? {
                let mut zeros = 0;
                while !b.flag()? {
                    zeros += 1;
                    if zeros > 31 {
                        return None;
                    }
                }
                b.read(zeros)?;
            }
            if b.flag()? {
                delay_bits = b.read(5)? as usize + 1;
                b.read(32)?;
                b.read(10)?;
            }
        }
        let display_delay = b.flag()?;
        for i in 0..=b.read(5)? {
            b.read(12)?;
            let idx = b.read(5)?;
            let high = if idx > 7 { b.read(1)? } else { 0 };
            if i == 0 {
                (level, tier) = (idx, high);
            }
            if delay_bits > 0 && b.flag()? {
                b.read(delay_bits)?;
                b.read(delay_bits)?;
                b.flag()?;
            }
            if display_delay && b.flag()? {
                b.read(4)?;
            }
        }
    }
    let wb = b.read(4)? as usize + 1;
    let hb = b.read(4)? as usize + 1;
    let width = b.read(wb)? + 1;
    let height = b.read(hb)? + 1;
    if width > 8192 || height > 8192 || width * height > 33_554_432 {
        return None;
    }
    if !reduced && b.flag()? {
        b.read(7)?;
    }
    b.read(3)?;
    if !reduced {
        b.read(4)?;
        let order_hint = b.flag()?;
        if order_hint {
            b.read(2)?;
        }
        let screen_tools = b.flag()? || b.flag()?;
        if screen_tools && !b.flag()? {
            b.flag()?;
        }
        if order_hint {
            b.read(3)?;
        }
    }
    b.read(3)?;
    let high_bits = b.read(1)?;
    if b.flag()? {
        return None;
    } // monochrome
    if b.flag()? && b.read(24)? == 0x010d00 {
        return None;
    } // RGB
    b.flag()?; // color_range
    let chroma_pos = b.read(2)?;
    b.read(2)?; // separate_uv_delta_q, film_grain_params_present
    let mut record = vec![
        0x81,
        level as u8,
        ((tier << 7) | (high_bits << 6) | 0x0c | chroma_pos) as u8,
        0,
    ];
    record.extend_from_slice(obu);
    Some(Config {
        width,
        height,
        record,
    })
}

// A delta frame reuses the decoder. A random access point must be self-contained.
pub(super) fn parse(mut bytes: &[u8], key: bool) -> Option<Option<Config>> {
    if bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    let mut config = None;
    let mut picture = false;
    while let Some(&head) = bytes.first() {
        let start = bytes;
        if head & 0x83 != 2 {
            return None;
        }
        bytes = bytes.get(1 + usize::from(head & 4 != 0)..)?;
        let mut length = 0u64;
        for shift in (0..56).step_by(7) {
            let (&part, tail) = bytes.split_first()?;
            bytes = tail;
            length |= u64::from(part & 127) << shift;
            if part < 128 {
                break;
            }
            if shift == 49 {
                return None;
            }
        }
        let (payload, rest) = bytes.split_at_checked(usize::try_from(length).ok()?)?;
        match (head >> 3) & 15 {
            1 => {
                if picture || config.is_some() || length > 65535 {
                    return None;
                }
                config = Some(sequence(&start[..start.len() - rest.len()], payload)?);
            }
            3 | 6 if length > 0 => picture = true,
            3 | 6 => return None,
            _ => {}
        }
        bytes = rest;
    }
    (picture && (!key || config.is_some())).then_some(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn main_sequence_with_temporal_delimiter() {
        // SVT-AV1 320x240 sequence followed by a bounded frame OBU.
        let unit = [
            0x12, 0, 0x0a, 11, 2, 0, 0, 5, 0x21, 0xe7, 0xfd, 0xe2, 0x57, 0xc8, 2, 0x32, 1, 0,
        ];
        let config = parse(&unit, true).unwrap().unwrap();
        assert_eq!((config.width, config.height), (320, 240));
        assert_eq!(&config.record[4..], &unit[2..15]);
        assert_eq!(config.record[0], 0x81);
        for i in 0..unit.len() {
            assert!(parse(&unit[..i], true).is_none());
        }
    }

    #[test]
    fn av1_rejects_bad_lengths_and_incomplete_join_points() {
        for bad in [
            &[0x32, 0x80][..],
            &[0x32, 2, 1],
            &[0x30, 1, 2],
            &[0x0a, 1, 0],
            &[0x12, 0],
            &[0x32, 0],
            &[0x32, 255, 255, 255, 255, 255, 255, 255, 255, 0],
        ] {
            assert!(parse(bad, false).is_none());
        }
        let delta = [0x12, 0, 0x32, 1, 0x80];
        assert!(parse(&delta, true).is_none());
        assert!(matches!(parse(&delta, false), Some(None)));
    }
}
