use deskferry_sunshine::{Host, Identity, PairedHost};
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum CodecPreference {
    #[default]
    #[serde(rename = "auto")]
    Automatic,
    H264,
    Hevc,
    Av1,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Resolution {
    #[default]
    Fixed,
    Local,
    Remote,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Scaling {
    #[default]
    Fit,
    Original,
    Stretch,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    Smooth,
    #[default]
    Balanced,
    High,
}

// Only these fields affect stream negotiation. Rollback never changes the
// user's concurrent edits to volume, input, clipboard or window preferences.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Profile {
    pub width: u32,
    pub height: u32,
    pub resolution: Resolution,
    pub fps: u32,
    pub follow_refresh: bool,
    pub display_id: String,
    pub quality: Quality,
    pub bitrate: u32,
    pub auto_bitrate: bool,
    pub codec: CodecPreference,
    pub hardware: bool,
    #[serde(rename = "hdr")]
    pub hdr10: bool,
    #[serde(rename = "chroma444")]
    pub chroma_444: bool,
    pub microphone: bool,
    pub host_audio: bool,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            resolution: Resolution::Fixed,
            fps: 60,
            follow_refresh: false,
            display_id: String::new(),
            quality: Quality::Balanced,
            bitrate: 20,
            auto_bitrate: true,
            codec: CodecPreference::Automatic,
            hardware: true,
            hdr10: false,
            chroma_444: false,
            microphone: false,
            host_audio: false,
        }
    }
}

impl Profile {
    // Keep the user's saved mode unchanged. Use the resolved desktop size and
    // refresh rate for negotiation, decoder limits and automatic bitrate.
    pub(super) fn resolved(
        &self,
        local: Option<crate::Monitor>,
        remote: Option<(u32, u32)>,
    ) -> Self {
        let mut result = self.clone();
        let size = match self.resolution {
            Resolution::Fixed => None,
            Resolution::Local => local.map(|m| m.size),
            Resolution::Remote => remote,
        };
        if let Some((width, height)) = size {
            result.width = width.clamp(320, 8192) & !1;
            result.height = height.clamp(200, 8192) & !1;
        }
        if self.follow_refresh
            && let Some(rate) = local.and_then(|m| m.refresh)
        {
            result.fps = rate.clamp(1, 480);
        }
        result
    }

    pub(super) fn bitrate_kbps(&self, fps: u32) -> u32 {
        if !self.auto_bitrate {
            return self.bitrate * 1000;
        }
        // Match infrastructure/sunshine/bridge.ts, substituting the negotiated
        // parameters rather than its estimate for the last fixed preset.
        let pixels = f64::from(self.width) * f64::from(self.height);
        let quality = match self.quality {
            Quality::Smooth => 0.65,
            Quality::Balanced => 1.0,
            Quality::High => 1.5,
        };
        let refresh = f64::from(fps) / 60.0;
        let frame_factor = if fps <= 60 { refresh } else { refresh.sqrt() };
        let chroma = if self.chroma_444 { 2.0 } else { 1.0 };
        let mbps = 20.0 * pixels / (1920.0 * 1080.0) * frame_factor * quality * chroma;
        mbps.round().clamp(2.0, 500.0) as u32 * 1000
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(flatten)]
    pub profile: Profile,
    pub scaling: Scaling,
    #[serde(default)]
    pub view_only: bool,
    pub game_mode: bool,
    pub lock_mouse: bool,
    pub remote_keys: bool,
    pub gamepad: bool,
    pub rumble: bool,
    pub clipboard: bool,
    pub audio: bool,
    pub volume: u32,
    pub auto_reconnect: bool,
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        let p = &self.profile;
        if !(320..=8192).contains(&p.width)
            || !(200..=8192).contains(&p.height)
            || !p.width.is_multiple_of(2)
            || !p.height.is_multiple_of(2)
            || !(1..=480).contains(&p.fps)
            || !(1..=1000).contains(&p.bitrate)
            || self.volume > 100
        {
            return Err("串流参数超出有效范围。".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct SavedIdentity {
    certificate: Vec<u8>,
    private_key: Vec<u8>,
    server_id: String,
    server_certificate: Vec<u8>,
}

pub struct Endpoint {
    pub client: Arc<PairedHost>,
    pub address: String,
    pub server_id: String,
}

pub fn endpoint(address: &str, encrypted: &[u8]) -> Result<Endpoint, String> {
    let plain = zeroize::Zeroizing::new(decrypt(encrypted).map_err(|e| e.to_string())?);
    let material: SavedIdentity = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
    let key = zeroize::Zeroizing::new(material.private_key);
    let identity = Identity::from_pem(&material.certificate, &key).map_err(|e| e.to_string())?;
    let host = Host::probe(address).map_err(|e| e.to_string())?;
    if host.info.id != material.server_id {
        return Err("主机身份与保存的配对不一致。".into());
    }
    let client = host
        .paired(&identity, &material.server_certificate)
        .map_err(|e| e.to_string())?;
    Ok(Endpoint {
        client: Arc::new(client),
        address: host.address,
        server_id: material.server_id,
    })
}

fn decrypt(bytes: &[u8]) -> io::Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes
            .len()
            .try_into()
            .map_err(|_| io::Error::other("Invalid identity size"))?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // DPAPI only reads the input and allocates the returned buffer with LocalAlloc.
    unsafe {
        let ok = CryptUnprotectData(
            &input,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let data = if output.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        LocalFree(output.pbData.cast());
        Ok(data)
    }
}
