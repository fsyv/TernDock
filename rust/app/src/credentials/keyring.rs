use std::fs::{self, OpenOptions};
use std::sync::Mutex;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use tauri::{AppHandle, Manager};
use zeroize::Zeroizing;

use super::{MIN_NATIVE_CIPHERTEXT, NATIVE_HEADER};

type Key = Zeroizing<[u8; 32]>;

const SERVICE: &str = "app.netcatty.rust.credentials";
static KEY: Mutex<Option<Key>> = Mutex::new(None);

fn new_key() -> Result<Key, String> {
    let mut key = Zeroizing::new([0; 32]);
    SystemRandom::new()
        .fill(&mut *key)
        .map_err(|_| "Could not generate a credential storage key")?;
    Ok(key)
}

fn key_from_bytes(value: Vec<u8>) -> Result<Key, String> {
    let value = Zeroizing::new(value);
    let mut bytes = Zeroizing::new([0; 32]);
    if value.len() != bytes.len() {
        return Err("Invalid system credential storage key".into());
    }
    bytes.copy_from_slice(&value);
    Ok(bytes)
}

fn with_key<T>(
    app: &AppHandle,
    operation: impl FnOnce(&[u8; 32]) -> T,
) -> Result<Option<T>, String> {
    let mut cached = KEY.lock().unwrap();
    if cached.is_none() {
        let root = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let root = root.canonicalize().map_err(|error| error.to_string())?;
        // Multiple windows and processes sharing a data profile use the same key.
        let profile = URL_SAFE_NO_PAD.encode(digest(&SHA256, root.as_os_str().as_encoded_bytes()));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join(".credential-key.lock"))
            .map_err(|error| error.to_string())?;
        fs2::FileExt::lock_exclusive(&lock).map_err(|error| error.to_string())?;
        *cached = load_or_create_key(&profile)?;
    }
    Ok(cached.as_deref().map(operation))
}

#[cfg(target_os = "linux")]
fn load_or_create_key(profile: &str) -> Result<Option<Key>, String> {
    use secret_service::{EncryptionType, Error, blocking::SecretService};
    use std::collections::HashMap;

    let service = match SecretService::connect(EncryptionType::Dh) {
        Ok(service) => service,
        Err(Error::Unavailable) => return Ok(None),
        Err(Error::Zbus(zbus::Error::MethodError(name, _, _)))
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
            ) =>
        {
            return Ok(None);
        }
        Err(Error::ZbusFdo(
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_),
        )) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let attributes = HashMap::from([("application", SERVICE), ("profile", profile)]);
    let items = service
        .search_items(attributes.clone())
        .map_err(|error| error.to_string())?;
    if let Some(item) = items.unlocked.first() {
        return key_from_bytes(item.get_secret().map_err(|error| error.to_string())?).map(Some);
    }
    if let Some(item) = items.locked.first() {
        item.unlock().map_err(|error| error.to_string())?;
        return key_from_bytes(item.get_secret().map_err(|error| error.to_string())?).map(Some);
    }
    let collection = match service.get_default_collection() {
        Ok(collection) => collection,
        Err(Error::NoResult) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if collection.is_locked().map_err(|error| error.to_string())? {
        collection.unlock().map_err(|error| error.to_string())?;
    }
    let key = new_key()?;
    collection
        .create_item(
            "Netcatty credential storage key",
            attributes,
            &*key,
            false,
            "application/octet-stream",
        )
        .map_err(|error| error.to_string())?;
    Ok(Some(key))
}

#[cfg(target_os = "macos")]
fn load_or_create_key(profile: &str) -> Result<Option<Key>, String> {
    use security_framework::{os::macos::keychain::SecKeychain, passwords::get_generic_password};

    match get_generic_password(SERVICE, profile) {
        Ok(value) => return key_from_bytes(value).map(Some),
        Err(error) if matches!(error.code(), -25291 | -25294) => return Ok(None),
        Err(error) if error.code() == -25300 => {} // errSecItemNotFound
        Err(error) => return Err(error.to_string()),
    }
    let keychain = match SecKeychain::default() {
        Ok(keychain) => keychain,
        Err(error) if matches!(error.code(), -25291 | -25294) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let key = new_key()?;
    keychain
        .add_generic_password(SERVICE, profile, &*key)
        .map_err(|error| error.to_string())?;
    Ok(Some(key))
}

pub(super) fn available(app: &AppHandle) -> bool {
    with_key(app, |_| ()).is_ok_and(|key| key.is_some())
}

pub(super) fn seal(app: &AppHandle, value: &[u8]) -> Result<Option<Vec<u8>>, String> {
    with_key(app, |key| seal_with_key(key, value))?.transpose()
}

pub(super) fn unseal(app: &AppHandle, blob: &[u8]) -> Option<Vec<u8>> {
    if !blob.starts_with(NATIVE_HEADER) || blob.len() < MIN_NATIVE_CIPHERTEXT {
        return None;
    }
    with_key(app, |key| unseal_with_key(key, blob))
        .ok()
        .flatten()
        .flatten()
}

fn seal_with_key(key: &[u8; 32], value: &[u8]) -> Result<Vec<u8>, String> {
    let key =
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).map_err(|_| "Invalid credential key")?);
    let mut nonce = [0; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| "Could not generate a credential nonce")?;
    let mut bytes = value.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(NATIVE_HEADER),
        &mut bytes,
    )
    .map_err(|_| "Could not protect the credential")?;
    let mut ciphertext = NATIVE_HEADER.to_vec();
    ciphertext.extend(nonce);
    ciphertext.extend(bytes);
    Ok(ciphertext)
}

fn unseal_with_key(key: &[u8; 32], blob: &[u8]) -> Option<Vec<u8>> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?);
    let (nonce, ciphertext) = blob
        .strip_prefix(NATIVE_HEADER)?
        .split_at_checked(NONCE_LEN)?;
    let mut bytes = ciphertext.to_vec();
    let size = key
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).ok()?,
            Aad::from(NATIVE_HEADER),
            &mut bytes,
        )
        .ok()?
        .len();
    bytes.truncate(size);
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_credentials_are_authenticated_and_use_fresh_nonces() {
        let key = new_key().unwrap();
        let value = "fixture 口令".as_bytes();
        let mut first = seal_with_key(&key, value).unwrap();
        let second = seal_with_key(&key, value).unwrap();
        assert_ne!(first, second);
        assert_eq!(unseal_with_key(&key, &first).unwrap(), value);
        assert!(unseal_with_key(&new_key().unwrap(), &second).is_none());
        *first.last_mut().unwrap() ^= 1;
        assert!(unseal_with_key(&key, &first).is_none());
    }
}
