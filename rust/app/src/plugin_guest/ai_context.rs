use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

use super::{InstalledPlugin, Plugins, array, extensions::validate, field, vault_data::VaultData};
use crate::app_lock::AppLock;

const LIFE: Duration = Duration::from_secs(300);

pub(super) struct AiContext {
    pub(super) link: VaultData,
    sources: Mutex<HashMap<String, Source>>,
}

impl Default for AiContext {
    fn default() -> Self {
        Self {
            link: VaultData::ai(),
            sources: Mutex::default(),
        }
    }
}

#[derive(Clone)]
struct Source {
    plugin: String,
    runtime: String,
    host_handle: String,
    summary: Value,
    expiry: Instant,
}

impl AiContext {
    pub(super) fn release(&self, app: &AppHandle, plugin: Option<&str>) {
        let mut sources = self.sources.lock().unwrap();
        let mut runtimes = std::collections::HashSet::new();
        sources.retain(|_, source| {
            if plugin.is_some_and(|id| id != source.plugin) {
                return true;
            }
            runtimes.insert(source.runtime.clone());
            false
        });
        drop(sources);
        for runtime in runtimes {
            self.link.cancel(Some(&runtime));
            self.link
                .notify_ai(app, &runtime, "runtime.release", json!({}));
        }
        if plugin.is_none() {
            self.link.cancel(None);
        }
    }

    fn selection(
        &self,
        plugin: &InstalledPlugin,
        runtime: &str,
        reference: &Value,
    ) -> Result<Source, String> {
        let handle = field(reference, "handle")?;
        self.sources
            .lock()
            .unwrap()
            .get(handle)
            .filter(|source| {
                source.plugin == plugin.id
                    && source.runtime == runtime
                    && source.expiry > Instant::now()
                    && source.summary["version"] == reference["version"]
            })
            .cloned()
            .ok_or("Selected context is unavailable".into())
    }
}

impl Plugins {
    pub(super) fn release_plugin_ai(&self, app: &AppHandle, plugin: Option<&str>) {
        self.ai_context.release(app, plugin);
        for runtime in self.models.release(plugin) {
            self.ai_context.link.cancel(Some(&runtime));
            self.ai_context
                .link
                .notify_ai(app, &runtime, "runtime.release", json!({}));
        }
    }

    pub(super) async fn assert_context_refs(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        refs: &[Value],
    ) -> Result<(), String> {
        for reference in refs {
            let source = self.ai_context.selection(plugin, runtime, reference)?;
            let current = self
                .ai_context
                .link
                .request(
                    app,
                    runtime,
                    "context.current",
                    json!({
                        "hostHandle":source.host_handle,"version":source.summary["version"],
                    }),
                )
                .await?;
            if current["current"] != true
                || self
                    .ai_context
                    .selection(plugin, runtime, reference)?
                    .host_handle
                    != source.host_handle
            {
                return Err("Selected context changed".into());
            }
        }
        Ok(())
    }

    pub(super) async fn context_operation(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        if !["required", "optional"].iter().any(|key| {
            array(&plugin.manifest["features"][*key])
                .iter()
                .any(|value| value == "context.selected-read")
        }) {
            return Err("Selected context feature was not negotiated".into());
        }
        let revision = self.permissions.revision(plugin);
        match method {
            "context.selected.list" => {
                validate("PluginAIEmptyParams", params)?;
                self.authorize(
                    app,
                    "main",
                    plugin,
                    "context.selected.list",
                    "List summaries of the current selected context",
                    None,
                )
                .await?;
                let result = self
                    .ai_context
                    .link
                    .request(app, runtime, "context.select", json!({}))
                    .await?;
                self.assert_ai_active(app, plugin, runtime, &revision)?;
                let items = result["items"]
                    .as_array()
                    .filter(|items| items.len() <= 5)
                    .ok_or("Invalid selected context list")?;
                let mut sources = self.ai_context.sources.lock().unwrap();
                let now = Instant::now();
                sources.retain(|_, source| source.runtime != runtime && source.expiry > now);
                if sources.len() + items.len() > 128 {
                    return Err("Selected context handle limit reached".into());
                }
                let mut output = Vec::new();
                for item in items {
                    let handle = Uuid::new_v4().to_string();
                    let summary = json!({"handle":handle,"scope":item["scope"],"title":item["title"],"version":item["version"],"expiresAt":chrono::Utc::now().timestamp_millis()+300_000});
                    sources.insert(
                        handle,
                        Source {
                            plugin: plugin.id.clone(),
                            runtime: runtime.to_owned(),
                            host_handle: field(item, "hostHandle")?.into(),
                            summary: summary.clone(),
                            expiry: now + LIFE,
                        },
                    );
                    output.push(summary);
                }
                let result = json!({"items":output});
                validate("PluginSelectedContextListResult", &result)?;
                Ok(result)
            }
            "context.selected.read" => {
                self.read_selected(app, plugin, runtime, params, &revision)
                    .await
            }
            _ => Err("Unknown selected context operation".into()),
        }
    }

