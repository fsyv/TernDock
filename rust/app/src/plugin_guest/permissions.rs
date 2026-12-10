use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Mutex,
    time::Duration,
};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{InstalledPlugin, Plugins, array, field};
use crate::app_lock::AppLock;

const PROMPT_EVENT: &str = "netcatty:plugins:permission-prompt";
const MAX_AUDIT: usize = 100;

#[derive(Default)]
pub(super) struct Permissions(Mutex<Authority>);

#[derive(Default)]
struct Authority {
    ready: HashSet<String>,
    pending: HashMap<Uuid, Decision>,
    revision: HashMap<String, Uuid>,
    audit: HashMap<String, VecDeque<Value>>,
}

struct Decision {
    plugin: String,
    owner: String,
    token: Uuid,
    reply: oneshot::Sender<bool>,
}

impl Permissions {
    pub(super) fn ready(&self, owner: &str, ready: bool) -> bool {
        let mut state = self.0.lock().unwrap();
        if ready {
            state.ready.insert(owner.into());
        } else {
            state.ready.remove(owner);
            state.pending.retain(|_, item| item.owner != owner);
        }
        true
    }

    pub(super) fn answer(&self, owner: &str, response: &Value) -> Result<bool, String> {
        let request =
            Uuid::parse_str(field(response, "requestId")?).map_err(|error| error.to_string())?;
        let token =
            Uuid::parse_str(field(response, "actionToken")?).map_err(|error| error.to_string())?;
        let decision = match field(response, "decision")? {
            "allow" => true,
            "deny" | "cancel" => false,
            _ => return Err("Invalid plugin permission response".into()),
        };
        let mut state = self.0.lock().unwrap();
        if !state
            .pending
            .get(&request)
            .is_some_and(|item| item.owner == owner && item.token == token)
        {
            return Ok(false);
        }
        Ok(state
            .pending
            .remove(&request)
            .is_some_and(|item| item.reply.send(decision).is_ok()))
    }

    pub(super) fn revision(&self, plugin: &InstalledPlugin) -> String {
        let mut state = self.0.lock().unwrap();
        let revision = state
            .revision
            .entry(plugin.id.clone())
            .or_insert_with(Uuid::new_v4);
        format!("{}:{}", plugin.archive_sha256, revision.simple())
    }

    pub(super) fn revoke(&self, id: &str) {
        let mut state = self.0.lock().unwrap();
        state.pending.retain(|_, item| item.plugin != id);
        state.revision.insert(id.into(), Uuid::new_v4());
    }

    pub(super) fn cancel_all(&self) {
        self.0.lock().unwrap().pending.clear();
    }

    pub(super) fn audit(&self, plugin: &str, event: &str, permission: &str, mode: &str) {
        let mut state = self.0.lock().unwrap();
        let records = state.audit.entry(plugin.into()).or_default();
        if records.len() == MAX_AUDIT {
            records.pop_back();
        }
        records.push_front(json!({"event":event,"createdAt":chrono::Utc::now().timestamp_millis(),"permission":permission,"mode":mode}));
    }

    pub(super) fn history(&self, plugin: &str) -> VecDeque<Value> {
        self.0
            .lock()
            .unwrap()
            .audit
            .get(plugin)
            .cloned()
            .unwrap_or_default()
    }

    async fn prompt(
        &self,
        app: &AppHandle,
        owner: &str,
        plugin: &InstalledPlugin,
        (permission, resource): (&str, &str),
        reason: &str,
        session: Option<&str>,
    ) -> Result<bool, String> {
        let request = Uuid::new_v4();
        let token = Uuid::new_v4();
        let (reply, answer) = oneshot::channel();
        let target = {
            let mut state = self.0.lock().unwrap();
            let target = [owner, "main"]
                .into_iter()
                .find(|name| state.ready.contains(*name) && app.get_webview_window(name).is_some())
                .ok_or("Plugin permission host is unavailable")?
                .to_owned();
            if state.pending.len() >= 128 {
                return Err("Too many plugin permission prompts are open".into());
            }
            state.pending.insert(
                request,
                Decision {
                    plugin: plugin.id.clone(),
                    owner: target.clone(),
                    token,
                    reply,
                },
            );
            target
        };
        let guard = Prompt {
            issuer: self,
            app,
            request,
            target,
        };
        app.emit_to(
            &guard.target,
            PROMPT_EVENT,
            json!({
                "requestId":request, "actionToken":token, "pluginId":plugin.id,
                "pluginName":plugin.manifest["name"], "pluginVersion":plugin.active_version,
                "publisher":plugin.manifest["publisher"], "runtimeKind":"browser",
                "permission":permission, "resources":[resource], "reason":reason,
                "sessionId":session, "allowedScopes":["once"],
            }),
        )
        .map_err(|error| error.to_string())?;
        let allowed = tokio::time::timeout(Duration::from_secs(90), answer)
            .await
            .is_ok_and(|result| result.unwrap_or(false));
        drop(guard);
        Ok(allowed)
    }
}

