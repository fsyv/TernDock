use std::{collections::HashMap, sync::Mutex, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, EventTarget, Manager};
use tokio::{sync::oneshot, time::timeout};
use uuid::Uuid;

use super::{InstalledPlugin, Plugins, extensions::validate};
use crate::app_lock::AppLock;

const EVENT: &str = "netcatty:plugins:vault-data-request";
pub(super) const AI_EVENT: &str = "netcatty:plugins:ai-host-request";

#[derive(Default)]
pub(super) struct VaultData(Mutex<State>, bool);

#[derive(Default)]
struct State {
    ready: bool,
    pending: HashMap<Uuid, Pending>,
}

struct Pending {
    token: String,
    runtime: String,
    reply: oneshot::Sender<Result<Value, String>>,
}

struct Request<'a>(&'a VaultData, Uuid);

impl Drop for Request<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().pending.remove(&self.1);
    }
}

impl VaultData {
    pub(super) fn ai() -> Self {
        Self(Mutex::default(), true)
    }

    pub(super) fn ready(&self, ready: bool) {
        let mut state = self.0.lock().unwrap();
        state.ready = ready;
        if !ready {
            state.pending.clear();
        }
    }

    pub(super) fn cancel(&self, runtime: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .pending
            .retain(|_, pending| runtime.is_some_and(|runtime| pending.runtime != runtime));
    }

