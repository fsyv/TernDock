// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{Error, PairedHost, Result};

/// Foundation Sunshine limits a stored clipboard item to 50 MiB.
pub const CLIPBOARD_BLOB_LIMIT: usize = 50 * 1024 * 1024;
const BLOB_PATH: &str = "/api/v1/clipboard/blob";
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardMime {
    Text,
    Png,
}

impl ClipboardMime {
    fn http_mime(self) -> &'static str {
        match self {
            Self::Text => "text/plain",
            Self::Png => "image/png",
        }
    }

    fn from_wire(mime: &str) -> Result<Self> {
        if mime == "image/png" {
            Ok(Self::Png)
        } else if mime.starts_with("text/") && mime.len() <= 128 && mime.is_ascii() {
            Ok(Self::Text)
        } else {
            Err(Error::Clipboard("主机提供了不支持的剪贴板格式"))
        }
    }

    fn validate_payload(self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() || bytes.len() > CLIPBOARD_BLOB_LIMIT {
            return Err(Error::Clipboard("剪贴板内容为空或超过 50 MiB"));
        }
        let valid = match self {
            Self::Text => !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok(),
            Self::Png => bytes.starts_with(PNG_SIGNATURE) && bytes.len() > PNG_SIGNATURE.len(),
        };
        if !valid {
            return Err(Error::Clipboard("剪贴板内容与声明的格式不一致"));
        }
        Ok(())
    }

    fn content_hash(self, bytes: &[u8]) -> u64 {
        // macOS Enhanced computes the optional REF hash with the item type
        // followed by the payload. Hosts that only return id/mime/size work too.
        let item_type = match self {
            Self::Text => 1,
            Self::Png => 2,
        };
        std::iter::once(item_type)
            .chain(bytes.iter().copied())
            .fold(0xcbf29ce484222325, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            })
    }
}

/// Clipboard presence is negotiated for each stream over RTSP. It depends on
/// whether syncing is enabled and the host user-session agent is currently running.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClipboardCapabilities {
    pub text: bool,
    pub png: bool,
}

impl ClipboardCapabilities {
    pub fn from_host_features(flags: u32) -> Self {
        Self {
            text: flags & 0x04 != 0,
            png: flags & 0x08 != 0,
        }
    }

    pub fn supports(self, mime: ClipboardMime) -> bool {
        match mime {
            ClipboardMime::Text => self.text,
            ClipboardMime::Png => self.png,
        }
    }
}

#[derive(Clone)]
pub struct ClipboardReference {
    id: String,
    pub mime: ClipboardMime,
    pub size: usize,
    hash: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct WireReference<'a> {
    #[serde(borrow)]
    id: &'a str,
    #[serde(borrow)]
    mime: &'a str,
    size: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<u64>,
}

impl ClipboardReference {
    /// Decode the UTF-8 JSON payload of a Foundation clipboard agent REF frame.
    pub fn from_wire(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > 4096 {
            return Err(Error::Clipboard("剪贴板引用过长"));
        }
        let wire: WireReference<'_> =
            serde_json::from_slice(bytes).map_err(|_| Error::Clipboard("剪贴板引用格式无效"))?;
        let reference = Self {
            id: wire.id.to_owned(),
            mime: ClipboardMime::from_wire(wire.mime)?,
            size: wire.size,
            hash: wire.hash,
        };
        reference.validate()?;
        Ok(reference)
    }

    pub fn to_wire(&self) -> Result<Vec<u8>> {
        self.validate()?;
        serde_json::to_vec(&WireReference {
            id: &self.id,
            mime: self.mime.http_mime(),
            size: self.size,
            hash: self.hash,
        })
        .map_err(|_| Error::Clipboard("无法编码剪贴板引用"))
    }

    fn validate(&self) -> Result<()> {
        if !valid_id(&self.id) {
            return Err(Error::Clipboard("剪贴板引用标识无效"));
        }
        if self.size == 0 || self.size > CLIPBOARD_BLOB_LIMIT {
            return Err(Error::Clipboard("剪贴板引用超过 50 MiB 或大小无效"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct UploadResponse {
    id: String,
    size: usize,
}

impl PairedHost {
    /// Upload a binary item to the paired HTTPS endpoint. After it returns,
    /// send the reference over the same live stream's clipboard control channel.
    pub fn upload_clipboard_blob(
        &self,
        mime: ClipboardMime,
        bytes: Vec<u8>,
    ) -> Result<ClipboardReference> {
        mime.validate_payload(&bytes)?;
        let size = bytes.len();
        let hash = mime.content_hash(&bytes);
        let response = self.transport.post_clipboard_blob(
            &self.endpoint,
            BLOB_PATH,
            mime.http_mime(),
            bytes,
            TRANSFER_TIMEOUT,
        )?;
        let receipt: UploadResponse = serde_json::from_slice(&response)
            .map_err(|_| Error::Clipboard("主机没有返回上传凭据"))?;
        if receipt.size != size {
            return Err(Error::Clipboard("主机确认的大小与本机文件不一致"));
        }
        let reference = ClipboardReference {
            id: receipt.id,
            mime,
            size,
            hash: Some(hash),
        };
        reference.validate()?;
        Ok(reference)
    }

    pub fn download_clipboard_blob(&self, reference: &ClipboardReference) -> Result<Vec<u8>> {
        reference.validate()?;
        let path = format!("{BLOB_PATH}/{}", reference.id);
        let bytes = self.transport.get_clipboard_blob(
            &self.endpoint,
            &path,
            reference.size,
            TRANSFER_TIMEOUT,
        )?;
        if bytes.len() != reference.size {
            return Err(Error::Clipboard("下载内容的大小与主机声明不一致"));
        }
        reference.mime.validate_payload(&bytes)?;
        Ok(bytes)
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_current_and_mac_reference_formats() {
        let reference = ClipboardReference::from_wire(
            br#"{"id":"87dc7167-a9d3-4e45-9341-127adabcde00","mime":"image/png","size":30421}"#,
        )
        .unwrap();
        assert_eq!(reference.mime, ClipboardMime::Png);
        assert_eq!(reference.size, 30_421);
        let mac_reference = ClipboardReference::from_wire(br#"{"id":"ref_a","mime":"text/plain;charset=utf-8","size":7,"hash":15358139920769505463}"#).unwrap();
        assert_eq!(mac_reference.mime, ClipboardMime::Text);
        let encoded = mac_reference.to_wire().unwrap();
        assert!(String::from_utf8_lossy(&encoded).contains(r#""mime":"text/plain""#));
        assert_eq!(
            ClipboardReference::from_wire(&encoded).unwrap().hash,
            mac_reference.hash
        );
    }

    #[test]
    fn rejects_empty_oversized_non_text_image_and_url_values() {
        for wire in [
            r#"{"id":"../a","mime":"image/png","size":8}"#,
            r#"{"id":"a%2fb","mime":"image/png","size":8}"#,
            r#"{"id":"x","mime":"image/png","size":0}"#,
            r#"{"id":"x","mime":"image/png","size":52428801}"#,
            r#"{"id":"x","mime":"application/octet-stream","size":8}"#,
        ] {
            assert!(
                ClipboardReference::from_wire(wire.as_bytes()).is_err(),
                "{wire}"
            );
        }
        assert!(ClipboardMime::Png.validate_payload(b"not a PNG").is_err());
        assert!(ClipboardMime::Text.validate_payload(b"a\0b").is_err());
        assert!(
            ClipboardMime::Text
                .validate_payload("屏渡".as_bytes())
                .is_ok()
        );
    }
}