    pub(super) fn assert_ai_active(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        revision: &str,
    ) -> Result<(), String> {
        self.assert_extension(app, plugin, revision)?;
        if app.get_webview_window(runtime).is_none()
            || !app
                .get_webview_window("main")
                .is_some_and(|window| window.is_visible().unwrap_or(false))
        {
            return Err("Trusted AI host is unavailable".into());
        }
        Ok(())
    }

    pub(super) async fn read_selected(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        reference: &Value,
        revision: &str,
    ) -> Result<Value, String> {
        validate("PluginSelectedContextRef", reference)?;
        self.assert_ai_active(app, plugin, runtime, revision)?;
        let source = self.ai_context.selection(plugin, runtime, reference)?;
        let resource = format!(
            "selected:{}:{}",
            field(reference, "handle")?,
            field(reference, "version")?
        );
        self.authorize_resource(
            app,
            "main",
            plugin,
            ("context.selected.read", &resource),
            "Review and share this selected context version",
            None,
        )
        .await?;
        let request = json!({"hostHandle":source.host_handle,"version":source.summary["version"]});
        let value = tokio::time::timeout(
            Duration::from_secs(5),
            self.ai_context
                .link
                .request(app, runtime, "context.read", request.clone()),
        )
        .await
        .map_err(|_| "Selected context read timed out")??;
        let text = field(&value, "text")?;
        static PRIVATE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new("-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----").unwrap()
        });
        if text.len() > 16_384 || text.contains('\0') || PRIVATE.is_match(text) {
            return Err("Selected text exceeds its limit or contains private keys".into());
        }
        self.assert_ai_active(app, plugin, runtime, revision)?;
        let window = app
            .get_webview_window("main")
            .ok_or("Trusted AI host is unavailable")?;
        let deadline = Instant::now() + Duration::from_secs(1);
        while !window.is_focused().unwrap_or(false) {
            self.assert_ai_active(app, plugin, runtime, revision)?;
            if Instant::now() >= deadline {
                return Err("Context review requires the focused main window".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let hwnd = window.hwnd().map_err(super::error)?.0 as isize;
        let question = format!(
            "Share \"{}\" with {}?",
            source.summary["title"].as_str().unwrap_or_default(),
            plugin.id
        );
        let message = format!(
            "{question}\n\nScope: {}\nVersion: {}\n\n{text}",
            field(&source.summary, "scope")?,
            field(&source.summary, "version")?
        );
        let allowed = tokio::task::spawn_blocking(move || {
            netcatty_windows_webview::desktop::confirm_close(
                hwnd,
                "Share selected context",
                &message,
                "Cancel",
                "Share this text",
            )
        })
        .await
        .map_err(super::error)?;
        if !allowed {
            return Err("Context sharing was cancelled".into());
        }
        app.state::<AppLock>().require_unlocked()?;
        self.assert_ai_active(app, plugin, runtime, revision)?;
        if self
            .ai_context
            .selection(plugin, runtime, reference)?
            .host_handle
            != source.host_handle
            || self
                .ai_context
                .link
                .request(app, runtime, "context.current", request)
                .await?["current"]
                != true
        {
            return Err("Selected context changed".into());
        }
        let mut content = source.summary;
        content["text"] = json!(text);
        validate("PluginSelectedContextContent", &content)?;
        Ok(content)
    }
}