struct Prompt<'a> {
    issuer: &'a Permissions,
    app: &'a AppHandle,
    request: Uuid,
    target: String,
}
impl Drop for Prompt<'_> {
    fn drop(&mut self) {
        self.issuer.0.lock().unwrap().pending.remove(&self.request);
        let _ = self.app.emit_to(
            &self.target,
            PROMPT_EVENT,
            json!({"requestId":self.request,"closed":true}),
        );
    }
}

impl Plugins {
    pub(super) async fn authorize(
        &self,
        app: &AppHandle,
        owner: &str,
        plugin: &InstalledPlugin,
        permission: &str,
        reason: &str,
        session: Option<&str>,
    ) -> Result<String, String> {
        self.authorize_resource(app, owner, plugin, (permission, "*"), reason, session).await
    }

    pub(super) async fn authorize_resource(
        &self,
        app: &AppHandle,
        owner: &str,
        plugin: &InstalledPlugin,
        (permission, resource): (&str, &str),
        reason: &str,
        session: Option<&str>,
    ) -> Result<String, String> {
        app.state::<AppLock>().require_unlocked()?;
        let identity = self.permissions.revision(plugin);
        let requested = declarations(plugin).find(|(name, resources)| {
            *name == permission
                && (resources.is_empty() || resources.iter().any(|item| {
                    item == "*" || item == resource
                        || (permission == "network.stream" && super::byte_streams::same_endpoint(item, resource))
                }))
        });
        if requested.is_none() {
            return Err(format!("Plugin permission is undeclared: {permission}"));
        }
        let modes = self.read_values(&self.file(plugin, "permissions"))?;
        let mode = modes
            .get(permission)
            .and_then(Value::as_str)
            .unwrap_or("allow");
        let approved = match mode {
            "allow" => true,
            "ask" => {
                self.permissions
                    .prompt(app, owner, plugin, (permission, resource), reason, session)
                    .await?
            }
            _ => false,
        };
        if !approved {
            self.permissions
                .audit(&plugin.id, "permission.denied", permission, mode);
            return Err(format!(
                "Plugin permission is disabled or was denied: {permission}"
            ));
        }
        app.state::<AppLock>().require_unlocked()?;
        if identity != self.permissions.revision(plugin)
            || !self.store.get(&plugin.id)?.is_some_and(|record| {
                record.enabled && record.archive_sha256 == plugin.archive_sha256
            })
        {
            return Err("Plugin authorization changed during the request".into());
        }
        self.permissions
            .audit(&plugin.id, "permission.used", permission, mode);
        Ok(mode.to_owned())
    }

    pub(super) fn permission_snapshot(&self, plugin: &InstalledPlugin) -> Result<Value, String> {
        let _io = self.io.lock().unwrap();
        let modes = self.read_values(&self.file(plugin, "permissions"))?;
        let policies: Vec<_> = declarations(plugin).map(|(name, resources)| {
            let resources = if resources.is_empty() { json!(["*"]) } else { json!(resources) };
            json!({"permission":name,"resources":resources,"mode":modes.get(name).and_then(Value::as_str).unwrap_or("allow")})
        }).collect();
        Ok(
            json!({"policies":policies,"grants":[],"audit":self.permissions.history(&plugin.id),"policyRevision":self.permissions.revision(plugin)}),
        )
    }

    pub(super) fn set_permission(
        &self,
        plugin: &InstalledPlugin,
        request: &Value,
    ) -> Result<Value, String> {
        let _io = self.io.lock().unwrap();
        if self.permissions.revision(plugin) != field(request, "policyRevision")? {
            return Err("Plugin permissions changed; refresh before editing".into());
        }
        let permission = field(request, "permission")?;
        let mode = field(request, "mode")?;
        if !matches!(mode, "allow" | "ask" | "deny")
            || !declarations(plugin).any(|(name, _)| name == permission)
        {
            return Err("Invalid plugin permission or mode".into());
        }
        let file = self.file(plugin, "permissions");
        let mut values = self.read_values(&file)?;
        values.insert(permission.into(), json!(mode));
        self.write_values(&file, &values)?;
        drop(_io);
        self.permissions.revoke(&plugin.id);
        self.interactions.cancel(Some(&plugin.id));
        self.files.close(Some(&plugin.id));
        self.byte_streams.release(Some(&plugin.id), None);
        if permission == "network.stream" {
            self.clear_byte_stream_grants(plugin)?;
        }
        if permission == super::byte_streams::HOST_PERMISSION {
            self.clear_stream_host_bindings(plugin)?;
        }
        if permission == "ui.interact" {
            match std::fs::remove_file(self.file(plugin, "file-bindings")) {
                Ok(()) => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error.to_string()),
            }
        }
        self.permissions
            .audit(&plugin.id, "permission.policy-changed", permission, mode);
        Ok(Value::Bool(true))
    }
}

pub(super) fn declarations(plugin: &InstalledPlugin) -> impl Iterator<Item = (&str, &[Value])> {
    let permissions = &plugin.manifest["permissions"];
    array(&permissions["required"])
        .iter()
        .chain(array(&permissions["optional"]))
        .filter_map(|value| {
            Some((
                value.as_str().or_else(|| value["permission"].as_str())?,
                array(&value["resources"]),
            ))
        })
}
