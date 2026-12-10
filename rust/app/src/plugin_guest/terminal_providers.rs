use std::{collections::HashMap, sync::Mutex};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::{
    plugin_providers::{self, Failure, Invocation, ProviderRequests, Reply},
    ssh::SshSessions,
    stream_terminal::StreamSessions,
    terminal::Terminals,
};

use super::{Plugins, field};

#[derive(Default)]
pub(super) struct Providers {
    requests: ProviderRequests,
    lifecycle: Mutex<HashMap<(String, String, String), Binding>>,
}

struct Binding {
    runtime: String,
    revision: String,
}

impl Providers {
    pub(super) fn close_owner(&self, owner: &str) {
        self.requests.close_owner(owner);
        self.lifecycle
            .lock()
            .unwrap()
            .retain(|(window, _, _), _| window != owner);
    }

    pub(super) fn remove_plugin(&self, plugin: &str) {
        self.lifecycle
            .lock()
            .unwrap()
            .retain(|(_, _, id), _| id != plugin);
    }
}

impl Plugins {
    pub(super) async fn providers_request(
        &self,
        app: &AppHandle,
        owner: &str,
        op: &str,
        request: &Value,
    ) -> Result<Value, String> {
        match op {
            "terminalProviders" => plugin_providers::list(&self.store, request),
            "terminalCancel" => Ok(json!(
                self.providers
                    .requests
                    .cancel(owner, field(request, "requestId")?)?
            )),
            "terminalProvide" => {
                let active = self
                    .providers
                    .requests
                    .begin(owner, field(request, "requestId")?)?;
                plugin_providers::provide(&self.store, request, active.token(), |invocation, _| {
                    self.invoke_provider(app, owner, invocation)
                })
                .await
            }
            _ => self.publish_provider_event(app, owner, request),
        }
    }

    async fn invoke_provider(
        &self,
        app: &AppHandle,
        owner: &str,
        invocation: Invocation,
    ) -> Result<Reply, Failure> {
        let plugin = &invocation.plugin;
        let session = &invocation.payload["session"];
        let session_id = session["sessionId"].as_str();
        let revision = self.permissions.revision(plugin);
        let mut remember = true;
        for permission in invocation.permissions {
            let mode = self
                .authorize(
                    app,
                    owner,
                    plugin,
                    permission,
                    "Use a terminal provider",
                    session_id,
                )
                .await
                .map_err(|message| Failure {
                    code: -32005,
                    message,
                })?;
            remember &= mode == "allow";
        }
        let guest = {
            let _guard = self.mutation.lock().await;
            let current = self
                .store
                .get(&plugin.id)
                .map_err(failed)?
                .filter(|record| record.enabled && record.archive_sha256 == plugin.archive_sha256)
                .ok_or_else(|| failed("Plugin provider changed during activation".into()))?;
            if revision != self.permissions.revision(plugin) {
                return Err(failed(
                    "Plugin permissions changed during activation".into(),
                ));
            }
            self.ensure(app, current).await.map_err(failed)?
        };
        guest
            .notify(
                "plugin.terminal.event",
                json!({"type":"snapshot", "session":session}),
            )
            .map_err(failed)?;
        let result = guest
            .provide(invocation.rpc_payload(), invocation.deadline_ms)
            .await
            .map_err(failed)?;
        let runtime = guest.identity().to_owned();
        if remember
            && result["status"] == "ok"
            && let Some(session) = session_id.filter(|id| owns(app, owner, id))
            && revision == self.permissions.revision(plugin)
        {
            let key = (owner.into(), session.into(), plugin.id.clone());
            self.providers.lifecycle.lock().unwrap().insert(
                key,
                Binding {
                    runtime: runtime.clone(),
                    revision,
                },
            );
        }
        Ok(Reply {
            runtime_id: runtime,
            result,
        })
    }

    fn publish_provider_event(
        &self,
        app: &AppHandle,
        owner: &str,
        request: &Value,
    ) -> Result<Value, String> {
        let event = plugin_providers::normalized_session_event(request)?;
        let session = field(&event["session"], "sessionId")?;
        let disposed = event["type"] == "disposed";
        let mut results = Vec::new();
        for id in plugin_providers::active_plugin_ids(&self.store)? {
            let key = (owner.into(), session.into(), id.clone());
            let mut bound = self.providers.lifecycle.lock().unwrap();
            let delivered = if let Some(binding) = bound.get(&key)
                && (disposed || owns(app, owner, session))
                && let Some(plugin) = self.store.get(&id)?.filter(|plugin| plugin.enabled)
                && self.permissions.revision(&plugin) == binding.revision
                && let Some(guest) = self.guests.lock().unwrap().get(&id).cloned()
                && guest.identity() == binding.runtime
            {
                guest.notify("plugin.terminal.event", event.clone()).is_ok()
            } else {
                false
            };
            if !delivered || disposed {
                bound.remove(&key);
            }
            results.push(json!({"pluginId":id,"delivered":delivered}));
        }
        Ok(json!(results))
    }
}

fn failed(message: String) -> Failure {
    let code = if message.starts_with("Timed out") {
        -32002
    } else {
        -32000
    };
    Failure { code, message }
}

fn owns(app: &AppHandle, owner: &str, id: &str) -> bool {
    app.state::<Terminals>().contains(owner, id)
        || app.state::<SshSessions>().contains(owner, id)
        || app.state::<StreamSessions>().get(owner, id).is_some()
}