    pub(super) fn respond(&self, response: &Value) -> Result<bool, String> {
        if self.1 {
            validate("PluginAIHostResponse", response)?;
            if serde_json::to_vec(response).map_err(super::error)?.len() > 24_576 {
                return Err("AI host response is too large".into());
            }
        }
        let id = response["requestId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or("Invalid Vault data request ID")?;
        let token = response["actionToken"]
            .as_str()
            .ok_or("Invalid Vault data token")?;
        let mut state = self.0.lock().unwrap();
        if !state.pending.get(&id).is_some_and(|pending| {
            subtle::ConstantTimeEq::ct_eq(pending.token.as_bytes(), token.as_bytes()).into()
        }) {
            return Ok(false);
        }
        let pending = state.pending.remove(&id).unwrap();
        let result = if self.1 && response["error"] != true {
            Ok(response["result"].clone())
        } else if !self.1 && response["ok"] == true {
            Ok(response["data"].clone())
        } else {
            Err(response["error"]
                .as_str()
                .filter(|text| !text.is_empty())
                .unwrap_or("Vault data request failed")
                .chars()
                .take(256)
                .collect())
        };
        Ok(pending.reply.send(result).is_ok())
    }

    pub(super) async fn request(
        &self,
        app: &AppHandle,
        runtime: &str,
        kind: &str,
        payload: Value,
    ) -> Result<Value, String> {
        app.state::<AppLock>().require_unlocked()?;
        if !app
            .get_webview_window("main")
            .is_some_and(|window| !self.1 || window.is_visible().unwrap_or(false))
            || app.get_webview_window(runtime).is_none()
        {
            return Err("Vault data host is unavailable".into());
        }
        let id = Uuid::new_v4();
        let token = URL_SAFE_NO_PAD.encode(
            ring::rand::generate::<[u8; 24]>(&ring::rand::SystemRandom::new())
                .map_err(|_| "Could not create Vault data request")?
                .expose(),
        );
        let (reply, receiver) = oneshot::channel();
        {
            let mut state = self.0.lock().unwrap();
            if !state.ready || state.pending.len() >= 64 {
                return Err("Vault data host is unavailable or busy".into());
            }
            state.pending.insert(
                id,
                Pending {
                    token: token.clone(),
                    runtime: runtime.into(),
                    reply,
                },
            );
        }
        let _request = Request(self, id);
        let mut request = json!({"requestId":id,"actionToken":token,"kind":kind,"payload":payload});
        if self.1 {
            request["runtimeId"] = json!(runtime);
            validate("PluginAIHostRequest", &request)?;
            if serde_json::to_vec(&request).map_err(super::error)?.len() > 24_576 {
                return Err("AI host request is too large".into());
            }
        }
        app.emit_to(
            EventTarget::webview_window("main"),
            if self.1 { AI_EVENT } else { EVENT },
            request,
        )
        .map_err(super::error)?;
        let result = timeout(Duration::from_secs(if self.1 { 60 } else { 15 }), receiver).await;
        if self.1 && !matches!(result, Ok(Ok(Ok(_)))) {
            self.notify_ai(app, runtime, "request.cancel", json!({"requestId":id}));
        }
        result
            .map_err(|_| "Vault data request timed out")?
            .map_err(|_| String::from("Vault data host was reset"))?
    }

    pub(super) fn notify_ai(&self, app: &AppHandle, runtime: &str, kind: &str, payload: Value) {
        let request = json!({"requestId":Uuid::new_v4(),"actionToken":URL_SAFE_NO_PAD.encode([0;24]),
            "runtimeId":runtime,"kind":kind,"payload":payload});
        if validate("PluginAIHostRequest", &request).is_ok() {
            let _ = app.emit_to(EventTarget::webview_window("main"), AI_EVENT, request);
        }
    }
}

impl Plugins {
    pub(super) async fn vault_data_request(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        method: &str,
        params: &Value,
    ) -> Result<Value, String> {
        let (feature, permission, schema, reason) = match method {
            "vault.listGroups" => (
                "vault.host-actions",
                "vault.metadata",
                None,
                "List Vault host groups",
            ),
            "vault.updateHostNotes" => (
                "vault.host-actions",
                "vault.write",
                Some("VaultUpdateHostNotesParams"),
                "Update notes on a bound saved server",
            ),
            "vault.updateHostTags" => (
                "vault.host-actions",
                "vault.write",
                Some("VaultUpdateHostTagsParams"),
                "Update tags on a bound saved server",
            ),
            "snippets.list" => (
                "vault.snippets",
                "snippets.read",
                Some("SnippetListParams"),
                "List saved snippets and scripts",
            ),
            "snippets.get" => (
                "vault.snippets",
                "snippets.read",
                Some("SnippetGetParams"),
                "Read a saved snippet or script",
            ),
            "snippets.save" => (
                "vault.snippets",
                "snippets.write",
                Some("SnippetSaveParams"),
                "Create or update a saved snippet",
            ),
            "snippets.delete" => (
                "vault.snippets",
                "snippets.write",
                Some("SnippetDeleteParams"),
                "Delete a saved snippet",
            ),
            "terminals.listSessions" => (
                "terminal.session-control",
                "terminal.metadata",
                None,
                "List open terminal sessions",
            ),
            "terminals.readScreen" => (
                "terminal.session-control",
                "terminal.output",
                Some("TerminalReadScreenParams"),
                "Read bounded terminal screen output",
            ),
            "workspace.listTabs" => (
                "workspace.tabs",
                "workspace.read",
                None,
                "List open Netcatty tabs",
            ),
            "workspace.focusTab" => (
                "workspace.tabs",
                "workspace.navigate",
                Some("WorkspaceFocusTabParams"),
                "Switch focus to an open Netcatty tab",
            ),
            _ => return Err("Unsupported Vault data operation".into()),
        };
        if !super::array(&plugin.manifest["features"]["required"])
            .iter()
            .any(|id| id.as_str() == Some(feature))
        {
            return Err(format!("Plugin does not declare {feature}"));
        }
        let mut payload = if params.is_null() {
            json!({})
        } else {
            params.clone()
        };
        if let Some(schema) = schema {
            validate(schema, &payload)?;
        } else {
            payload = json!({});
        }
        if method == "terminals.readScreen" {
            payload["maxRows"] = json!(payload["maxRows"].as_u64().unwrap_or(80).clamp(1, 300));
        }
        self.authorize(app, "main", plugin, permission, reason, None)
            .await?;
        let kind = match method {
            "vault.listGroups" => "listGroups",
            "vault.updateHostNotes" | "vault.updateHostTags" => {
                let token = super::field(&payload, "hostBindingToken")?;
                let id = self.bound_vault_host(plugin, token)?;
                let (kind, field) = if method == "vault.updateHostNotes" {
                    ("updateHostNotes", "notes")
                } else {
                    ("updateHostTags", "tags")
                };
                let mut fields = serde_json::Map::new();
                fields.insert("hostId".into(), json!(id));
                fields.insert(field.into(), payload[field].clone());
                payload = Value::Object(fields);
                kind
            }
            _ => method,
        };
        let mut data = self.vault_data.request(app, runtime, kind, payload).await?;
        if method == "terminals.readScreen"
            && let Some(lines) = data["lines"].as_array_mut()
        {
            let mut bytes = 0;
            lines.truncate(payload_rows(params));
            lines.retain_mut(|line| {
                let text: String = line
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(4096)
                    .collect();
                bytes += text.len();
                *line = Value::String(text);
                bytes <= 262_144
            });
        }
        Ok(data)
    }
}

fn payload_rows(params: &Value) -> usize {
    params["maxRows"].as_u64().unwrap_or(80).clamp(1, 300) as usize
}
