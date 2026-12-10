use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};

use super::{InstalledPlugin, Plugins, array, setting_scopes};
use crate::plugins::store::PluginSource;

const MAX_ENTRIES: usize = 16_384;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Sidecar {
    plugin_id: String,
    kind: String,
    key: String,
    value: Value,
    updated_at: u64,
}

type Catalog = BTreeMap<(String, String, String), Sidecar>;

fn identity(source: &PluginSource, id: &str) -> String {
    let hash: String = ring::digest::digest(&ring::digest::SHA256, source.id.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("source:{hash}:{id}")
}

fn setting_key(id: &str, scope: &str, target: &str) -> String {
    format!("{id}\0{scope}\0{target}")
}

fn parse_key(key: &str) -> Option<(&str, &str, &str)> {
    let mut parts = key.split('\0');
    let take = |part: Option<&str>| part.is_some_and(|part| !part.is_empty());
    let (id, scope, target) = (parts.next(), parts.next(), parts.next());
    if !take(id) || !take(scope) || !take(target) || parts.next().is_some() {
        return None;
    }
    Some((id?, scope?, target?))
}

fn position(row: &Sidecar) -> (String, String, String) {
    (row.plugin_id.clone(), row.kind.clone(), row.key.clone())
}

fn syncable(field: &Value) -> bool {
    field["sync"] == true && field["secret"] != true
}

fn allowed(row: &Sidecar, plugins: &BTreeMap<String, InstalledPlugin>) -> bool {
    if row.plugin_id.is_empty()
        || row.plugin_id.len() > 256
        || row.plugin_id.contains('\0')
        || row.key.len() > 4096
        || !matches!(
            row.kind.as_str(),
            "settings" | "account_baseline" | "crdt_baseline"
        )
    {
        return false;
    }
    if row.kind != "settings" {
        return true;
    }
    let Some(plugin) = plugins.get(&row.plugin_id) else {
        return true;
    };
    let Some((id, _, _)) = parse_key(&row.key) else {
        return false;
    };
    array(&plugin.manifest["contributes"]["settings"])
        .iter()
        .find(|item| item["id"] == id)
        .is_none_or(syncable)
}

impl Plugins {
    fn active_sidecar_plugins(&self) -> Result<BTreeMap<String, InstalledPlugin>, String> {
        Ok(self
            .store
            .list()?
            .into_iter()
            .filter(|plugin| plugin.enabled)
            .map(|plugin| (identity(&plugin.source, &plugin.id), plugin))
            .collect())
    }

    fn load_sidecars(&self) -> Result<Catalog, String> {
        self.read_values(&self.data.join("sync-sidecars.json"))?
            .into_values()
            .map(|value| {
                let row: Sidecar = serde_json::from_value(value).map_err(super::error)?;
                Ok((position(&row), row))
            })
            .collect()
    }

    fn save_sidecars(&self, rows: &Catalog) -> Result<(), String> {
        if rows.len() > MAX_ENTRIES {
            return Err("Plugin sync sidecar limit exceeded".into());
        }
        let values = rows
            .iter()
            .map(|((plugin, kind, key), row)| (format!("{plugin}\0{kind}\0{key}"), json!(row)))
            .collect();
        self.write_values(&self.data.join("sync-sidecars.json"), &values)
    }

    pub(super) fn record_sidecar(
        &self,
        plugin: &InstalledPlugin,
        setting: &Value,
        id: &str,
        scope: &str,
        target: &str,
        value: Option<&Value>,
    ) -> Result<(), String> {
        if !syncable(setting) {
            return Ok(());
        }
        let mut rows = self.load_sidecars()?;
        let plugin_id = identity(&plugin.source, &plugin.id);
        let key = setting_key(id, scope, target);
        if let Some(value) = value {
            let row = Sidecar {
                plugin_id,
                kind: "settings".into(),
                key,
                value: value.clone(),
                updated_at: now_ms(),
            };
            rows.insert(position(&row), row);
        } else {
            rows.remove(&(plugin_id, "settings".into(), key));
        }
        self.save_sidecars(&rows)
    }

    pub(super) fn clear_sidecars(&self, id: &str, source: &PluginSource) -> Result<(), String> {
        let owner = identity(source, id);
        let mut rows = self.load_sidecars()?;
        rows.retain(|(plugin, _, _), _| plugin != &owner);
        self.save_sidecars(&rows)
    }

    pub(super) fn collect_sidecars(&self) -> Result<Value, String> {
        let plugins = self.active_sidecar_plugins()?;
        let _io = self.io.lock().unwrap();
        let mut rows = self.load_sidecars()?;
        rows.retain(|_, row| allowed(row, &plugins));
        for (owner, plugin) in &plugins {
            let values = self.read_values(&self.file(plugin, "settings"))?;
            let settings = array(&plugin.manifest["contributes"]["settings"]);
            for (key, value) in values {
                let (id, scope, target) =
                    parse_key(&key).unwrap_or((&key, "application", "application"));
                if !settings
                    .iter()
                    .any(|setting| setting["id"] == id && syncable(setting))
                {
                    continue;
                }
                let row = Sidecar {
                    plugin_id: owner.clone(),
                    kind: "settings".into(),
                    key: setting_key(id, scope, target),
                    value,
                    updated_at: now_ms(),
                };
                rows.entry(position(&row)).or_insert(row);
            }
        }
        self.save_sidecars(&rows)?;
        Ok(json!({"version": 1, "entries": rows.into_values().collect::<Vec<_>>()}))
    }

    pub(super) fn apply_sidecars(&self, app: &AppHandle, request: &Value) -> Result<Value, String> {
        if request["version"] != 1 {
            return Err("Plugin sync sidecar bundle version is invalid".into());
        }
        let remote = request["entries"]
            .as_array()
            .filter(|items| items.len() <= MAX_ENTRIES)
            .ok_or("Plugin sync sidecar bundle is invalid or too large")?;
        let plugins = self.active_sidecar_plugins()?;
        let _io = self.io.lock().unwrap();
        let mut rows = self.load_sidecars()?;
        let remote: Vec<Sidecar> = remote
            .iter()
            .filter_map(|row| serde_json::from_value(row.clone()).ok())
            .collect();
        let remote_plugins: BTreeSet<_> = remote.iter().map(|row| row.plugin_id.as_str()).collect();
        let remote_keys: BTreeSet<_> = remote.iter().map(position).collect();
        rows.retain(|_, row| {
            row.kind != "settings"
                || (!remote.is_empty()
                    && !plugins.contains_key(&row.plugin_id)
                    && !remote_plugins.contains(row.plugin_id.as_str()))
        });
        for row in remote.iter().filter(|row| allowed(row, &plugins)) {
            let key = position(row);
            if rows
                .get(&key)
                .is_none_or(|saved| row.updated_at >= saved.updated_at)
            {
                rows.insert(key, row.clone());
            }
        }
        let mut changed = Vec::new();
        for (owner, plugin) in &plugins {
            let settings = array(&plugin.manifest["contributes"]["settings"]);
            let path = self.file(plugin, "settings");
            let mut values = self.read_values(&path)?;
            let before = values.clone();
            values.retain(|key, _| {
                let (id, scope, target) =
                    parse_key(key).unwrap_or((key, "application", "application"));
                !settings
                    .iter()
                    .any(|setting| setting["id"] == id && syncable(setting))
                    || remote_keys.contains(&(
                        owner.clone(),
                        "settings".into(),
                        setting_key(id, scope, target),
                    ))
            });
            let mut remap = Vec::new();
            for (position, row) in rows
                .iter()
                .filter(|(_, row)| row.kind == "settings" && row.plugin_id == *owner)
            {
                let Some((id, scope, target)) = parse_key(&row.key) else {
                    continue;
                };
                let Some(setting) = settings
                    .iter()
                    .find(|setting| setting["id"] == id && syncable(setting))
                else {
                    continue;
                };
                let declared = setting["scope"].as_str().unwrap_or(scope);
                let selected = if declared == "application" {
                    "application"
                } else if declared == scope {
                    target
                } else {
                    continue;
                };
                if crate::plugins::package::validate_setting_value(setting, &row.value).is_err() {
                    continue;
                }
                let next_key = setting_scopes::storage_key(id, declared, selected);
                let previous_key = setting_scopes::storage_key(id, scope, target);
                if next_key != previous_key || declared != scope || selected != target {
                    if next_key != previous_key {
                        values.remove(&previous_key);
                    }
                    let mut next = row.clone();
                    next.key = setting_key(id, declared, selected);
                    remap.push((position.clone(), next));
                }
                values.insert(next_key, row.value.clone());
            }
            if values != before {
                self.write_values(&path, &values)?;
                changed.push(plugin.id.clone());
            }
            for (old, row) in remap {
                rows.remove(&old);
                rows.insert(position(&row), row);
            }
        }
        self.save_sidecars(&rows)?;
        drop(_io);
        for plugin in changed {
            let _ = app.emit(
                "netcatty:plugins:contributions-changed",
                json!({"reason": "settings-sync", "pluginId": plugin}),
            );
        }
        Ok(
            json!({"applied": true, "count": rows.len(), "entries": rows.into_values().collect::<Vec<_>>()}),
        )
    }
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}
