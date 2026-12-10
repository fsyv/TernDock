use base64::{Engine, engine::general_purpose::STANDARD};
use tauri::{AppHandle, Manager, WebviewWindow};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod keyring;

pub(crate) const PREFIX: &str = "enc:v1:";
const NATIVE_HEADER: &[u8; 4] = b"NCR1";
const MIN_NATIVE_CIPHERTEXT: usize = NATIVE_HEADER.len() + 12 + 16 + 1;
const DPAPI_HEADER: [u8; 20] = [
    1, 0, 0, 0, 0xd0, 0x8c, 0x9d, 0xdf, 1, 0x15, 0xd1, 0x11, 0x8c, 0x7a, 0, 0xc0, 0x4f, 0xc2, 0x97,
    0xeb,
];

fn complete_ciphertext(blob: &[u8]) -> bool {
    if blob.starts_with(NATIVE_HEADER) {
        return blob.len() >= MIN_NATIVE_CIPHERTEXT;
    }
    if blob.starts_with(&DPAPI_HEADER) {
        return blob.len() > DPAPI_HEADER.len();
    }
    (blob.starts_with(b"v10") || blob.starts_with(b"v11")) && (blob.len() >= 31 || blob.len() == 19)
}

pub(crate) fn protect(app: &AppHandle, value: &str) -> Result<Option<String>, String> {
    let blob = platform_seal(app, value.as_bytes())?;
    Ok(blob.map(|blob| format!("{PREFIX}{}", STANDARD.encode(blob))))
}

pub(crate) fn unprotect(app: &AppHandle, value: &str) -> Option<String> {
    let blob = STANDARD.decode(value.strip_prefix(PREFIX)?).ok()?;
    String::from_utf8(platform_unseal(app, &blob)?).ok()
}

#[cfg(windows)]
fn platform_seal(_app: &AppHandle, value: &[u8]) -> Result<Option<Vec<u8>>, String> {
    windows_dpapi::encrypt_data(value, windows_dpapi::Scope::User, None)
        .map(Some)
        .map_err(|error| error.to_string())
}

#[cfg(windows)]
fn platform_unseal(_app: &AppHandle, blob: &[u8]) -> Option<Vec<u8>> {
    windows_dpapi::decrypt_data(blob, windows_dpapi::Scope::User, None).ok()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
use keyring::{seal as platform_seal, unseal as platform_unseal};

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_seal(_app: &AppHandle, _value: &[u8]) -> Result<Option<Vec<u8>>, String> {
    Ok(None)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_unseal(_app: &AppHandle, _blob: &[u8]) -> Option<Vec<u8>> {
    None
}

#[tauri::command]
pub async fn credentials_available(app: AppHandle) -> bool {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let available = keyring::available(&app);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let available = protect(&app, "netcatty").is_ok_and(|result| result.is_some());
        available
    })
    .await
    .unwrap_or(false)
}

#[tauri::command]
pub async fn credentials_field(
    window: WebviewWindow,
    value: String,
    encrypt: bool,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let app = window.app_handle().clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        if value.is_empty() {
            return Ok(value);
        }
        if !encrypt {
            return Ok(unprotect(&app, &value).unwrap_or(value));
        }
        let existing = value
            .strip_prefix(PREFIX)
            .and_then(|value| STANDARD.decode(value).ok());
        if existing.as_deref().is_some_and(complete_ciphertext) {
            return Ok(value);
        }
        Ok(protect(&app, &value)?.unwrap_or(value))
    })
    .await
    .map_err(|error| error.to_string())?;
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    result
}
