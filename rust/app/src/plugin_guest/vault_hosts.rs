use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use tauri::AppHandle;

use super::{InstalledPlugin, Plugins, array, extensions::validate, field};

#[derive(Default)]
pub(super) struct VaultHosts(Mutex<HashMap<String, Target>>);

struct Target {
    plugin: String,
    runtime: String,
    resource: Value,
    revision: Value,
    expiry: Instant,
    expires_at: i64,
}

impl VaultHosts {
    pub(super) fn clear(&self, plugin: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .retain(|_, entry| plugin.is_some_and(|id| id != entry.plugin));
    }

    pub(super) fn target(
        &self,
        plugin: &InstalledPlugin,
        runtime: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let reference = &params["target"];
        let id = field(reference, "handle")?;
        let targets = self.0.lock().unwrap();
        let target = targets
            .get(id)
            .filter(|entry| {
                entry.plugin == plugin.id
                    && entry.runtime == runtime
                    && entry.expiry > Instant::now()
                    && entry.revision == params["expectedRevision"]
                    && entry.revision == reference["revision"]
                    && reference["expiresAt"] == entry.expires_at
            })
            .ok_or("Host selection expired or changed; select the host again")?;
        Ok(json!({"resourceId": target.resource, "revision": target.revision}))
    }
}

impl Plugins {
    pub(super) fn selected_vault_hosts(
        &self,
        plugin: &InstalledPlugin,
        runtime: &str,
        params: &Value,
        response: &Value,
    ) -> Result<Value, String> {
        let resources = &response["resources"];
        validate("VaultHostSelectedResources", resources)?;
        let mut hosts = Vec::new();
        let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut seen = HashSet::new();
        let mut targets = self.vault_hosts.0.lock().unwrap();
        let now = Instant::now();
        targets.retain(|_, entry| entry.runtime != runtime && entry.expiry > now);
        if targets.len() + array(resources).len() > 500 {
            return Err("Too many host selections".into());
        }
        let durable = params["durable"] == true;
        let path = self.vault_binding_path(plugin)?;
        let _io = self.io.lock().unwrap();
        let mut bindings = if durable {
            self.read_values(&path)?
        } else {
            BTreeMap::new()
        };
        let mut pending = Vec::new();
        let expires_at = chrono::Utc::now().timestamp_millis() + 300_000;
        for resource in array(resources) {
            let host_id = field(resource, "resourceId")?;
            if !seen.insert(host_id) {
                return Err("Duplicate host selections are invalid".into());
            }
            let handle = random_token("")?;
            let revision = &resource["revision"];
            pending.push((
                handle.clone(),
                Target {
                    plugin: plugin.id.clone(),
                    runtime: runtime.into(),
                    resource: json!(host_id),
                    revision: revision.clone(),
                    expiry: now + Duration::from_secs(300),
                    expires_at,
                },
            ));
            let target = json!({"kind":"host.selection","scope":"metadata","handle":handle,"revision":revision,"expiresAt":expires_at});
            let mut metadata = resource.as_object().unwrap().clone();
            metadata.remove("resourceId");
            metadata.remove("revision");
            if let Some(group) = metadata["group"].as_str().filter(|group| !group.is_empty()) {
                groups.entry(group.into()).or_default().push(target.clone());
            }
            let mut host = json!({"target":target,"metadata":metadata});
            if durable {
                let token = random_token("hb_")?;
                bindings.retain(|_, binding| {
                    binding["hostId"] != host_id || !binding["endpoint"].is_null()
                });
                bindings.insert(
                    hash(&token),
                    json!({"hostId":host_id,"createdAt":chrono::Utc::now().timestamp_micros()}),
                );
                host["hostBindingToken"] = json!(token);
            }
            hosts.push(host);
        }
        if durable {
            trim_bindings(&mut bindings);
            self.write_values(&path, &bindings)?;
        }
        targets.extend(pending);
        let groups: Vec<_> = groups
            .into_iter()
            .map(|(path, members)| json!({"path":path,"members":members}))
            .collect();
        Ok(json!({"cancelled":false,"hosts":hosts,"groups":groups}))
    }

    fn vault_binding_path(&self, plugin: &InstalledPlugin) -> Result<std::path::PathBuf, String> {
        let source = self
            .store
            .source_binding(&plugin.id)?
            .ok_or("Plugin source binding is unavailable")?;
        Ok(self.vault_source_binding_path(&plugin.id, &source.id))
    }

    pub(super) fn vault_source_binding_path(
        &self,
        plugin_id: &str,
        source_id: &str,
    ) -> std::path::PathBuf {
        self.data.join(format!(
            "{plugin_id}-vault-bindings-{}.json",
            hash(source_id)
        ))
    }

    pub(super) fn bound_vault_host(
        &self,
        plugin: &InstalledPlugin,
        token: &str,
    ) -> Result<String, String> {
        self.bound_host_id(plugin, token, None)
    }

    pub(super) fn bound_stream_host(
        &self,
        plugin: &InstalledPlugin,
        token: &str,
        endpoint: &str,
    ) -> Result<String, String> {
        self.bound_host_id(plugin, token, Some(endpoint))
    }

