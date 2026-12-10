use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use super::{InstalledPlugin, Plugins, field};
use crate::app_lock::AppLock;

#[derive(Default)]
pub(super) struct Leases {
    catalog: Mutex<HashMap<String, String>>,
    leases: Mutex<HashMap<String, Lease>>,
}

struct Lease {
    plugin: String,
    runtime: String,
    operation: String,
    revision: String,
    expires: Instant,
    expiry_ms: i64,
    secret: Secret,
}

enum Secret {
    Reference(Reference),
    Challenge(String),
}

enum Reference {
    Vault(String),
    Plugin { id: String, key: String },
}

impl Reference {
    fn parse(value: &Value) -> Result<Self, String> {
        let id = field(value, "id")?;
        if !(16..=256).contains(&id.encode_utf16().count()) || id.contains('\0') {
            return Err("Credential reference is invalid".into());
        }
        match value["kind"].as_str() {
            Some("credential") => Ok(Self::Vault(id.into())),
            Some("secret") => {
                let key = field(value, "key")?;
                if key.encode_utf16().count() > 256 || key.contains('\0') {
                    return Err("Plugin secret reference is invalid".into());
                }
                Ok(Self::Plugin {
                    id: id.into(),
                    key: key.into(),
                })
            }
            _ => Err("Credential reference is invalid".into()),
        }
    }
}

impl Leases {
    pub(super) fn catalog(&self, entries: &Value) -> Result<Value, String> {
        let entries = entries
            .as_array()
            .filter(|entries| entries.len() <= 4096)
            .ok_or("Vault credential catalog is invalid or too large")?;
        let mut next = HashMap::new();
        let mut total = 0;
        for entry in entries {
            if !entry.as_object().is_some_and(|object| object.len() == 2) {
                return Err("Vault credential catalog entry is invalid".into());
            }
            let id = field(entry, "id")?;
            if !(16..=256).contains(&id.encode_utf16().count()) || id.contains('\0') {
                return Err("Vault credential reference is invalid".into());
            }
            let text = field(entry, "ciphertext")?;
            let encoded = text
                .strip_prefix(crate::credentials::PREFIX)
                .filter(|text| text.len() <= 4 * (4 * 1024 * 1024usize).div_ceil(3))
                .ok_or("Vault credential must use OS-backed encryption")?;
            let blob = STANDARD
                .decode(encoded)
                .map_err(|_| "Vault credential ciphertext is invalid")?;
            if blob.is_empty() || blob.len() > 4 * 1024 * 1024 {
                return Err("Vault credential ciphertext is invalid or too large".into());
            }
            total += blob.len();
            if total > 64 * 1024 * 1024 {
                return Err("Vault credential catalog is too large".into());
            }
            if next.insert(id.to_owned(), text.to_owned()).is_some() {
                return Err("Vault credential catalog contains duplicate references".into());
            }
        }
        let count = next.len();
        *self.catalog.lock().unwrap() = next;
        Ok(json!(count))
    }

    pub(super) fn release(&self, plugin: Option<&str>) {
        self.leases
            .lock()
            .unwrap()
            .retain(|_, lease| plugin.is_some_and(|plugin| lease.plugin != plugin));
        if plugin.is_none() {
            self.catalog.lock().unwrap().clear();
        }
    }

    pub(super) fn release_operation(&self, runtime: &str, operation: &str) {
        self.leases
            .lock()
            .unwrap()
            .retain(|_, lease| lease.runtime != runtime || lease.operation != operation);
    }

    fn issue(
        &self,
        identity: (&str, &str, &str),
        operation: &str,
        secret: Secret,
        millis: u64,
    ) -> Result<Value, String> {
        let (plugin, runtime, revision) = identity;
        let mut leases = self.leases.lock().unwrap();
        let now = Instant::now();
        leases.retain(|_, lease| lease.expires > now);
        if leases.len() >= 256
            || leases
                .values()
                .filter(|lease| lease.runtime == runtime)
                .count()
                >= 32
        {
            return Err("Plugin credential lease limit reached".into());
        }
        let nonce = ring::rand::generate::<[u8; 24]>(&ring::rand::SystemRandom::new())
            .map_err(|_| "Could not issue plugin credential lease")?
            .expose();
        let id = URL_SAFE_NO_PAD.encode(nonce);
        let expiry_ms = chrono::Utc::now().timestamp_millis() + millis as i64;
        leases.insert(
            id.clone(),
            Lease {
                plugin: plugin.into(),
                runtime: runtime.into(),
                operation: operation.into(),
                revision: revision.into(),
                expires: now + Duration::from_millis(millis),
                expiry_ms,
                secret,
            },
        );
        Ok(
            json!({"kind": "secret-lease", "id": id, "operationId": operation, "expiresAt": expiry_ms}),
        )
    }

