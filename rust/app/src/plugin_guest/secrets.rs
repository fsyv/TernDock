use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex};
use tauri::AppHandle;

use super::{InstalledPlugin, Plugins, field};

#[derive(Default)]
pub(super) struct SyncSecrets(Mutex<HashMap<(String, String), Value>>);

impl SyncSecrets {
    pub(super) fn clear(&self, plugin: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .retain(|(id, _), _| plugin.is_some_and(|plugin| plugin != id));
    }
}

pub(super) fn setting_key(setting: &str, scope: &str, selected: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("{scope}\0{selected}").as_bytes(),
    );
    let hash: String = digest.as_ref()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("setting:{setting}:{hash}")
}

impl Plugins {
    pub(super) async fn secret_request(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        method: &str,
        request: &Value,
    ) -> Result<Value, String> {
        let key = field(request, "key")?;
        if key.encode_utf16().count() > 256 || key.contains('\0') {
            return Err("Plugin secret key is invalid".into());
        }
        let resource = format!("secret:{key}");
        self.authorize_resource(
            app,
            "main",
            plugin,
            ("secrets", &resource),
            "Access plugin secret",
            None,
        )
        .await?;
        match method {
            "secrets.get" => Ok(match self.secret_reference(plugin, key)? {
                Some(reference) => json!({"found": true, "secret": reference}),
                None => json!({"found": false}),
            }),
            "secrets.getPlaintext" => {
                let records = self.read_values(&self.file(plugin, "secrets"))?;
                let Some(record) = records.get(key) else {
                    return Ok(json!({"found": false}));
                };
                let value = crate::credentials::unprotect(app, field(record, "ciphertext")?)
                    .ok_or("Secure OS-backed plugin secret decryption failed")?;
                Ok(json!({"found": true, "value": value}))
            }
            "secrets.set" => {
                let value = request["value"]
                    .as_str()
                    .ok_or("Plugin secret value is invalid")?;
                let reference = self
                    .write_secret(app, plugin, key, Some(value))?
                    .ok_or("Plugin secret is unavailable")?;
                Ok(json!({"secret": reference}))
            }
            "secrets.delete" => {
                self.write_secret(app, plugin, key, None)?;
                Ok(Value::Null)
            }
            _ => Err("Unknown plugin secret operation".into()),
        }
    }

    pub(super) fn secret_reference(
        &self,
        plugin: &InstalledPlugin,
        key: &str,
    ) -> Result<Option<Value>, String> {
        Ok(self
            .read_values(&self.file(plugin, "secrets"))?
            .get(key)
            .and_then(|entry| reference(entry, key)))
    }

    pub(super) fn write_secret(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        key: &str,
        value: Option<&str>,
    ) -> Result<Option<Value>, String> {
        let _io = self.io.lock().unwrap();
        let path = self.file(plugin, "secrets");
        let mut records = self.read_values(&path)?;
        let result = if let Some(value) = value {
            let record = seal(app, value)?;
            let result = reference(&record, key);
            records.insert(key.into(), record);
            result
        } else {
            records.remove(key);
            None
        };
        self.write_values(&path, &records)?;
        Ok(result)
    }