    fn bound_host_id(
        &self,
        plugin: &InstalledPlugin,
        token: &str,
        endpoint: Option<&str>,
    ) -> Result<String, String> {
        let path = self.vault_binding_path(plugin)?;
        let _io = self.io.lock().unwrap();
        let bindings = self.read_values(&path)?;
        bindings
            .get(&hash(token))
            .filter(|row| endpoint.is_none_or(|name| row["endpoint"] == name))
            .and_then(|row| row["hostId"].as_str())
            .map(str::to_owned)
            .ok_or("Host binding is invalid, expired, or was revoked".into())
    }

    pub(super) fn bind_stream_host(
        &self,
        plugin: &InstalledPlugin,
        host_id: &str,
        endpoint: &str,
        revision: &str,
    ) -> Result<String, String> {
        let path = self.vault_binding_path(plugin)?;
        let _io = self.io.lock().unwrap();
        if self.permissions.revision(plugin) != revision {
            return Err("Plugin authorization changed during the request".into());
        }
        let mut bindings = self.read_values(&path)?;
        let token = random_token("hb_")?;
        bindings.retain(|_, row| row["hostId"] != host_id || row["endpoint"] != endpoint);
        bindings.insert(hash(&token), json!({
            "hostId":host_id, "endpoint":endpoint, "createdAt":chrono::Utc::now().timestamp_micros()
        }));
        trim_bindings(&mut bindings);
        self.write_values(&path, &bindings)?;
        Ok(token)
    }

    pub(super) fn clear_stream_host_bindings(
        &self,
        plugin: &InstalledPlugin,
    ) -> Result<(), String> {
        let path = self.vault_binding_path(plugin)?;
        let _io = self.io.lock().unwrap();
        let mut bindings = self.read_values(&path)?;
        bindings.retain(|_, row| row["endpoint"].is_null());
        self.write_values(&path, &bindings)
    }

    pub(super) fn clear_vault_bindings(&self, plugin: &InstalledPlugin) -> Result<(), String> {
        let path = self.vault_binding_path(plugin)?;
        let _io = self.io.lock().unwrap();
        self.write_values(&path, &BTreeMap::new())
    }

    pub(super) async fn vault_binding_request(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        match method {
            "vault.revokeHostBinding" => {
                validate("VaultHostBindingRevokeParams", params)?;
                let token = field(params, "hostBindingToken")?;
                let permissions = super::permissions::declarations(plugin);
                if !permissions.into_iter().any(|(name, resources)| {
                    matches!(
                        name,
                        "vault.hostExec" | "network.hostStream" | "vault.metadata"
                    ) && (resources.is_empty() || resources.iter().any(|item| item == "*"))
                }) {
                    return Err("Plugin permission to revoke a host binding is undeclared".into());
                }
                let path = self.vault_binding_path(plugin)?;
                let _io = self.io.lock().unwrap();
                let mut bindings = self.read_values(&path)?;
                let revoked = bindings.remove(&hash(token)).is_some();
                if revoked {
                    self.write_values(&path, &bindings)?;
                    self.byte_streams.release_binding(&plugin.id, token);
                }
                Ok(json!({"revoked":revoked}))
            }
            "vault.resolveHostBindings" => {
                validate("VaultResolveHostBindingsParams", params)?;
                self.authorize(
                    app,
                    "main",
                    plugin,
                    "vault.metadata",
                    "Refresh metadata for bound saved servers",
                    None,
                )
                .await?;
                let records: Vec<_> = array(&params["hostBindingTokens"])
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|token| (token, self.bound_vault_host(plugin, token).ok()))
                    .collect();
                let host_ids: HashSet<_> =
                    records.iter().filter_map(|(_, id)| id.as_deref()).collect();
                let metadata = if host_ids.is_empty() {
                    Value::Null
                } else {
                    self.vault_data
                        .request(app, runtime, "resolveMetadata", json!({"hostIds":host_ids}))
                        .await?
                };
                let mut items = Vec::new();
                for (token, id) in records {
                    let result = match id {
                        Some(id)
                            if self
                                .bound_vault_host(plugin, token)
                                .is_ok_and(|current| current == id) =>
                        {
                            let raw = &metadata["hosts"][&id];
                            if validate("VaultHostMetadata", raw).is_ok() {
                                json!({"status":"available","hostBindingToken":token,"metadata":raw})
                            } else {
                                json!({"status":"missing","hostBindingToken":token})
                            }
                        }
                        _ => json!({"status":"revoked","hostBindingToken":token}),
                    };
                    items.push(result);
                }
                Ok(json!({"hosts":items}))
            }
            _ => Err("Unknown Vault host binding operation".into()),
        }
    }
}

fn trim_bindings(bindings: &mut BTreeMap<String, Value>) {
    if bindings.len() > 128 {
        let mut order: Vec<_> = bindings
            .iter()
            .map(|(key, binding)| (binding["createdAt"].as_i64().unwrap_or(0), key.clone()))
            .collect();
        order.sort();
        for (_, key) in order.iter().take(order.len() - 128) {
            bindings.remove(key);
        }
    }
}

fn random_token(prefix: &str) -> Result<String, String> {
    let nonce = ring::rand::generate::<[u8; 24]>(&ring::rand::SystemRandom::new())
        .map_err(|_| "Could not issue Vault host binding")?
        .expose();
    Ok(format!("{prefix}{}", URL_SAFE_NO_PAD.encode(nonce)))
}

fn hash(value: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, value.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
