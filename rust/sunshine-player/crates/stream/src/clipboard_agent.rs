use super::StreamError;

const HEADER_SIZE: usize = 10;
const WIRE_VERSION: u8 = 1;
const INCOMING_LIMIT: usize = 60_000;
pub const AGENT_CLIPBOARD_OUTGOING_LIMIT: usize = 32_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum AgentClipboardKind {
    Text = 1,
    Png = 2,
    BlobReference = 3,
}

/// Foundation Sunshine clipboard agent v1. The same nonzero token links
/// multiple representations of an item, such as its plain text and PNG.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentClipboard<'a> {
    pub kind: AgentClipboardKind,
    pub token: u32,
    pub bytes: &'a [u8],
}

impl<'a> AgentClipboard<'a> {
    pub fn decode(frame: &'a [u8]) -> Result<Self, StreamError> {
        let [version, kind, t0, t1, t2, t3, s0, s1, s2, s3, bytes @ ..] = frame else {
            return Err(StreamError::Invalid("clipboard agent header"));
        };
        if *version != WIRE_VERSION {
            return Err(StreamError::Invalid("clipboard agent version"));
        }
        let kind = match kind {
            1 => AgentClipboardKind::Text,
            2 => AgentClipboardKind::Png,
            3 => AgentClipboardKind::BlobReference,
            _ => return Err(StreamError::Invalid("clipboard agent kind")),
        };
        let length = u32::from_le_bytes([*s0, *s1, *s2, *s3]) as usize;
        if length > INCOMING_LIMIT || bytes.len() != length {
            return Err(StreamError::Invalid("clipboard agent payload length"));
        }
        Ok(Self {
            kind,
            token: u32::from_le_bytes([*t0, *t1, *t2, *t3]),
            bytes,
        })
    }

    /// Large items use the Foundation Sunshine clipboard-blob HTTPS endpoint
    /// and send a BlobReference here once the server has accepted the upload.
    pub fn encode(&self) -> Result<Vec<u8>, StreamError> {
        if self.bytes.len() > AGENT_CLIPBOARD_OUTGOING_LIMIT {
            return Err(StreamError::Invalid(
                "clipboard agent inline payload length",
            ));
        }
        let mut frame = Vec::with_capacity(HEADER_SIZE + self.bytes.len());
        frame.extend([WIRE_VERSION, self.kind as u8]);
        frame.extend(self.token.to_le_bytes());
        frame.extend((self.bytes.len() as u32).to_le_bytes());
        frame.extend_from_slice(self.bytes);
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_foundation_clipboard_agent_header_and_utf8() {
        let packet = AgentClipboard {
            kind: AgentClipboardKind::Text,
            token: 0x40302010,
            bytes: "屏渡".as_bytes(),
        };
        let encoded = packet.encode().unwrap();
        assert_eq!(&encoded[..HEADER_SIZE], &[1, 1, 16, 32, 48, 64, 6, 0, 0, 0]);
        assert_eq!(AgentClipboard::decode(&encoded), Ok(packet));
    }

    #[test]
    fn rejects_truncated_and_oversized_inline_items() {
        let frame = AgentClipboard {
            kind: AgentClipboardKind::Png,
            token: 0,
            bytes: &[0; AGENT_CLIPBOARD_OUTGOING_LIMIT + 1],
        };
        assert!(frame.encode().is_err());
        assert!(AgentClipboard::decode(&[1, 2, 0, 0, 0, 0, 5, 0, 0, 0, 8]).is_err());
    }
}
