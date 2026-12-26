use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::package::{self, Compatibility, VerifiedPackage};

const INDEX_BYTES: u64 = 64 * 1024 * 1024;
const INDEX_FORMAT: u16 = 1;
const SOURCE_CHANGED: &str = "Plugin source differs. Uninstall and explicitly clear the old source's private data before reinstalling.";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginSource {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<u64>,
}

impl Default for PluginSource {
    fn default() -> Self {
        Self {
            id: "local".into(),
            kind: "local".into(),
            name: "Local import".into(),
            origin: None,
            tag: None,
            commit: None,
            asset_id: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeStatus {
    pub status: String,
    pub kind: Option<String>,
    pub last_error: Option<String>,
    pub quarantined_at: Option<u64>,
}

impl Default for RuntimeStatus {
    fn default() -> Self {
        Self {
            status: "stopped".into(),
            kind: None,
            last_error: None,
            quarantined_at: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstalledPlugin {
    pub id: String,
    pub source: PluginSource,
    pub enabled: bool,
    pub active_version: String,
    pub installed_at: u64,
    pub updated_at: u64,
    pub manifest: Value,
    pub archive_sha256: String,
    pub package_relative_path: String,
    pub runtime: RuntimeStatus,
}

#[derive(Default)]
pub(crate) struct InstallOptions {
    pub enable: Option<bool>,
    pub source: PluginSource,
    pub expected_package: Option<ExpectedPackage>,
}

pub(crate) struct ExpectedPackage {
    pub sha256: String,
    pub manifest: Value,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionRecord {
    manifest: Value,
    archive_sha256: String,
    content_sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    active_version: String,
    // Replacements require separate consent. Keep a known-working version
    // across process restarts until the new archive passes its first probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_native_fallback: Option<String>,
    enabled: bool,
    installed_at: u64,
    updated_at: u64,
    versions: BTreeMap<String, VersionRecord>,
}

impl Record {
    // The index may still contain packages that can no longer pass inspection.
    // Only compatible desktop archives can be rollback targets. Other
    // archives can still be removed separately from the current version.
    fn previous_versions(&self) -> impl Iterator<Item = (&String, &VersionRecord)> {
        let current = self.versions.get(&self.active_version).map(|v| &v.manifest["main"]["native"]);
        self.versions.iter().filter(move |(version, record)| {
            let native = &record.manifest["main"]["native"];
            *version != &self.active_version && native["api"] == 2
                && current.is_some_and(|active| active["kind"] == native["kind"] && active["platform"] == native["platform"])
        })
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    schema_version: u16,
    plugins: BTreeMap<String, Record>,
    sources: BTreeMap<String, PluginSource>,
    #[serde(default = "initial_theme_selection")]
    theme_selection: Value,
    #[serde(default)]
    theme_audit: Vec<ThemeAudit>,
    #[serde(skip)]
    generation: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ThemeAudit {
    plugin_id: String,
    event: String,
    details: Value,
    created_at: u64,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            schema_version: INDEX_FORMAT,
            plugins: BTreeMap::new(),
            sources: BTreeMap::new(),
            theme_selection: initial_theme_selection(),
            theme_audit: Vec::new(),
            generation: 0,
        }
    }
}

pub(crate) struct PackageStore {
    root: PathBuf,
    archives: PathBuf,
    version: String,
    features: Vec<String>,
    index: Mutex<Index>,
    _lock: File,
}

impl PackageStore {
    pub(crate) fn open(
        root: PathBuf,
        netcatty_version: String,
        features: Vec<String>,
    ) -> Result<Self, String> {
        if !root.is_absolute() {
            return Err("Plugin data directory must be absolute".into());
        }
        ensure_directory(&root)?;
        let archives = root.join("packages");
        ensure_directory(&archives)?;
        let lock_path = root.join("rust-store.lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .map_err(io_error)?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .map_err(|error| format!("Could not open the installed plugin store: {error}"))?;
        let index = read_index(&root.join("rust-store.json"))?;
        let store = Self {
            root,
            archives,
            version: netcatty_version,
            features,
            index: Mutex::new(index),
            _lock: lock,
        };
        store.reconcile()?;
        Ok(store)
    }

    pub(crate) fn list(&self) -> Result<Vec<InstalledPlugin>, String> {
        let index = self.lock()?;
        Ok(index
            .plugins
            .iter()
            .map(|(id, record)| self.project(id, record, &index.sources[id]))
            .collect())
    }

    pub(crate) fn theme_snapshot(&self) -> Result<(u64, Value, Vec<InstalledPlugin>), String> {
        let index = self.lock()?;
        let plugins = index
            .plugins
            .iter()
            .filter(|(_, record)| record.enabled)
            .map(|(id, record)| self.project(id, record, &index.sources[id]))
            .collect();
        Ok((index.generation, index.theme_selection.clone(), plugins))
    }

    pub(crate) fn generation(&self) -> Result<u64, String> {
        Ok(self.lock()?.generation)
    }

    pub(crate) fn commit_theme(
        &self,
        expected: u64,
        mode: &str,
        choice: &Value,
    ) -> Result<(), String> {
        let mut index = self.lock()?;
        if index.theme_selection["revision"].as_u64() != Some(expected) {
            return Err("Theme selection changed; refresh before applying".into());
        }
        if expected >= 9_007_199_254_740_991 {
            return Err("Theme revision exhausted".into());
        }
        let mut plugin_id = "$host.appearance";
        if !choice.is_null() {
            let reference = &choice["ref"];
            plugin_id = reference["pluginId"]
                .as_str()
                .ok_or("Invalid theme selection request")?;
            let active = index
                .plugins
                .get(plugin_id)
                .filter(|plugin| plugin.enabled && reference["version"] == plugin.active_version)
                .and_then(|record| record.versions.get(&record.active_version));
            if active.is_none_or(|record| {
                reference["digest"] != record.archive_sha256
                    || reference["variant"] != mode
                    || !record.manifest["contributes"]["themes"]
                        .as_array()
                        .is_some_and(|themes| {
                            themes.iter().any(|theme| {
                                theme["id"] == reference["themeId"] && theme["variant"] == mode
                            })
                        })
            }) {
                return Err("Theme changed before apply".into());
            }
        }
        let mut next = index.clone();
        next.theme_selection["revision"] = json!(expected + 1);
        next.theme_selection[mode] = choice.clone();
        next.theme_audit.push(ThemeAudit {
            plugin_id: plugin_id.into(), event: "theme-selection".into(),
            details: json!({"revision": expected + 1, "action": if choice.is_null() { "restore" } else { "apply" }}), created_at: now_ms(),
        });
        self.commit(&mut index, next)
    }

    pub(crate) fn get(&self, id: &str) -> Result<Option<InstalledPlugin>, String> {
        let index = self.lock()?;
        Ok(index
            .plugins
            .get(id)
            .map(|record| self.project(id, record, &index.sources[id])))
    }

    pub(crate) fn source_binding(&self, id: &str) -> Result<Option<PluginSource>, String> {
        Ok(self.lock()?.sources.get(id).cloned())
    }

    pub(crate) fn bound_plugin_ids(&self) -> Result<Vec<String>, String> {
        Ok(self.lock()?.sources.keys().cloned().collect())
    }

    pub(crate) fn reset_source(&self, id: &str, expected: &str, clear_private: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        let mut index = self.lock()?;
        if index.plugins.contains_key(id) {
            return Err("Uninstall the plugin before changing source".into());
        }
        if index.sources.get(id).is_none_or(|source| source.id != expected) {
            return Err("Plugin source changed; review the reset again".into());
        }
        clear_private()?;
        let mut next = index.clone();
        next.sources.remove(id);
        self.commit(&mut index, next)
    }

    pub(crate) fn disable_source(&self, source_id: &str) -> Result<Vec<String>, String> {
        let mut index = self.lock()?;
        let mut next = index.clone();
        let mut ids = Vec::new();
        for (id, record) in &mut next.plugins {
            if record.enabled && next.sources[id].id == source_id {
                record.enabled = false;
                record.updated_at = now_ms();
                ids.push(id.clone());
            }
        }
        if !ids.is_empty() {
            self.commit(&mut index, next)?;
        }
        Ok(ids)
    }

    /// Decode a signed update only at the local import boundary. Installed
    /// archives, marketplace packages and GitHub previews are always full ZIPs.
    fn inspect_import(
        &self,
        path: &Path,
        local: bool,
    ) -> Result<(VerifiedPackage, Option<String>), String> {
        if !path.is_absolute() {
            return Err("Plugin package path must be absolute".into());
        }
        if !path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("ncpkg"))
        {
            return Err("Plugin packages must use the .ncpkg extension".into());
        }
        let bytes = package::read_archive(path)?;
        if !package::delta::is_delta(&bytes) {
            return Ok((package::from_bytes(bytes.into())?, None));
        }
        if !local {
            return Err("桌面扩展增量包仅支持本地导入。".into());
        }
        let delta = package::delta::Delta::parse(&bytes)?;
        let hash = delta.base_hash();
        let id = {
            let index = self.lock()?;
            index.plugins.keys()
                .find(|id| active_native_base(&index, id, &hash))
                .cloned()
                .ok_or("未找到与增量包匹配的已启用版本，请导入完整的 .ncpkg 文件。")?
        };
        // open_active revalidates the signature, manifest, compatibility and
        // both indexed digests. The delta never names any path on disk.
        let base = self.open_active(&id)?;
        let package = delta.reconstruct(&base)?;
        Ok((package, Some(hash)))
    }

    pub(crate) fn preview_local(&self, path: &Path) -> Result<VerifiedPackage, String> {
        self.inspect_import(path, true).map(|(verified, _)| verified)
    }

    pub(crate) fn install(
        &self,
        path: &Path,
        options: InstallOptions,
    ) -> Result<InstalledPlugin, String> {
        let source = canonical_source(options.source)?;
        let (package, base) = self.inspect_import(path, source.kind == "local")?;
        let inspection = &package.inspection;
        if let Some(expected) = options.expected_package
            && (inspection.archive_sha256 != expected.sha256
                || inspection.manifest != expected.manifest)
        {
            return Err(
                "Plugin package changed after preview; download and review it again".into(),
            );
        }
        let manifest = &inspection.manifest;
        self.supports(manifest)?;
        let id = manifest["id"].as_str().ok_or("Plugin manifest has no ID")?;
        let version = manifest["version"]
            .as_str()
            .ok_or("Plugin manifest has no version")?;
        let native = manifest["main"]["native"].is_object();
        if native && source.kind != "local" {
            return Err("Native extensions require local import".into());
        }
        let mut index = self.lock()?;
        if base.as_deref().is_some_and(|hash| !active_native_base(&index, id, hash)) {
            return Err("已安装版本或授权状态发生变化，请重新检查扩展。".into());
        }
        if index
            .sources
            .get(id)
            .is_some_and(|current| current.id != source.id)
        {
            return Err(SOURCE_CHANGED.into());
        }
        let mut next = index.clone();
        let now = now_ms();
        let record = next.plugins.entry(id.into()).or_insert_with(|| Record {
            active_version: version.into(),
            pending_native_fallback: None,
            enabled: false,
            installed_at: now,
            updated_at: now,
            versions: BTreeMap::new(),
        });
        if record
            .versions
            .values()
            .any(|v| v.manifest["main"]["native"].is_object() != native)
        {
            return Err("Cannot switch between desktop and browser extensions".into());
        }
        if record
            .versions
            .get(version)
            .is_some_and(|old| old.archive_sha256 != inspection.archive_sha256)
        {
            return Err(format!(
                "Plugin {id}@{version} is already installed with different contents"
            ));
        }
        self.persist_archive(&package)?;
        // Re-importing the same signed desktop archive can repair the cached
        // copy, but must not revoke consent or interrupt a running session.
        if native
            && record.active_version == version
            && record.versions.contains_key(version)
        {
            // The digest of any existing version was checked above.
            return Ok(self.project(id, record, &source));
        }
        if native && record.enabled {
            record.pending_native_fallback = Some(record.active_version.clone());
        }
        if native && record.pending_native_fallback.as_deref() == Some(version) {
            record.pending_native_fallback = None;
        }
        record.versions.insert(
            version.into(),
            VersionRecord {
                manifest: manifest.clone(),
                archive_sha256: inspection.archive_sha256.clone(),
                content_sha256: inspection.content_sha256.clone(),
            },
        );
        record.active_version = version.into();
        // Local import never grants execution. A new native revision needs fresh consent.
        record.enabled = !native && options.enable.unwrap_or(record.enabled);
        record.updated_at = now;
        let plugin = self.project(id, record, &source);
        next.sources.insert(id.into(), source);
        self.commit(&mut index, next)?;
        Ok(plugin)
    }

    pub(crate) fn set_enabled(&self, id: &str, enabled: bool) -> Result<InstalledPlugin, String> {
        let mut index = self.lock()?;
        let mut next = index.clone();
        let record = next
            .plugins
            .get_mut(id)
            .ok_or_else(|| format!("Plugin is not installed: {id}"))?;
        if enabled {
            self.open_record(
                id,
                &record.active_version,
                &record.versions[&record.active_version],
            )?;
            record.pending_native_fallback = None;
        }
        record.enabled = enabled;
        record.updated_at = now_ms();
        let view = self.project(id, record, &next.sources[id]);
        self.commit(&mut index, next)?;
        Ok(view)
    }

    /// Older supervised services predate the machine-side receipt. Only pass
    /// detached signatures from verified archives, never their executables.
    #[cfg(windows)]
    pub(crate) fn previous_broker_signatures(&self,id:&str)->Vec<u8>{
        let versions={
            let Ok(index)=self.lock() else{return vec![]};
            let Some(record)=index.plugins.get(id) else{return vec![]};
            record.versions.iter().rev().filter(|(v,r)|{
                let native=&r.manifest["main"]["native"];
                *v!=&record.active_version && native["kind"]=="host" &&
                    native["api"]==2 && native["platform"]=="windows-x86_64"
            }).take(8).map(|(v,r)|(v.clone(),r.clone())).collect::<Vec<_>>()
        };
        versions.into_iter().filter_map(|(v,r)|self.open_record(id,&v,&r).ok()?
            .read_file("broker.ed25519",64).ok().filter(|s|s.len()==64)).flatten().collect()
    }

    pub(crate) fn capability_history(&self, id: &str) -> Result<Value, String> {
        let index = self.lock()?;
        let record = index.plugins.get(id).ok_or("Plugin is not installed")?;
        let mut versions = serde_json::Map::new();
        for (version, entry) in record.previous_versions() {
            versions.insert(version.clone(), entry.manifest["main"]["native"]["capabilities"].clone());
        }
        let previous = record.pending_native_fallback.as_ref().filter(|v| record.versions.contains_key(v.as_str()));
        Ok(json!({"versions":versions, "previous":previous}))
    }

    pub(crate) fn older_versions(&self, id: &str) -> Result<Vec<String>, String> {
        let index = self.lock()?;
        let record = index.plugins.get(id).ok_or("Plugin is not installed")?;
        Ok(record.versions.keys().filter(|v| *v != &record.active_version).cloned().collect())
    }

    // Preflight before interrupting any sessions. restore_active_version
    // checks the archive again at commit time, after the async stop.
    pub(crate) fn check_native_rollback(
        &self, id: &str, active_hash: &str, previous: &str,
    ) -> Result<(), String> {
        let target = {
            let index = self.lock()?;
            let record = index.plugins.get(id).ok_or("扩展未安装")?;
            let active = record.versions.get(&record.active_version).ok_or("当前版本不可用")?;
            if active.archive_sha256 != active_hash {
                return Err("当前版本已更改，请重新选择。".into());
            }
            let (_, entry) = record.previous_versions().find(|(v, _)| v.as_str() == previous)
                .ok_or("此版本不适用于当前扩展。")?;
            entry.clone()
        };
        self.open_record(id, previous, &target).map(|_| ())
    }

    /// Called only while holding the plugin host's mutation lock. Never
    /// auto-enable a previous release, choose an arbitrary older archive or
    /// change the version after a failure of a running plugin's health check.
    pub(crate) fn failed_native_enable(&self, plugin: &InstalledPlugin, error: String) -> String {
        let previous = self.lock().ok().and_then(|index| {
            let record = index.plugins.get(&plugin.id)?;
            if record.enabled || record.active_version != plugin.active_version {
                return None;
            }
            let active = record.versions.get(&record.active_version)?;
            let prior = record.pending_native_fallback.as_deref()?;
            let fallback = record.versions.get(prior)?;
            let entry = &active.manifest["main"]["native"];
            let old = &fallback.manifest["main"]["native"];
            (prior != record.active_version && active.archive_sha256 == plugin.archive_sha256
                && entry["api"] == 2 && old["api"] == 2
                && entry["kind"] == old["kind"] && entry["platform"] == old["platform"])
                .then(|| prior.to_owned())
        });
        let Some(previous) = previous else { return error; };
        match self.restore_active_version(&plugin.id, &plugin.active_version, &previous) {
            Ok(_) => format!("{error}。已回退至 {previous}，请核对权限后重新启用。"),
            Err(_) => format!("{error}。未能还原旧版，扩展仍已停用，请重新导入可信安装包。"),
        }
    }

    pub(crate) fn restore_active_version(
        &self,
        id: &str,
        expected: &str,
        previous: &str,
    ) -> Result<InstalledPlugin, String> {
        let mut index = self.lock()?;
        let mut next = index.clone();
        let record = next
            .plugins
            .get_mut(id)
            .ok_or_else(|| format!("Plugin is not installed: {id}"))?;
        if record.active_version != expected {
            return Err("Plugin active version changed before rollback".into());
        }
        let version = record
            .versions
            .get(previous)
            .ok_or("Previous plugin version is no longer installed")?;
        self.open_record(id, previous, version)?;
        record.active_version = previous.into();
        record.pending_native_fallback = None;
        record.enabled = !version.manifest["main"]["native"].is_object();
        record.updated_at = now_ms();
        let view = self.project(id, record, &next.sources[id]);
        self.commit(&mut index, next)?;
        Ok(view)
    }

    // Remove only the archives reviewed in Settings, never stop a live extension.
    pub(crate) fn remove_versions(
        &self, id: &str, active_hash: &str, versions: &[Value],
    ) -> Result<InstalledPlugin, String> {
        let mut index = self.lock()?;
        let mut next = index.clone();
        let record = next.plugins.get_mut(id).ok_or("扩展未安装")?;
        let active = record.versions.get(&record.active_version).ok_or("当前版本不可用")?;
        if !active.manifest["main"]["native"].is_object() || active.archive_sha256 != active_hash
            || versions.is_empty() || versions.len() >= record.versions.len()
        {
            return Err("版本列表已更新，请刷新后重试。".into());
        }
        let mut removed = Vec::new();
        for value in versions {
            let name = value.as_str().ok_or("版本号无效")?;
            if name == record.active_version {
                return Err("不能删除当前版本。".into());
            }
            if record.pending_native_fallback.as_deref() == Some(name) {
                return Err("此版本用于更新失败时恢复。请先启用新版本。".into());
            }
            let old = record.versions.remove(name).ok_or("版本列表已更新，请刷新后重试。")?;
            removed.push(old);
        }
        let view = self.project(id, record, &next.sources[id]);
        self.commit(&mut index, next)?;
        self.remove_unused(&index, removed);
        Ok(view)
    }

    pub(crate) fn uninstall(&self, id: &str) -> Result<bool, String> {
        let mut index = self.lock()?;
        let mut next = index.clone();
        let Some(old) = next.plugins.remove(id) else {
            return Ok(false);
        };
        self.commit(&mut index, next)?;
        // Keep the source binding after uninstall, as it owns retained private data.
        self.remove_unused(&index, old.versions.into_values());
        Ok(true)
    }

    fn remove_unused(&self, index: &Index, removed: impl IntoIterator<Item = VersionRecord>) {
        for version in removed {
            if valid_sha256(&version.archive_sha256) && !index.plugins.values().any(|plugin| {
                plugin
                    .versions
                    .values()
                    .any(|v| v.archive_sha256 == version.archive_sha256)
            }) {
                let _ = fs::remove_file(self.archives.join(archive_name(&version.archive_sha256)));
            }
        }
    }

    pub(crate) fn open_active(&self, id: &str) -> Result<VerifiedPackage, String> {
        let (version, record) = {
            let index = self.lock()?;
            let record = index
                .plugins
                .get(id)
                .ok_or_else(|| format!("Plugin is not installed: {id}"))?;
            (
                record.active_version.clone(),
                record.versions[&record.active_version].clone(),
            )
        };
        self.open_record(id, &version, &record)
    }

    pub(crate) fn compatibility(&self, manifest: &Value) -> Compatibility {
        package::check_compatibility(manifest, &self.version, &self.features)
    }

    fn open_record(
        &self,
        id: &str,
        version: &str,
        record: &VersionRecord,
    ) -> Result<VerifiedPackage, String> {
        let package = package::inspect(&self.archives.join(archive_name(&record.archive_sha256)))?;
        if package.inspection.archive_sha256 != record.archive_sha256
            || package.inspection.content_sha256 != record.content_sha256
            || package.inspection.manifest != record.manifest
        {
            return Err(format!(
                "Installed package verification failed: {id}@{version}"
            ));
        }
        self.supports(&package.inspection.manifest)?;
        Ok(package)
    }

    pub(crate) fn supports(&self, manifest: &Value) -> Result<(), String> {
        package::runtime_kind(manifest)?;
        let compatibility = self.compatibility(manifest);
        if !compatibility.compatible {
            return Err(format!(
                "Plugin is incompatible: {}",
                compatibility.errors.join("; ")
            ));
        }
        Ok(())
    }

    fn project(&self, id: &str, record: &Record, source: &PluginSource) -> InstalledPlugin {
        let active = &record.versions[&record.active_version];
        let runtime = match self.supports(&active.manifest) {
            Ok(()) => RuntimeStatus::default(),
            Err(error) => RuntimeStatus {
                status: "error".into(),
                last_error: Some(error),
                ..RuntimeStatus::default()
            },
        };
        InstalledPlugin {
            id: id.into(),
            source: source.clone(),
            enabled: record.enabled,
            active_version: record.active_version.clone(),
            installed_at: record.installed_at,
            updated_at: record.updated_at,
            manifest: active.manifest.clone(),
            archive_sha256: active.archive_sha256.clone(),
            package_relative_path: archive_name(&active.archive_sha256),
            runtime,
        }
    }

    fn reconcile(&self) -> Result<(), String> {
        let mut index = self.lock()?;
        let mut next = index.clone();
        let mut changed = false;
        for record in next.plugins.values_mut() {
            if record.enabled
                && self
                    .supports(&record.versions[&record.active_version].manifest)
                    .is_err()
            {
                record.enabled = false;
                record.updated_at = now_ms();
                changed = true;
            }
        }
        if changed {
            self.commit(&mut index, next)?;
        }
        let in_use: HashSet<_> = index
            .plugins
            .values()
            .flat_map(|plugin| plugin.versions.values())
            .map(|version| archive_name(&version.archive_sha256))
            .collect();
        // An interrupted install can leave a sealed archive prior to the index commit.
        for entry in fs::read_dir(&self.archives).map_err(io_error)? {
            let entry = entry.map_err(io_error)?;
            let name = entry.file_name();
            if let Some(name) = name.to_str()
                && name.strip_suffix(".ncpkg").is_some_and(valid_sha256)
                && !in_use.contains(name)
                && entry.file_type().map_err(io_error)?.is_file()
            {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    fn persist_archive(&self, package: &VerifiedPackage) -> Result<(), String> {
        let destination = self
            .archives
            .join(archive_name(&package.inspection.archive_sha256));
        // Existing immutable identities are reused. A damaged copy can be atomically
        // repaired only with the verified bytes of the exact same identity.
        if let Ok(existing) = package::inspect(&destination)
            && existing.inspection.archive_sha256 == package.inspection.archive_sha256
        {
            return Ok(());
        }
        let mut temporary = tempfile::NamedTempFile::new_in(&self.archives).map_err(io_error)?;
        temporary
            .write_all(package.archive_bytes())
            .map_err(io_error)?;
        temporary.as_file().sync_all().map_err(io_error)?;
        temporary
            .persist(destination)
            .map_err(|error| io_error(error.error))?;
        sync_directory(&self.archives);
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Index>, String> {
        self.index
            .lock()
            .map_err(|_| "Installed plugin store is unavailable".into())
    }

    fn commit(&self, current: &mut Index, mut next: Index) -> Result<(), String> {
        let bytes = serde_json::to_vec(&next).map_err(|error| error.to_string())?;
        if bytes.len() as u64 > INDEX_BYTES {
            return Err("Installed plugin index exceeds size limit".into());
        }
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root).map_err(io_error)?;
        temporary.write_all(&bytes).map_err(io_error)?;
        temporary.as_file().sync_all().map_err(io_error)?;
        temporary
            .persist(self.root.join("rust-store.json"))
            .map_err(|error| io_error(error.error))?;
        sync_directory(&self.root);
        next.generation = current.generation.wrapping_add(1);
        *current = next;
        Ok(())
    }
}

fn active_native_base(index: &Index, id: &str, hash: &str) -> bool {
    index.sources.get(id).is_some_and(|source| source.kind == "local" && source.id == "local")
        && index.plugins.get(id).is_some_and(|record| {
            record.enabled && record.versions.get(&record.active_version).is_some_and(|version| {
                version.archive_sha256 == hash && version.manifest["main"]["native"].is_object()
            })
        })
}

fn initial_theme_selection() -> Value {
    json!({"formatVersion": 1, "revision": 0, "light": null, "dark": null})
}

fn read_index(path: &Path) -> Result<Index, String> {
    let input = match File::open(path) {
        Ok(input) => input,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Index::default()),
        Err(error) => return Err(io_error(error)),
    };
    let mut bytes = Vec::new();
    input
        .take(INDEX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > INDEX_BYTES {
        return Err("Installed plugin index exceeds size limit".into());
    }
    let index: Index = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Installed plugin index is invalid: {error}"))?;
    if index.schema_version != INDEX_FORMAT {
        return Err("Installed plugin index version is unsupported".into());
    }
    for source in index.sources.values() {
        canonical_source(source.clone())?;
    }
    for (id, record) in &index.plugins {
        if !index.sources.contains_key(id) || !record.versions.contains_key(&record.active_version)
        {
            return Err(format!(
                "Installed plugin index has no active version or source for {id}"
            ));
        }
        for (version, value) in &record.versions {
            if !valid_sha256(&value.archive_sha256)
                || !valid_sha256(&value.content_sha256)
                || value.manifest["id"] != id.as_str()
                || value.manifest["version"] != version.as_str()
            {
                return Err(format!(
                    "Installed plugin identity is invalid: {id}@{version}"
                ));
            }
        }
    }
    Ok(index)
}

fn ensure_directory(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(io_error)?;
    if !fs::symlink_metadata(path).map_err(io_error)?.is_dir() {
        return Err("Plugin data path is not a regular directory".into());
    }
    Ok(())
}

fn io_error(error: std::io::Error) -> String {
    error.to_string()
}

fn sync_directory(path: &Path) {
    // The original uses best-effort directory synchronization on Windows too.
    if let Ok(file) = File::open(path) {
        let _ = file.sync_all();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn archive_name(digest: &str) -> String {
    format!("{digest}.ncpkg")
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn canonical_source(mut source: PluginSource) -> Result<PluginSource, String> {
    if source.id == "local" && source.kind == "local" && source.origin.is_none() {
        return Ok(PluginSource::default());
    }
    let origin = source
        .origin
        .as_deref()
        .ok_or("Invalid host source identity")?;
    let url = url::Url::parse(origin).map_err(|_| "Invalid host source identity")?;
    let host = url.host_str().ok_or("Invalid host source identity")?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
        || url.port().is_some()
    {
        return Err("Invalid host source identity".into());
    }
    if source.kind == "official"
        && source.id == "official"
        && origin == "https://plugins.netcatty.app"
    {
        source.name = "Netcatty marketplace".into();
    } else if source.kind == "third-party" {
        if origin != url.origin().ascii_serialization()
            || !matches!(url.host(), Some(url::Host::Domain(_)))
            || !host.contains('.')
            || host.ends_with('.')
            || host.rsplit('.').next().is_some_and(|part| {
                matches!(
                    part,
                    "localhost" | "local" | "internal" | "invalid" | "test"
                )
            })
            || origin == "https://plugins.netcatty.app"
            || source.name.trim().is_empty()
            || source.name.encode_utf16().count() > 100
            || source.name.bytes().any(|c| c < 32 || c == 127)
        {
            return Err("Invalid host source identity".into());
        }
        source.name = source.name.trim().into();
        check_source_hash("third-party", origin, &source.id)?;
    } else if source.kind == "github" && host == "github.com" {
        let repository = url.path().trim_start_matches('/');
        let mut parts = repository.split('/');
        let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err("Invalid GitHub repository identity".into());
        };
        if owner.is_empty()
            || owner.len() > 39
            || owner.starts_with('-')
            || owner.ends_with('-')
            || owner.contains("--")
            || owner
                .bytes()
                .any(|c| !c.is_ascii_alphanumeric() && c != b'-')
            || repo.is_empty()
            || repo.len() > 100
            || matches!(repo, "." | "..")
            || repo.ends_with(".git")
            || repo
                .bytes()
                .any(|c| !c.is_ascii_alphanumeric() && !b"._-".contains(&c))
            || origin != format!("https://github.com/{repository}")
            || repository != repository.to_ascii_lowercase()
        {
            return Err("Invalid GitHub repository identity".into());
        }
        source.name = repository.into();
        if (source.tag.is_some() || source.commit.is_some() || source.asset_id.is_some())
            && (source.tag.as_deref().is_none_or(|tag| {
                tag.is_empty()
                    || tag.encode_utf16().count() > 256
                    || tag.bytes().any(|c| c < 32 || c == 127)
            }) || source.commit.as_deref().is_none_or(|commit| {
                commit.len() != 40
                    || !commit
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            }) || source
                .asset_id
                .is_none_or(|id| !(1..=9_007_199_254_740_991).contains(&id)))
        {
            return Err("Invalid GitHub release identity".into());
        }
        check_source_hash("github", origin, &source.id)?;
        return Ok(source);
    } else {
        return Err("Invalid host source identity".into());
    }
    source.tag = None;
    source.commit = None;
    source.asset_id = None;
    Ok(source)
}

fn check_source_hash(kind: &str, origin: &str, id: &str) -> Result<(), String> {
    let digest = ring::digest::digest(&ring::digest::SHA256, origin.as_bytes());
    if id != format!("{kind}:{}", package::hex(digest.as_ref())) {
        return Err("Invalid host source identity".into());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn desktop_rollback_excludes_unsupported_apis_without_removing_archives() {
    let version = |api: u32| VersionRecord {
        manifest: json!({"main":{"native":{"api":api,"kind":"desktop"}}}),
        archive_sha256: String::new(),
        content_sha256: String::new(),
    };
    let record = Record {
        active_version: "current".into(),
        pending_native_fallback: None,
        enabled: true,
        installed_at: 0,
        updated_at: 0,
        versions: BTreeMap::from([
            ("obsolete".into(), version(1)),
            ("compatible".into(), version(2)),
            ("current".into(), version(2)),
        ]),
    };
    let choices: Vec<_> = record.previous_versions().map(|(v, _)| v.as_str()).collect();
    assert_eq!(choices, ["compatible"]);
    assert_eq!(record.versions.len(), 3);
}

#[cfg(test)]
#[test]
fn desktop_remove_versions_is_atomic_and_preserves_the_active_install() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PackageStore::open(tmp.path().to_owned(), "1.2.3".into(), vec![]).unwrap();
    let active = "a".repeat(64);
    let old = "b".repeat(64);
    let id = "test.desktop";
    let version = |hash: &String| VersionRecord {
        archive_sha256: hash.clone(), content_sha256: hash.clone(),
        manifest: json!({"main":{"native":{"api":2,"kind":"desktop"}}}),
    };
    let path = |hash: &String| store.archives.join(archive_name(hash));
    for hash in [&active, &old] { fs::write(path(hash), b"archive").unwrap(); }
    {
        let mut index = store.lock().unwrap();
        index.sources.insert(id.into(), PluginSource::default());
        index.plugins.insert(id.into(), Record {
            active_version: "current".into(), pending_native_fallback: Some("fallback".into()),
            enabled: true, installed_at: 0, updated_at: 0,
            versions: BTreeMap::from([
                ("old".into(), version(&old)), ("shared".into(), version(&active)),
                ("fallback".into(), version(&active)), ("current".into(), version(&active)),
            ]),
        });
    }
    let remove = |names: &[Value]| store.remove_versions(id, &active, names);
    for invalid in ["current", "unknown", "fallback", "old"] {
        assert!(remove(&[json!("old"), json!(invalid)]).is_err());
        assert!(path(&old).exists());
    }
    assert!(store.remove_versions(id, &old, &[json!("old")]).is_err());
    let updated = remove(&[json!("old"), json!("shared")]).unwrap();
    assert!(updated.enabled && updated.active_version == "current");
    assert!(path(&active).exists() && !path(&old).exists());
    assert_eq!(store.older_versions(id).unwrap(), ["fallback"]);
}
