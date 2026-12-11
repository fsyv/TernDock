const PREFIX: &[u8] = b"**\x18B";
const LENGTH: usize = 18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Download,
    Upload,
}

#[derive(Default)]
pub(super) struct Detector {
    saved: Vec<u8>,
}

impl Detector {
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        terminal: &mut Vec<u8>,
    ) -> Option<(Direction, Vec<u8>)> {
        if self.saved.is_empty() && !bytes.contains(&b'*') {
            terminal.extend_from_slice(bytes);
            return None;
        }
        let mut input = std::mem::take(&mut self.saved);
        input.extend_from_slice(bytes);
        let mut start = 0;
        for (offset, _) in input
            .windows(PREFIX.len())
            .enumerate()
            .filter(|(_, window)| *window == PREFIX)
        {
            let suffix = &input[offset..];
            if suffix.len() < LENGTH {
                terminal.extend_from_slice(&input[..offset]);
                self.saved.extend_from_slice(suffix);
                return None;
            }
            if let Some(direction) = header(suffix) {
                terminal.extend_from_slice(&input[..offset]);
                return Some((direction, suffix.to_vec()));
            }
            start = offset + 1;
        }
        let withheld = (1..PREFIX.len())
            .rev()
            .find(|&length| input[start..].ends_with(&PREFIX[..length]))
            .unwrap_or(0);
        let end = input.len() - withheld;
        terminal.extend_from_slice(&input[..end]);
        self.saved.extend_from_slice(&input[end..]);
        None
    }

    pub(super) fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.saved)
    }

    pub(super) fn pending_timeout(&self) -> Option<std::time::Duration> {
        (!self.saved.is_empty()).then(|| {
            let millis = if self.saved.iter().all(|byte| *byte == b'*') {
                16
            } else {
                1000
            };
            std::time::Duration::from_millis(millis)
        })
    }
}

fn header(bytes: &[u8]) -> Option<Direction> {
    let mut parsed = [0u8; 7];
    let (pairs, _) = bytes[PREFIX.len()..LENGTH].as_chunks::<2>();
    for (pair, byte) in pairs.iter().zip(&mut parsed) {
        let hex = |byte| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        *byte = (hex(pair[0])? << 4) | hex(pair[1])?;
    }
    if !matches!(parsed[0], 0 | 1) || !valid_crc(&parsed) {
        return None;
    }
    Some(if parsed[0] == 0 {
        Direction::Download
    } else {
        Direction::Upload
    })
}

fn valid_crc(frame: &[u8; 7]) -> bool {
    let mut crc = 0u16;
    for byte in &frame[..5] {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 == 0 { 0 } else { 0x1021 };
        }
    }
    crc.to_be_bytes() == frame[5..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_output_and_detects_fragmented_original_headers() {
        for (header, role) in [
            (b"**\x18B00000000000000".as_slice(), Direction::Download),
            (b"**\x18B0100000023be50".as_slice(), Direction::Upload),
        ] {
            for split in 0..header.len() {
                let mut scanner = Detector::default();
                let mut displayed = Vec::new();
                let before = [b"prompt> ", &header[..split]].concat();
                assert!(scanner.scan(&before, &mut displayed).is_none());
                let (found, start) = scanner.scan(&header[split..], &mut displayed).unwrap();
                assert_eq!(displayed, b"prompt> ");
                assert_eq!(found, role);
                assert_eq!(start, header);
            }
        }
        let mut scanner = Detector::default();
        let invalid = b"x**\x18B0100000023be51y";
        let mut displayed = Vec::new();
        assert!(scanner.scan(invalid, &mut displayed).is_none());
        assert_eq!(displayed, invalid);
    }
}