    pub(super) fn sync_secret_request(
        &self,
        app: &AppHandle,
        operation: &str,
        request: &Value,
    ) -> Result<Value, String> {
        let provider = field(request, "providerId")?;
        let bound_ids = self.store.bound_plugin_ids()?;
        let installed = self
            .extension_provider("sync", provider)
            .ok()
            .map(|(plugin, _)| plugin.id);
        let _io = self.io.lock().unwrap();
        let owner = if installed.is_some() || operation == "syncPutSecret" {
            installed
        } else {
            bound_ids.into_iter().find(|id| {
                self.read_values(&self.data.join(format!("{id}-sync-provider-bindings.json")))
                    .is_ok_and(|bindings| bindings.get(provider).is_some_and(|value| value == true))
            })
        };
        let Some(owner) = owner else {
            return match operation {
                "syncDeleteSecrets" => Ok(json!({"deleted": 0})),
                "syncRestoreSecrets" => Ok(json!({"restored": 0, "discarded": 0})),
                _ => Err("Plugin sync Provider is unavailable".into()),
            };
        };
        let path = self.data.join(format!("{owner}-secrets.json"));
        let binding_path = self
            .data
            .join(format!("{owner}-sync-provider-bindings.json"));
        let mut secrets = self.read_values(&path)?;
        let mut stash = self.sync_secrets.0.lock().unwrap();
        let key_valid =
            |key: &str| !key.is_empty() && key.encode_utf16().count() <= 256 && !key.contains('\0');
        match operation {
            "syncPutSecret" => {
                let key = request["key"]
                    .as_str()
                    .filter(|key| !key.is_empty())
                    .unwrap_or("sync-credential");
                if !key_valid(key) {
                    return Err("Plugin secret key is invalid".into());
                }
                let record = seal(app, field(request, "value")?)?;
                let existing = secrets.insert(key.into(), record.clone());
                let created = existing.is_none();
                let mut bindings = self.read_values(&binding_path)?;
                bindings.insert(provider.into(), json!(true));
                self.write_values(&binding_path, &bindings)?;
                self.write_values(&path, &secrets)?;
                if let Some(existing) = existing {
                    stash.entry((owner, key.into())).or_insert(existing);
                }
                let mut reply =
                    reference(&record, key).ok_or("Plugin sync secret is unavailable")?;
                reply["created"] = json!(created);
                Ok(reply)
            }
            "syncDeleteSecrets" | "syncRestoreSecrets" => {
                let entries = super::array(&request["keys"]);
                let all = entries.is_empty() && operation == "syncDeleteSecrets";
                let keys = if all {
                    secrets
                        .keys()
                        .filter(|key| key.starts_with("sync-credential"))
                        .cloned()
                        .collect::<Vec<_>>()
                } else {
                    entries
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|key| !key.is_empty())
                        .map(str::to_owned)
                        .collect()
                };
                if keys.iter().any(|key| !key_valid(key)) {
                    return Err("Plugin secret key is invalid".into());
                }
                let mut restored = 0;
                let discard = request["discard"] == true;
                for key in &keys {
                    if operation == "syncDeleteSecrets" {
                        secrets.remove(key);
                    } else if !discard && let Some(old) = stash.get(&(owner.clone(), key.clone())) {
                        secrets.insert(key.clone(), old.clone());
                        restored += 1;
                    }
                }
                self.write_values(&path, &secrets)?;
                for key in &keys {
                    stash.remove(&(owner.clone(), key.clone()));
                }
                if all {
                    stash
                        .retain(|(id, key), _| id != &owner || !key.starts_with("sync-credential"));
                    let mut bindings = self.read_values(&binding_path)?;
                    bindings.remove(provider);
                    self.write_values(&binding_path, &bindings)?;
                }
                if operation == "syncDeleteSecrets" {
                    Ok(json!({"deleted": keys.len()}))
                } else {
                    Ok(
                        json!({"restored": restored, "discarded": if discard { keys.len() } else { 0 }}),
                    )
                }
            }
            _ => Err("Unknown plugin sync secret operation".into()),
        }
    }
}

fn seal(app: &AppHandle, value: &str) -> Result<Value, String> {
    if value.len() > 64 * 1024 {
        return Err("Plugin secret value is invalid or too large".into());
    }
    let ciphertext = crate::credentials::protect(app, value)?
        .ok_or("Secure OS-backed encryption is unavailable for plugin secrets")?;
    let bytes = ring::rand::generate::<[u8; 24]>(&ring::rand::SystemRandom::new())
        .map_err(|_| "Could not issue plugin secret reference")?
        .expose();
    Ok(json!({"id": URL_SAFE_NO_PAD.encode(bytes), "ciphertext": ciphertext}))
}

fn reference(record: &Value, key: &str) -> Option<Value> {
    Some(json!({"kind": "secret", "id": record["id"].as_str()?, "key": key}))
}
