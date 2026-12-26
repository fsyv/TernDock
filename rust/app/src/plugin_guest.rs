mod logs;
pub(crate) mod native;
mod ai_context;
mod ai_models;
mod ai_sidebar;
mod permissions;
mod interactions;
mod files;
mod extensions;
mod streams;
mod importers;
mod sync_providers;
mod sidecars;
pub(crate) mod connections;
mod setting_scopes;
mod secrets;
mod leases;
mod authentication;
mod network;
mod byte_streams;
mod runtime;
mod terminal_providers;
mod vault_data;
mod vault_hosts;
mod views;

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::{Map, Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use crate::{
    app_lock::AppLock,
    plugins::store::{InstallOptions, InstalledPlugin, PackageStore},
};
use runtime::Guest;

use crate::plugin_context::{accelerator, assert_key, evaluate, platform_keybinding};
use crate::plugins::package::API_VERSION;
const MAX_DATA: usize = 8 * 1024 * 1024;

struct GuestError {
    code: i32,
    message: String,
}

impl From<String> for GuestError {
    fn from(message: String) -> Self {
        Self {
            code: -32012,
            message,
        }
    }
}

impl From<&str> for GuestError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

pub(crate) struct Plugins {
    store: PackageStore,
    data: PathBuf,
    guests: Mutex<HashMap<String, Arc<Guest>>>,
    mutation: tokio::sync::Mutex<()>,
    io: Mutex<()>,
    environment: Mutex<Value>,
    permissions: permissions::Permissions,
    interactions: interactions::Interactions,
    ai_context: ai_context::AiContext,
    models: ai_models::Models,
    sidebar: ai_sidebar::Sidebar,
    vault_data: vault_data::VaultData,
    vault_hosts: vault_hosts::VaultHosts,
    files: files::Files,
    extensions: extensions::Extensions,
    connections: connections::Connections,
    importers: importers::Importers,
    sync_providers: sync_providers::SyncProviders,
    leases: leases::Leases,
    authentication: authentication::Authentication,
    network: network::Network,
    byte_streams: byte_streams::ByteStreams,
    sync_secrets: secrets::SyncSecrets,
    scopes: setting_scopes::ScopeCatalogs,
    providers: terminal_providers::Providers,
    logs: logs::Logs,
    native: native::Native,
    views: views::Views,
    context_keys: Mutex<Map<String, Value>>,
    badges: crate::plugin_view_badges::ViewBadges,
    started: AtomicBool,
    renderer_attached: AtomicBool,
    host_background: AtomicBool,
}

#[derive(Clone, Copy)]
pub(crate) enum OwnerExit { PageLoad, Destroyed }

impl Plugins {
    pub(crate) fn load(app: &AppHandle) -> Result<Self, String> {
        let directory = app.path().app_data_dir().map_err(error)?.join("plugins");
        let host = Self {
            store: PackageStore::open(
                directory.clone(),
                app.package_info().version.to_string(),
                vec![
                    "desktop.native".into(),
                    "appearance.theme-packs".into(),
                    "views.host-drawn".into(),
                    "views.vault-pages".into(),
                    "views.terminal-sidebar".into(),
                    "views.badges".into(),
                    "host.interactions".into(),
                    "commands.interactive".into(),
                    "terminal.selection-sharing".into(),
                    "terminal.input-drafts".into(),
                    "context.selected-read".into(),
                    "ai.model-invocation".into(),
                    "ai.sidebar-tools".into(),
                    "vault.snippets".into(),
                    "vault.host-actions".into(),
                    "workspace.tabs".into(),
                    "network.byte-streams".into(),
                    "network.host-byte-streams".into(),
                ],
            )?,
            data: directory.join("guest-data"),
            guests: Mutex::default(),
            mutation: tokio::sync::Mutex::default(),
            io: Mutex::default(),
            environment: Mutex::new(Value::Null),
            permissions: permissions::Permissions::default(),
            interactions: interactions::Interactions::default(),
            ai_context: ai_context::AiContext::default(),
            models: ai_models::Models::default(),
            sidebar: ai_sidebar::Sidebar::default(),
            vault_data: vault_data::VaultData::default(),
            vault_hosts: vault_hosts::VaultHosts::default(),
            files: files::Files::default(),
            extensions: extensions::Extensions::default(),
            connections: connections::Connections::default(),
            importers: importers::Importers::default(),
            sync_providers: sync_providers::SyncProviders::default(),
            leases: leases::Leases::default(),
            authentication: authentication::Authentication::default(),
            network: network::Network::default(),
            byte_streams: byte_streams::ByteStreams::default(),
            sync_secrets: secrets::SyncSecrets::default(),
            scopes: setting_scopes::ScopeCatalogs::default(),
            providers: terminal_providers::Providers::default(),
            logs: logs::Logs::load(&directory),
            native: native::Native::default(),
            views: views::Views::default(),
            context_keys: Mutex::default(),
            badges: crate::plugin_view_badges::ViewBadges::default(),
            started: AtomicBool::new(false),
            renderer_attached: AtomicBool::new(false),
            host_background: AtomicBool::new(false),
        };
        // Store lock acquired, no live guests yet. Snapshot only previous runs.
        if let Ok(cache) = app.path().app_cache_dir() {
            crate::webview_profile::recover_plugin_cache(&cache.join("plugin-runtime"));
        }
        Ok(host)
    }

    /// A login item is a request to restore one approved binding, never a
    /// blanket grant to run installed plugins before their renderer exists.
    pub(crate) fn start_background_host(app: &AppHandle) -> bool {
        let Some(host) = app.try_state::<Self>() else { return false };
        if !host.has_host_binding() { return false; }
        host.host_background.store(true, Ordering::Release);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let host = app.state::<Self>();
            let _mutation = host.mutation.lock().await;
            if host.renderer_attached.load(Ordering::Acquire)
                || !host.host_background.load(Ordering::Acquire)
                || app.state::<AppLock>().require_unlocked().is_err() {
                return;
            }
            if let Ok(Some(plugin)) = host.store.get(native::TD_HOST) {
                host.restore_desktops(&app, &[plugin]).await;
            }
        });
        true
    }

    pub(crate) fn renderer_ready(app: &AppHandle) {
        let Some(host) = app.try_state::<Self>() else {
            return;
        };
        host.renderer_attached.store(true, Ordering::Release);
        Self::start_ready(app, false);
    }

    pub(crate) fn resume_after_unlock(app: &AppHandle) {
        // The app lock may still be held by the password or Hello callback.
        // Recheck it in the task, then restore only opted-in listeners.
        if app.try_state::<Self>().is_some() {
            Self::start_ready(app, true);
        }
    }

    fn start_ready(app: &AppHandle, unlocked: bool) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let host = app.state::<Self>();
            let _mutation = host.mutation.lock().await;
            if !host.renderer_attached.load(Ordering::Acquire)
                || app.state::<AppLock>().require_unlocked().is_err()
            {
                return;
            }
            let started = host.started.swap(true, Ordering::AcqRel);
            if started && !unlocked {
                return;
            }
            if let Ok(plugins) = host.store.list() {
                host.restore_desktops(&app, &plugins).await;
                if started {
                    return;
                }
                for plugin in plugins.into_iter().filter(startup_plugin) {
                    if let Err(error) = host.ensure(&app, plugin.clone()).await {
                        let _ = app.emit(
                            "netcatty:plugins:status-error",
                            json!({"pluginId":plugin.id,"error":error}),
                        );
                    }
                }
            }
        });
    }

    pub(crate) fn close_windows(app: &AppHandle) {
        if let Some(host) = app.try_state::<Self>() {
            host.host_background.store(false, Ordering::Release);
            host.renderer_attached.store(false, Ordering::Release);
            host.started.store(false, Ordering::Release);
            host.native.stop(None);
            host.permissions.cancel_all();
            host.interactions.cancel(None);
            host.release_plugin_ai(app, None);
            host.sidebar.clear(app, None);
            host.ai_context.link.ready(false);
            host.vault_data.ready(false);
            host.vault_hosts.clear(None);
            host.extensions.close(None);
            host.importers.close(None);
            host.sync_providers.close(None);
            host.leases.release(None);
            host.network.clear(None);
            host.byte_streams.release(None, None);
            host.sync_secrets.clear(None);
            host.connections.close(None, None);
            host.files.close(None);
            host.views.close_where(app, |_, _| true, "shutdown");
            let guests = std::mem::take(&mut *host.guests.lock().unwrap());
            for guest in guests.into_values() {
                guest.close();
            }
        }
    }

    pub(crate) fn close_owner(app: &AppHandle, label: &str, reason: OwnerExit) {
        if let Some(host) = app.try_state::<Self>() {
            host.native.close_settings(label, reason);
            host.permissions.ready(label, false);
            host.extensions.close(Some(label));
            host.importers.close(Some(label));
            host.sync_providers.close(Some(label));
            host.connections.close(Some(label), None);
            host.byte_streams.release(None, Some(label));
            host.scopes.close(app, Some(label));
            host.vault_data.cancel(Some(label));
            if label == "main" {
                host.byte_streams.release(None, None);
                host.interactions.ready(false);
                host.release_plugin_ai(app, None);
                host.ai_context.link.ready(false);
                host.vault_data.ready(false);
                host.vault_hosts.clear(None);
                host.leases.release(None);
            }
            host.providers.close_owner(label);
            host.views
                .close_where(app, |owner, _| owner == label, "owner-closed");
        }
    }

    pub(crate) fn lock(app: &AppHandle) {
        if let Some(host) = app.try_state::<Self>() {
            host.native.stop(None);
            host.permissions.cancel_all();
            host.scopes.close(app, None);
            host.interactions.cancel(None);
            host.release_plugin_ai(app, None);
            host.sidebar.clear(app, None);
            host.vault_data.cancel(None);
            host.vault_hosts.clear(None);
            host.extensions.close(None);
            host.leases.release(None);
            host.sync_secrets.clear(None);
            host.importers.close(None);
            host.sync_providers.close(None);
            host.connections.close(None, None);
            host.byte_streams.release(None, None);
            host.files.close(None);
            host.views.close_where(app, |_, _| true, "app-locked");
            if host.badges.clear_all() {
                host.emit_badges(app, true);
            }
        }
    }

    pub(crate) fn hide_main(app: &AppHandle) {
        if let Some(host) = app.try_state::<Self>() {
            host.release_plugin_ai(app, None);
            host.interactions.cancel(None);
            host.vault_hosts.clear(None);
        }
    }

    async fn ensure(&self, app: &AppHandle, plugin: InstalledPlugin) -> Result<Arc<Guest>, String> {
        app.state::<AppLock>().require_unlocked()?;
        if plugin.manifest["main"]["native"].is_object() {
            return Err("Native desktop extensions require explicit launch".into());
        }
        if !plugin.enabled {
            return Err("Plugin is disabled".into());
        }
        if let Some(guest) = self.guests.lock().unwrap().get(&plugin.id).cloned() {
            return Ok(guest);
        }
        let package = self.store.open_active(&plugin.id)?;
        let features = self.store.compatibility(&plugin.manifest).enabled_features;
        let id = plugin.id.clone();
        let environment = self.environment.lock().unwrap().clone();
        let guest = Arc::new(Guest::start(app, plugin, package, environment, features).await?);
        if !self.started.load(Ordering::Acquire) && app.get_webview_window("main").is_none() {
            return Err("The plugin host is shutting down".into());
        }
        self.guests.lock().unwrap().insert(id, guest.clone());
        Ok(guest)
    }

    async fn stop(&self, app: &AppHandle, id: &str) -> Result<(), String> {
        self.stop_runtime(app, id, false).await
    }

    async fn stop_runtime(&self, app: &AppHandle, id: &str, replacing_host: bool) -> Result<(), String> {
        self.native.stop_and_wait(id).await;
        // Finish revoking every resource even if local storage is read-only.
        let standby = if replacing_host { Ok(()) } else { self.clear_desktop_standby(app, id) };
        self.permissions.revoke(id);
        self.interactions.cancel(Some(id));
        self.release_plugin_ai(app, Some(id));
        self.sidebar.clear(app, Some(id));
        self.vault_hosts.clear(Some(id));
        self.connections.close(None, Some(id));
        self.leases.release(Some(id));
        self.network.clear(Some(id));
        self.byte_streams.release(Some(id), None);
        self.files.close(Some(id));
        self.providers.remove_plugin(id);
        self.views
            .close_where(app, |_, plugin| plugin == id, "runtime-stopped");
        self.context_keys
            .lock()
            .unwrap()
            .retain(|key, _| assert_key(id, key).is_err());
        if self.badges.clear_plugin(id) {
            self.emit_badges(app, false);
        }
        let guest = self.guests.lock().unwrap().remove(id);
        if let Some(guest) = guest {
            guest.stop().await;
        }
        standby?;
        self.ensure_native_stopped(id)
    }

    fn installed(&self, plugin: InstalledPlugin) -> Value {
        let running = self.guests.lock().unwrap().contains_key(&plugin.id);
        let mut detail = json!(plugin);
        if plugin.manifest["main"]["native"].is_object() {
            detail["runtime"] = self.native.status(&plugin.id);
            detail["capabilityHistory"] = self.store.capability_history(&plugin.id).unwrap_or_default();
            detail["otherVersions"] = json!(self.store.older_versions(&plugin.id).unwrap_or_default());
        }
        if running {
            detail["runtime"] =
                json!({"status":"running","kind":"browser","lastError":null,"quarantinedAt":null});
        }
        detail
    }

    async fn guest_call(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        peer: &Arc<runtime::Peer>,
        method: &str,
        params: &Value,
    ) -> Result<Value, GuestError> {
        let runtime = peer.label();
        app.state::<AppLock>().require_unlocked()?;
        let current = self
            .store
            .get(&plugin.id)?
            .filter(|record| record.enabled && record.archive_sha256 == plugin.archive_sha256)
            .ok_or("Plugin activation was revoked")?;
        match method {
            "ai.registerTools" | "ai.setContext" | "ai.openSidebar" | "ai.closeSidebar" => {
                self.sidebar_operation(app, &current, method, params).await.map_err(Into::into)
            }
            "ai.openChat" | "ai.startTurn" | "ai.readTurn" | "ai.stopTurn" | "ai.closeChat" => {
                self.model_operation(app, &current, runtime, method, params).await.map_err(Into::into)
            }
            "context.selected.list" | "context.selected.read" => {
                self.context_operation(app, &current, runtime, method, params).await.map_err(Into::into)
            }
            "vault.selectHosts" | "vault.requestHostDraft" | "vault.requestConnect" => {
                let mut request = params.clone();
                let fields = request.as_object_mut().ok_or("Invalid Vault host action")?;
                fields.insert("kind".into(), json!(method));
                self.interact(app, &current, runtime, &request).await.map_err(Into::into)
            }
            "vault.resolveHostBindings" | "vault.revokeHostBinding" => {
                self.vault_binding_request(app, &current, runtime, method, params).await.map_err(Into::into)
            }
            "vault.listGroups" | "vault.updateHostNotes" | "vault.updateHostTags"
            | "snippets.list" | "snippets.get" | "snippets.save"
            | "snippets.delete" | "terminals.listSessions" | "terminals.readScreen"
            | "workspace.listTabs" | "workspace.focusTab" => {
                self.vault_data_request(app, &current, runtime, method, params).await.map_err(Into::into)
            }
            "credentials.createLease" => self.create_lease(app, &current, runtime, params).await.map_err(Into::into),
            "network.request" => self.network_request(app, &current, runtime, params).await.map_err(Into::into),
            "network.stream.connect" | "network.stream.connectViaHost" | "network.stream.attach" | "network.stream.close" | "network.stream.upgradeTls" => {
                self.byte_stream_request(app, &current, peer, method, params).await
            }
            "secrets.get" | "secrets.getPlaintext" | "secrets.set" | "secrets.delete" => {
                self.secret_request(app, &current, method, params).await.map_err(Into::into)
            }
            "ui.openFile" | "ui.saveFile" | "ui.readFileHandle" | "ui.writeFileHandle" | "ui.closeFileHandle"
            | "ui.bindFileHandle" | "ui.reopenFileHandle" | "ui.revokeFileBinding" => {
                self.file_request(app, &current, runtime, method, params).await.map_err(Into::into)
            }
            "ui.interact" if !params["kind"].as_str().is_some_and(|kind| kind.starts_with("network.stream.")) => {
                self.interact(app, &current, runtime, params).await.map_err(Into::into)
            }
            "views.setBadge" => {
                self.authorize(
                    app,
                    "main",
                    &current,
                    "views",
                    "Update a plugin view badge",
                    None,
                )
                .await?;
                if app.get_webview_window(runtime).is_none() {
                    return Err("Plugin activation was revoked".into());
                }
                if self
                    .badges
                    .set(&current, runtime, params, false)
                    .map_err(|error| GuestError {
                        code: error.code,
                        message: error.message,
                    })?
                {
                    if app.state::<AppLock>().require_unlocked().is_err()
                        || app.get_webview_window(runtime).is_none()
                    {
                        self.badges.release_runtime(runtime);
                    } else {
                        self.emit_badges(app, false);
                    }
                }
                Ok(Value::Null)
            }
            "log.write" => {
                self.logs.diagnostic(&current, params);
                Ok(Value::Null)
            }
            "contextKeys.set" => {
                let key = field(params, "key")?;
                assert_key(&current.id, key)?;
                let value = params
                    .get("value")
                    .ok_or("Plugin Context Key requires a value")?;
                self.context_keys
                    .lock()
                    .unwrap()
                    .insert(key.to_owned(), value.clone());
                let _ = app.emit(
                    "netcatty:plugins:contributions-changed",
                    json!({"reason":"context-keys-change","pluginId":current.id}),
                );
                Ok(Value::Null)
            }
            "storage.get" | "storage.set" | "storage.delete" | "storage.keys" => {
                self.authorize(
                    app,
                    "main",
                    &current,
                    "storage",
                    "Access plugin storage",
                    None,
                )
                .await?;
                self.storage(&current, method, params).map_err(Into::into)
            }
            "settings.get" => {
                self.authorize(
                    app,
                    "main",
                    &current,
                    "settings.read",
                    "Read plugin settings",
                    None,
                )
                .await?;
                let id = field(params, "settingId")?;
                let setting = setting(&current, id)?;
                let scope = field(setting, "scope")?;
                let selected = setting_scopes::scope_id(scope, &params["scopeId"])?;
                if setting["secret"] == true {
                    let key = secrets::setting_key(id, scope, selected);
                    return Ok(match self.secret_reference(&current, &key)? {
                        Some(reference) => json!({"found": true, "value": reference}),
                        None => json!({"found": false}),
                    });
                }
                let key = setting_scopes::storage_key(id, scope, selected);
                let values = self.read_values(&self.file(&current, "settings"))?;
                match values.get(&key).or_else(|| setting.get("default")) {
                    Some(value) => Ok(json!({"found":true,"value":value})),
                    None => Ok(json!({"found":false})),
                }
            }
            "settings.update" => {
                self.authorize(app, "main", &current, "settings.write", "Update plugin settings", None).await?;
                let id = field(params, "settingId")?;
                let value = params.get("value").ok_or("Setting value is required")?;
                self.update_setting(app, &current, id, Some(value), &params["scopeId"], "plugin").map_err(Into::into)
            }
            _ => Err("Plugin host operation is unavailable or permission was not granted".into()),
        }
    }

    fn storage(
        &self,
        plugin: &InstalledPlugin,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let _io = self.io.lock().unwrap();
        let file = self.file(plugin, "storage");
        let mut values = self.read_values(&file)?;
        if method == "storage.keys" {
            let prefix = params["prefix"].as_str().unwrap_or_default();
            return Ok(
                json!({"keys":values.keys().filter(|key| key.starts_with(prefix)).collect::<Vec<_>>() }),
            );
        }
        let key = field(params, "key")?;
        if key.encode_utf16().count() > 256 || key.contains('\0') {
            return Err("Invalid plugin storage key".into());
        }
        match method {
            "storage.get" => {
                return Ok(match values.get(key) {
                    Some(value) => json!({"found":true,"value":value}),
                    None => json!({"found":false}),
                });
            }
            "storage.set" => {
                let value = params
                    .get("value")
                    .ok_or("Plugin storage value is required")?;
                values.insert(key.to_owned(), value.clone());
            }
            _ => {
                values.remove(key);
            }
        }
        self.write_values(&file, &values)?;
        Ok(Value::Null)
    }

    fn update_setting(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        id: &str,
        value: Option<&Value>,
        scope_id: &Value,
        source: &str,
    ) -> Result<Value, String> {
        let setting = setting(plugin, id)?;
        let scope = field(setting, "scope")?;
        let selected = setting_scopes::scope_id(scope, scope_id)?;
        let key = setting_scopes::storage_key(id, scope, selected);
        if let Some(value) = value {
            crate::plugins::package::validate_setting_value(setting, value)?;
        } else if setting["required"] == true && setting.get("default").is_none() {
            return Err("Plugin setting is required".into());
        }
        if setting["secret"] == true {
            let secret = secrets::setting_key(id, scope, selected);
            self.write_secret(app, plugin, &secret, value.and_then(Value::as_str))?;
        } else {
            let _io = self.io.lock().unwrap();
            let path = self.file(plugin, "settings");
            let mut values = self.read_values(&path)?;
            if let Some(value) = value { values.insert(key, value.clone()); }
            else { values.remove(&key); }
            self.write_values(&path, &values)?;
            self.record_sidecar(plugin, setting, id, scope, selected, value)?;
        }
        let reason = if value.is_some() { "setting-updated" } else { "setting-reset" };
        let _ = app.emit("netcatty:plugins:contributions-changed", json!({"reason": reason, "pluginId": plugin.id}));
        if let Some(guest) = self.guests.lock().unwrap().get(&plugin.id) {
            let _ = guest.notify("plugin.settings.changed", json!({"settingId": id, "scope": scope, "scopeId": selected, "source": source}));
        }
        Ok(json!({"restartRequired":setting["restartRequired"] == true}))
    }

    fn file(&self, plugin: &InstalledPlugin, name: &str) -> PathBuf {
        self.data.join(format!("{}-{name}.json", plugin.id))
    }

    fn read_values(&self, path: &Path) -> Result<BTreeMap<String, Value>, String> {
        match fs::File::open(path) {
            Ok(file) => {
                use std::io::Read;
                let mut bytes = Vec::new();
                file.take(MAX_DATA as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(error)?;
                if bytes.len() > MAX_DATA {
                    return Err("Plugin storage quota exceeded".into());
                }
                serde_json::from_slice(&bytes).map_err(error)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn write_values(&self, path: &Path, values: &BTreeMap<String, Value>) -> Result<(), String> {
        use std::io::Write;
        let bytes = serde_json::to_vec(values).map_err(error)?;
        if bytes.len() > MAX_DATA {
            return Err("Plugin storage quota exceeded".into());
        }
        fs::create_dir_all(&self.data).map_err(error)?;
        let mut staged = tempfile::NamedTempFile::new_in(&self.data).map_err(error)?;
        staged.write_all(&bytes).map_err(error)?;
        staged.as_file().sync_all().map_err(error)?;
        staged.persist(path).map_err(error)?;
        Ok(())
    }

    fn contributions(&self, request: &Value) -> Result<Value, String> {
        let locale = request["locale"].as_str().unwrap_or("en");
        let context = self.context(&request["context"]);
        let platform = request["platform"].as_str().unwrap_or("win32");
        let mut contributions = Vec::new();
        for plugin in self
            .store
            .list()?
            .into_iter()
            .filter(|plugin| plugin.enabled)
        {
            let manifest = &plugin.manifest;
            let items = &manifest["contributes"];
            let commands: Vec<_> = array(&items["commands"])
                .iter()
                .map(|item| {
                    let mut entry =
                        localized_entry(item, locale, &["title", "description", "category"]);
                    entry["enabled"] = json!(evaluate(&item["enablement"], &context));
                    entry
                })
                .collect();
            let keybindings: Vec<_> = array(&items["keybindings"])
                .iter()
                .map(|item| {
                    let mut entry = item.clone();
                    let enabled = evaluate(&item["when"], &context)
                        && commands
                            .iter()
                            .find(|command| command["id"] == item["command"])
                            .is_none_or(|command| command["enabled"] == true);
                    entry["enabled"] = json!(enabled);
                    entry
                })
                .collect();
            let menus: Vec<_> = array(&items["menus"])
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let command = commands.iter().find(|entry| entry["id"] == item["command"]);
                    let mut entry = localized_entry(item, locale, &["title"]);
                    if entry.get("title").is_none() {
                        entry["title"] = command.map_or_else(
                            || item["command"].clone(),
                            |command| command["title"].clone(),
                        );
                    }
                    entry["id"] = json!(format!("{}:menu:{index}", plugin.id));
                    let menu_context = item["location"]
                        .as_str()
                        .and_then(|location| request["menuContexts"].get(location))
                        .map_or_else(|| context.clone(), |extra| self.context(extra));
                    entry["visible"] = json!(evaluate(&item["when"], &menu_context));
                    let command_enabled = command
                        .is_none_or(|command| evaluate(&command["enablement"], &menu_context));
                    entry["enabled"] =
                        json!(evaluate(&item["enablement"], &menu_context) && command_enabled);
                    if let Some(checked) = item.get("checked") {
                        entry["checked"] = json!(evaluate(checked, &menu_context));
                    }
                    if item["showKeybinding"] != false
                        && let Some(shortcut) = keybindings
                            .iter()
                            .find(|keybinding| {
                                keybinding["command"] == item["command"]
                                    && keybinding["enabled"] == true
                            })
                            .and_then(|keybinding| platform_keybinding(keybinding, platform))
                            .filter(|shortcut| accelerator(shortcut).is_some())
                    {
                        entry["shortcut"] = json!(shortcut);
                    }
                    entry
                })
                .collect();
            let values = self.read_values(&self.file(&plugin, "settings"))?;
            let secrets = self.read_values(&self.file(&plugin, "secrets"))?;
            let settings: Vec<_> = array(&items["settings"])
                .iter()
                .map(|item| {
                    let mut entry = localized_entry(
                        item,
                        locale,
                        &["label", "description", "group", "placeholder"],
                    );
                    let scope = item["scope"].as_str().unwrap_or("application");
                    let selected = setting_scopes::scope_id(scope, &request["scopeIds"][scope]).ok();
                    entry["scopeId"] = json!(selected);
                    entry["visible"] = json!(evaluate(&item["when"], &context));
                    let saved = item["id"].as_str().zip(selected)
                        .and_then(|(id, selected)| values.get(&setting_scopes::storage_key(id, scope, selected)));
                    if let Some(options) = item["options"].as_array() {
                        entry["options"] = json!(options.iter().map(|option| localized_entry(option, locale, &["label", "description"])).collect::<Vec<_>>());
                    }
                    if item["secret"] == true {
                        let configured = item["id"].as_str().zip(selected).is_some_and(|(id, selected)| {
                            secrets.contains_key(&secrets::setting_key(id, scope, selected))
                        });
                        entry["configured"] = json!(configured);
                    } else {
                        entry["configured"] = json!(saved.is_some_and(|value| !value.is_null()));
                        if let Some(value) = saved.or_else(|| item.get("default")) { entry["value"] = value.clone(); }
                    }
                    entry
                })
                .collect();
            let views: Vec<_> = array(&items["views"])
                .iter()
                .map(|item| {
                    let mut entry = localized_entry(item, locale, &["title"]);
                    entry["visible"] = json!(evaluate(&item["when"], &context));
                    entry
                })
                .collect();
            contributions.push(json!({"id":plugin.id,"version":plugin.active_version,
                "displayName":localize(manifest.get("displayName").unwrap_or(&manifest["name"]),locale),
                "description":localize(&manifest["description"],locale),
                "commands":commands,"menus":menus,"keybindings":keybindings,"settings":settings,"views":views}));
        }
        Ok(json!({"locale":locale,"plugins":contributions}))
    }

    fn context(&self, extra: &Value) -> Value {
        let mut context = extra.as_object().cloned().unwrap_or_default();
        context.extend(self.context_keys.lock().unwrap().clone());
        Value::Object(context)
    }

    fn emit_badges(&self, app: &AppHandle, locked: bool) {
        let _ = app.emit(
            "netcatty:plugins:view-badges-changed",
            self.badges.list(locked),
        );
    }
}

#[tauri::command]
pub(crate) async fn commit_plugin_host_stream(
    window: WebviewWindow,
    response: Value,
    connection_options: crate::ssh::SshOptions,
    output: tauri::ipc::Channel<crate::terminal::TerminalEvent>,
) -> Result<Value, String> {
    if window.label() != "main" || response["action"] != "commit" {
        return Err("Reviewed host connection is unavailable".into());
    }
    window.state::<AppLock>().require_unlocked()?;
    window.state::<Plugins>().interactions
        .commit_stream(&response, connection_options, output).await
}

#[tauri::command]
pub(crate) async fn plugins_request(
    window: WebviewWindow,
    op: String,
    request: Value,
) -> Result<Value, String> {
    if !matches!(window.label(), "main" | "settings")
        && !window.label().starts_with("session-window-")
    {
        return Err("This window cannot manage plugin packages".into());
    }
    let app = window.app_handle();
    let Some(host) = app.try_state::<Plugins>() else {
        return if op == "status" {
            Ok(json!({"available":false,"experimental":true}))
        } else {
            Err("Plugin host is unavailable".into())
        };
    };
    if op == "status" {
        return Ok(json!({"available":true,"experimental":true}));
    }
    if op == "permissionReady" {
        return Ok(json!(
            host.permissions
                .ready(window.label(), request["ready"] == true)
        ));
    }
    if op == "vaultDataReady" {
        if window.label() != "main" {
            return Err("Untrusted Vault data window".into());
        }
        host.vault_data.ready(request["ready"].as_bool().ok_or("Invalid Vault data readiness")?);
        return Ok(json!(true));
    }
    if op == "aiHostReady" {
        if window.label() != "main" { return Err("Untrusted AI host window".into()); }
        let ready = request["ready"].as_bool().ok_or("Invalid AI host readiness")?;
        if !ready { host.release_plugin_ai(app, None); }
        host.ai_context.link.ready(ready);
        return Ok(json!(true));
    }
    if op == "viewBadges" {
        return Ok(host
            .badges
            .list(app.state::<AppLock>().require_unlocked().is_err()));
    }
    if op == "getScopeCatalog" {
        return Ok(host.scopes.current());
    }
    if op == "aiSidebarState" {
        return Ok(if app.state::<AppLock>().require_unlocked().is_ok() { host.sidebar.snapshot() }
            else { json!({"contexts":[],"tools":[]}) });
    }
    app.state::<AppLock>().require_unlocked()?;
    match op.as_str() {
        "aiSidebarInvokeTool" => return host.invoke_sidebar_tool(&window, &request).await,
        "aiHostResponse" => {
            if window.label() != "main" || !window.is_visible().unwrap_or(false) { return Err("Untrusted AI host window".into()); }
            return Ok(json!(host.ai_context.link.respond(&request)?));
        }
        "vaultDataResponse" => {
            if window.label() != "main" {
                return Err("Untrusted Vault data window".into());
            }
            return Ok(json!(host.vault_data.respond(&request)?));
        }
        "extensionProviders" => return host.list_extensions(&request),
        "authenticationResponse" => return host.authentication.reply(&window, &request),
        "credentialCatalog" => {
            if !matches!(window.label(), "main" | "settings") { return Err("Untrusted Vault credential catalog sender".into()); }
            return host.leases.catalog(&request["entries"]);
        }
        "extensionInvoke" => return host.extension_invoke(&window, &request).await,
        "importerSelect" => return host.select_import_file(window.clone()).await,
        "importerRelease" => return Ok(json!(host.importers.release(window.label(), field(&request, "selectionToken")?))),
        "importerDetect" => return host.detect_importer(&window, &request).await,
        "importerParse" => return host.parse_importer(&window, &request).await,
        "extensionCancel" => {
            let id = field(&request, "requestId")?;
            let active = host.extensions.cancel(window.label(), id);
            return Ok(json!(host.sync_providers.cancel(window.label(), id) || active));
        }
        "syncProvider" => return host.sync_request(&window, field(&request, "operation")?, &request).await,
        "syncPutSecret" | "syncDeleteSecrets" | "syncRestoreSecrets" => return host.sync_secret_request(app, &op, &request),
        "setScopeCatalog" => {
            host.scopes.set(app, window.label(), &request)?;
            return Ok(Value::Null);
        }
        "permissionResponse" => {
            return Ok(json!(host.permissions.answer(window.label(), &request)?));
        }
        "terminalProviders" | "terminalProvide" | "terminalCancel" | "terminalSessionEvent" => {
            return host
                .providers_request(app, window.label(), &op, &request)
                .await;
        }
        "logStatus" | "logConfigure" | "logOpen" | "logExport" | "logClear" => {
            return host.logs.request(window.clone(), &op, &request).await;
        }
        "viewOpen" | "viewPrewarm" | "viewClose" | "viewEvent" | "viewResource" => {
            return host.view_handler(app, window.label(), &op, &request).await;
        }
        "permissions" => {
            let plugin = host
                .store
                .get(field(&request, "pluginId")?)?
                .ok_or("Plugin is not installed")?;
            return host.permission_snapshot(&plugin);
        }
        "interactionReady" | "interactionResponse" => {
            if window.label() != "main" { return Err("Untrusted host interaction window".into()); }
            if op == "interactionReady" {
                let ready = request["ready"].as_bool().ok_or("Invalid interaction readiness")?;
                return Ok(json!(host.interactions.ready(ready)));
            }
            return host.interactions.respond(&request);
        }
        "terminalTarget" => {
            if window.label() != "main" { return Err("Untrusted selected terminal window".into()); }
            return Ok(json!(host.interactions.select(&request)?));
        }
        "list" => {
            return Ok(json!(
                host.store
                    .list()?
                    .into_iter()
                    .map(|plugin| host.installed(plugin))
                    .collect::<Vec<_>>()
            ));
        }
        "contributions" => return host.contributions(&request),
        "brandIcon" | "contributionIcon" => {
            return host.package_icon(&request, op == "contributionIcon");
        }
        "themes" => return crate::plugin_themes::catalog(&host.store),
        "sourceBinding" => {
            return Ok(json!(
                host.store.source_binding(field(&request, "pluginId")?)?
            ));
        }
        "environment" => {
            *host.environment.lock().unwrap() = request.clone();
            for guest in host.guests.lock().unwrap().values() {
                let _ = guest.notify("plugin.environment.changed", request.clone());
            }
            return Ok(Value::Null);
        }
        _ => {}
    }
    let _mutation = host.mutation.lock().await;
    app.state::<AppLock>().require_unlocked()?;
    let result = match op.as_str() {
        "native" => host.native_action(app, &request, window.label()).await?,
        "collectSidecars" => return host.collect_sidecars(),
        "applySidecars" => return host.apply_sidecars(app, &request),
        "permissionMode" => {
            let plugin = host
                .store
                .get(field(&request, "pluginId")?)?
                .ok_or("Plugin is not installed")?;
            let result = host.set_permission(&plugin, &request)?;
            host.release_plugin_ai(app, Some(&plugin.id));
            if request["permission"] == "ai.invoke" { host.sidebar.clear(app, Some(&plugin.id)); }
            result
        }
        "applyTheme" => crate::plugin_themes::apply(&host.store, &request)?,
        "resetSource" => {
            let id = field(&request, "pluginId")?;
            let expected = field(&request, "expectedSourceId")?;
            if host.store.get(id)?.is_some() {
                return Err("Uninstall the plugin before changing source".into());
            }
            let source = host.store.source_binding(id)?
                .filter(|source| source.id == expected)
                .ok_or("Plugin source changed; review the reset again")?;
            host.stop(app, id).await?;
            host.sync_secrets.clear(Some(id));
            host.store.reset_source(id, expected, || {
                let _guard = host.io.lock().map_err(error)?;
                host.clear_native(id)?;
                host.clear_sidecars(id, &source)?;
                for path in [host.vault_source_binding_path(id, &source.id), host.byte_stream_grants_path(id, &source.id)] {
                    match fs::remove_file(path) {
                        Ok(()) => {},
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                        Err(error) => return Err(error.to_string()),
                    }
                }
                for key in ["settings", "storage", "permissions", "file-bindings", "secrets", "sync-provider-bindings"] {
                    let path = host.data.join(format!("{id}-{key}.json"));
                    match fs::remove_file(path) {
                        Ok(()) => {},
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                        Err(error) => return Err(error.to_string()),
                    }
                }
                Ok(())
            })?;
            Value::Null
        }
        "previewLocal" if matches!(window.label(), "main" | "settings") => {
            let path = PathBuf::from(field(&request, "archivePath")?);
            let inspection = host.store.preview_local(&path)?.inspection;
            host.store.supports(&inspection.manifest)?;
            return Ok(json!({"manifest":inspection.manifest,"archiveSha256":inspection.archive_sha256}));
        }
        "install" => {
            let path = PathBuf::from(field(&request, "archivePath")?);
            let previous = host.store.list()?;
            let plugin = host.store.install(
                &path,
                InstallOptions {
                    enable: request["enable"].as_bool(),
                    expected_package: match request.get("reviewed") {
                        Some(reviewed) => Some(crate::plugins::store::ExpectedPackage {
                            sha256: field(reviewed, "archiveSha256")?.to_owned(),
                            manifest: reviewed["manifest"].clone(),
                        }),
                        None => None,
                    },
                    ..Default::default()
                },
            )?;
            if plugin.manifest["main"]["native"].is_object()
                && previous.iter().any(|old| {
                    old.id == plugin.id && old.archive_sha256 == plugin.archive_sha256
                })
            {
                return Ok(host.installed(plugin));
            }
            // Importing a signed replacement disables execution until its
            // permissions are reviewed again. Keep the user's listener choice
            // only across revisions of the same Host extension.
            let replacing_host = previous.iter().any(|old|
                native::replacing_host(old, &plugin));
            host.stop_runtime(app, &plugin.id, replacing_host).await?;
            if startup_plugin(&plugin)
                && let Err(error) = start_or_disable(&host, app, &plugin).await
            {
                if let Some(previous) = previous.iter().find(|old| {
                    old.id == plugin.id
                        && old.enabled
                        && old.active_version != plugin.active_version
                }) && let Ok(restored) = host.store.restore_active_version(
                    &plugin.id,
                    &plugin.active_version,
                    &previous.active_version,
                ) && let Err(rollback) = start_or_disable(&host, app, &restored).await
                {
                    return Err(format!(
                        "{error}. The previous plugin version could not restart: {rollback}"
                    ));
                }
                return Err(error);
            }
            host.installed(plugin)
        }
        "enabled" | "revoke" => {
            let id = field(&request, "pluginId")?;
            let enabled = op == "enabled" && request["enabled"] == true;
            if enabled && host.store.get(id)?.is_some_and(|p| p.manifest["main"]["native"].is_object()) {
                return Err("请前往「设置 → 插件 → 桌面扩展」核对发布者并确认本机程序权限。".into());
            }
            let plugin = host.store.set_enabled(id, enabled)?;
            if !enabled {
                host.stop(app, id).await?;
            }
            if op == "revoke" {
                host.clear_vault_bindings(&plugin)?;
                host.clear_byte_stream_grants(&plugin)?;
            }
            if startup_plugin(&plugin) {
                start_or_disable(&host, app, &plugin).await?;
            }
            host.installed(plugin)
        }
        "restart" => {
            let plugin = host
                .store
                .get(field(&request, "pluginId")?)?
                .ok_or("Plugin is not installed")?;
            host.stop(app, &plugin.id).await?;
            host.ensure(app, plugin.clone()).await?;
            host.installed(plugin)
        }
        "uninstall" => {
            let id = field(&request, "pluginId")?;
            let installed = host.store.get(id)?;
            let remove_service = request.get("standbyArchiveSha256");
            if let Some(expected) = remove_service {
                native::verify_standby_removal(installed.as_ref(), window.label(), expected)?;
            }
            if installed.is_none() {
                return Ok(json!(false));
            }
            host.stop(app, id).await?;
            if remove_service.is_some() {
                host.remove_standby_service(app, id).await?;
                app.state::<AppLock>().require_unlocked()?;
            }
            if request["clearNative"] == true
                && installed.is_some_and(|p| p.manifest["main"]["native"].is_object()) {
                host.clear_native(id)?;
            }
            json!(host.store.uninstall(id)?)
        }
        "updateSetting" | "resetSetting" => {
            let plugin = host
                .store
                .get(field(&request, "pluginId")?)?
                .filter(|record| record.enabled)
                .ok_or("Plugin is not enabled")?;
            let value = if op == "updateSetting" {
                Some(request.get("value").ok_or("Setting value is required")?)
            } else {
                None
            };
            return host.update_setting(app, &plugin, field(&request, "settingId")?, value, &request["scopeId"], "host");
        }
        "command" => {
            let command = field(&request, "command")?;
            let context = host.context(&request["context"]);
            let plugin = host
                .store
                .list()?
                .into_iter()
                .find(|plugin| {
                    plugin.enabled
                        && declared(plugin, "commands")
                        && array(&plugin.manifest["contributes"]["commands"])
                            .iter()
                            .any(|item| {
                                item["id"] == command
                                    && evaluate(&item["enablement"], &context)
                            })
                })
                .ok_or("Plugin command is not enabled")?;
            let interactive = array(&plugin.manifest["contributes"]["commands"]).iter()
                .any(|item| item["id"] == command && item["interactive"] == true);
            let guest = host.ensure(app, plugin).await?;
            drop(_mutation);
            return guest.execute_command(json!({"command":command,"args":request["args"],"invocation":{"source":"host","context":request["context"]}}), interactive).await;
        }
        _ => return Err("Unknown plugin host operation".into()),
    };
    if op != "applyTheme" {
        let _ = app.emit(
            "netcatty:plugins:contributions-changed",
            json!({"reason":op}),
        );
    }
    if matches!(
        op.as_str(),
        "applyTheme" | "install" | "enabled" | "revoke" | "uninstall"
    ) {
        let _ = app.emit("netcatty:plugins:themes-changed", ());
    }
    Ok(result)
}

#[tauri::command]
pub(crate) async fn plugin_catalog_request(
    window: WebviewWindow,
    request: crate::plugin_catalog::Request,
) -> Result<Value, String> {
    use crate::{
        http_network_proxy::NetworkProxy,
        plugin_catalog::{PluginCatalog, Request},
        temp_dirs::TempDirs,
    };
    if !matches!(window.label(), "main" | "settings") {
        return Err("This window cannot manage plugin sources".into());
    }
    let app = window.app_handle();
    app.state::<AppLock>().require_unlocked()?;
    let catalog = app
        .try_state::<PluginCatalog>()
        .ok_or("Plugin catalog is unavailable")?;
    let host = app
        .try_state::<Plugins>()
        .ok_or("Plugin host is unavailable")?;
    let _mutation = if matches!(
        request,
        Request::Install { .. } | Request::GithubInstall { .. } | Request::RemoveSource { .. }
    ) {
        Some(host.mutation.lock().await)
    } else {
        None
    };
    app.state::<AppLock>().require_unlocked()?;
    let outcome = catalog
        .dispatch(
            window.label(),
            request,
            &host.store,
            &app.state::<NetworkProxy>(),
            &app.state::<TempDirs>(),
        )
        .await?;
    let mut stopped = Ok(());
    for id in &outcome.disabled_plugins {
        stopped = stopped.and(host.stop(app, id).await);
    }
    stopped?;
    if !outcome.disabled_plugins.is_empty() {
        let _ = app.emit(
            "netcatty:plugins:contributions-changed",
            json!({"reason":"source-change"}),
        );
        let _ = app.emit("netcatty:plugins:themes-changed", ());
    }
    if let Some(source) = outcome.changed_source {
        let _ = app.emit(
            "netcatty:plugins:catalog-changed",
            json!({"sourceId":source}),
        );
    }
    Ok(outcome.value)
}

async fn start_or_disable(
    host: &Plugins,
    app: &AppHandle,
    plugin: &InstalledPlugin,
) -> Result<(), String> {
    if let Err(error) = host.ensure(app, plugin.clone()).await {
        host.store.set_enabled(&plugin.id, false)?;
        return Err(error);
    }
    Ok(())
}

fn startup_plugin(plugin: &InstalledPlugin) -> bool {
    plugin.enabled
        && array(&plugin.manifest["activationEvents"])
            .iter()
            .any(|event| event == "onStartupFinished")
}

fn declared(plugin: &InstalledPlugin, capability: &str) -> bool {
    array(&plugin.manifest["permissions"]["required"])
        .iter()
        .any(|name| name == capability)
}

fn setting<'a>(plugin: &'a InstalledPlugin, id: &str) -> Result<&'a Value, String> {
    array(&plugin.manifest["contributes"]["settings"])
        .iter()
        .find(|item| item["id"] == id)
        .ok_or_else(|| "Plugin setting is unavailable".into())
}

fn localized_entry(item: &Value, locale: &str, fields: &[&str]) -> Value {
    let mut entry: Map<String, Value> = item.as_object().cloned().unwrap_or_default();
    for field in fields {
        if let Some(value) = entry.get_mut(*field) {
            *value = json!(localize(value, locale));
        }
    }
    Value::Object(entry)
}

fn localize<'a>(value: &'a Value, locale: &str) -> &'a str {
    value
        .as_str()
        .or_else(|| value[locale].as_str())
        .or_else(|| value[locale.split('-').next().unwrap_or(locale)].as_str())
        .or_else(|| value["en"].as_str())
        .or_else(|| value.as_object()?.values().find_map(Value::as_str))
        .unwrap_or_default()
}

fn field<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("Missing {key}"))
}
fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}