    pub(super) fn challenge(
        &self,
        identity: (&str, &str, &str),
        operation: &str,
        text: String,
    ) -> Result<Value, String> {
        self.issue(identity, operation, Secret::Challenge(text), 30_000)
    }
}

impl Plugins {
    pub(super) async fn create_lease(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        request: &Value,
    ) -> Result<Value, String> {
        let operation = field(request, "operationId")?;
        let purpose = field(request, "purpose")?;
        if operation.len() > 128 || operation.contains('\0') || purpose.chars().count() > 256 {
            return Err("Credential lease operation or purpose is invalid".into());
        }
        let millis = if request["ttlMs"].is_null() {
            30_000
        } else {
            request["ttlMs"]
                .as_u64()
                .filter(|ms| (1..=60_000).contains(ms))
                .ok_or("Credential lease lifetime is invalid")?
        };
        let reference = Reference::parse(&request["secret"])?;
        let (permission, resource) = match &reference {
            Reference::Vault(id) => ("vault.credentials", format!("credential:{id}")),
            Reference::Plugin { key, .. } => ("secrets", format!("secret:{key}")),
        };
        let revision = self.permissions.revision(plugin);
        self.authorize_resource(app, "main", plugin, (permission, &resource), purpose, None)
            .await?;
        self.reference_ciphertext(plugin, &reference)?;
        self.assert_extension(app, plugin, &revision)?;
        self.leases.issue(
            (&plugin.id, runtime, &revision),
            operation,
            Secret::Reference(reference),
            millis,
        )
    }

    pub(super) fn consume_lease(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        operation: &str,
        value: &Value,
    ) -> Result<String, String> {
        app.state::<AppLock>().require_unlocked()?;
        let id = field(value, "id")?;
        let revision = self.permissions.revision(plugin);
        let lease = {
            let mut leases = self.leases.leases.lock().unwrap();
            let valid = leases.get(id).is_some_and(|lease| {
                lease.plugin == plugin.id
                    && lease.runtime == runtime
                    && lease.operation == operation
                    && value["operationId"] == operation
                    && lease.revision == revision
                    && value["kind"] == "secret-lease"
                    && value["expiresAt"].as_i64() == Some(lease.expiry_ms)
                    && lease.expires > Instant::now()
            });
            if !valid {
                return Err("Plugin credential lease is unavailable or has expired".into());
            }
            leases.remove(id).unwrap()
        };
        let secret = match lease.secret {
            Secret::Reference(reference) => {
                let ciphertext = self.reference_ciphertext(plugin, &reference)?;
                crate::credentials::unprotect(app, &ciphertext)
                    .ok_or("Plugin credential could not be decrypted")?
            }
            Secret::Challenge(text) => text,
        };
        if secret.is_empty() || secret.len() > 64 * 1024 {
            return Err("Plugin credential is invalid or too large".into());
        }
        self.assert_extension(app, plugin, &revision)?;
        Ok(secret)
    }

    fn reference_ciphertext(
        &self,
        plugin: &InstalledPlugin,
        reference: &Reference,
    ) -> Result<String, String> {
        match reference {
            Reference::Vault(id) => self
                .leases
                .catalog
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or_else(|| "Vault credential reference was not found".into()),
            Reference::Plugin { id, key } => {
                let values = self.read_values(&self.file(plugin, "secrets"))?;
                values
                    .get(key)
                    .filter(|record| record["id"] == id.as_str())
                    .and_then(|record| record["ciphertext"].as_str())
                    .map(str::to_owned)
                    .ok_or_else(|| "Plugin secret reference was not found".into())
            }
        }
    }
}
