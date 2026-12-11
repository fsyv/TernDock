use std::{
    future::Future,
    sync::{LazyLock, atomic::Ordering},
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::{AppHandle, Manager};

use super::{CattyApprovals, PermissionMode, Scope, ai_permission_mode};
use crate::{ai_privacy::AiPrivacy, app_lock::AppLock, terminal_popup::handoff::renderer_request};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tool {
    pub(super) info: Value,
    vault_operation: Option<String>,
    pub(super) global_rpc: Option<String>,
    #[serde(default)]
    vault_write: bool,
}

pub(super) static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../dist/rust-host/native-mcp-catalog.json"
    ))
    .expect("valid generated original MCP tool catalog")
});

pub(super) fn vault_tool(name: &str) -> Option<&'static Tool> {
    TOOLS
        .iter()
        .find(|tool| tool.info["name"] == name && tool.vault_operation.is_some())
}

pub(crate) fn catty_vault_review_tools() -> Vec<&'static str> {
    TOOLS
        .iter()
        .filter(|tool| tool.vault_write && tool.global_rpc.is_some())
        .filter_map(|tool| tool.info["name"].as_str())
        .collect()
}

pub(crate) async fn use_vault(
    app: &AppHandle,
    chat: &str,
    method: &str,
    args: &Value,
    scope_current: impl Fn() -> Result<(), String> + Send + Sync,
    privacy_current: impl Future<Output = Result<(), String>> + Send,
) -> Result<Value, String> {
    let tool = TOOLS
        .iter()
        .find(|tool| tool.global_rpc.as_deref() == Some(method))
        .ok_or("AI capability is unavailable")?;
    let operation = match tool.info["name"].as_str() {
        Some("vault_hosts_list") => "host.list",
        Some("portforward_rules_list") => "portforward.rules.list",
        Some("portforward_tunnels_list") => {
            let tunnels = app
                .state::<crate::ssh::port_forward::PortForwards>()
                .external_tunnels();
            return Ok(json!({"ok":true,"tunnels":tunnels}));
        }
        _ => tool
            .vault_operation
            .as_deref()
            .ok_or("AI capability is unavailable")?,
    };
    if tool.vault_write && args.to_string().len() > 4 * 1024 * 1024 {
        return Err("Vault request is too large".into());
    }
    let mut params = tool.parameters(args)?;
    if tool.vault_write {
        let mode = ai_permission_mode(app).await;
        let current = || async {
            scope_current()?;
            if ai_permission_mode(app).await != mode || mode == PermissionMode::Observer {
                return Err("Vault changes are unavailable in Observer mode or after the permission mode changes".into());
            }
            Ok(())
        };
        current().await?;
        let is_note_write = operation.starts_with("note.");
        let privacy = app.state::<AiPrivacy>();
        let remembered = if mode == PermissionMode::Confirm && is_note_write {
            let query = json!({"rpcMethod":method,"chatSessionId":chat,"args":params});
            let decision = privacy
                .request("vaultNoteGrant".into(), query.clone())
                .await;
            (decision["ok"] == true && decision["granted"] == true)
                .then(|| {
                    decision["revision"]
                        .as_u64()
                        .map(|revision| (query, revision))
                })
                .flatten()
        } else {
            None
        };
        let review_required =
            !is_note_write || (mode == PermissionMode::Confirm && remembered.is_none());
        if review_required {
            let review = VaultReview::prepare(app, operation, &params).await?;
            current().await?;
            let invalidated = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    if let Err(error) = current().await {
                        return error;
                    }
                }
            };
            let approvals = app.state::<CattyApprovals>();
            let name = tool.info["name"].as_str().ok_or("Unknown vault tool")?;
            tokio::select! {
                biased;
                error = invalidated => return Err(error),
                result = approvals.confirm(app, name, &review.arguments, review.target.clone()) => result?,
            }
            review.verify(app, operation, &mut params).await?;
        }
        privacy_current.await?;
        if let Some((query, revision)) = remembered {
            let decision = privacy.request("vaultNoteGrant".into(), query).await;
            if decision["ok"] != true
                || decision["granted"] != true
                || decision["revision"].as_u64() != Some(revision)
            {
                return Err("The saved Vault note permission changed before the operation".into());
            }
        }
        current().await?;
    }
    renderer_request(app, "main", operation, params).await
}

impl Tool {
    pub(super) fn parameters(&self, args: &Value) -> Result<Value, String> {
        let schema = &self.info["inputSchema"];
        let mut params = Map::new();
        if let Some(properties) = schema["properties"].as_object() {
            for (key, field) in properties {
                if let Some(value) = args.get(key) {
                    let valid = match field["type"].as_str() {
                        Some("string") => value.is_string(),
                        Some("integer") => value
                            .as_u64()
                            .is_some_and(|number| number <= 9_007_199_254_740_991),
                        _ => false,
                    };
                    if !valid {
                        return Err(format!("Invalid {key}"));
                    }
                    params.insert(key.clone(), value.clone());
                }
            }
        }
        if let Some(required) = schema["required"].as_array() {
            for key in required.iter().filter_map(Value::as_str) {
                if !params.contains_key(key) {
                    return Err(format!("{key} is required"));
                }
            }
        }
        Ok(Value::Object(params))
    }

    pub(super) async fn run_vault(
        &self,
        app: &AppHandle,
        scope: &Scope,
        args: &Value,
    ) -> Result<Value, String> {
        let revision = scope.privacy_revision();
        let current = || {
            if scope.active.load(Ordering::Acquire) && scope.privacy_revision() == revision {
                app.state::<AppLock>().require_unlocked()
            } else {
                Err("External MCP scope changed during the request".into())
            }
        };
        let operation = self
            .vault_operation
            .as_deref()
            .ok_or("Unknown vault tool")?;
        if self.vault_write && scope.permission_mode() == PermissionMode::Observer {
            return Err("Vault changes are unavailable in Observer mode".into());
        }
        let mut params = scope.restore(app, self.parameters(args)?).await?;
        current()?;
        if self.vault_write {
            let tool = self.info["name"].as_str().ok_or("Unknown vault tool")?;
            let review = VaultReview::prepare(app, operation, &params).await?;
            current()?;
            scope
                .approvals
                .confirm(app, tool, &review.arguments, review.target.clone())
                .await?;
            review.verify(app, operation, &mut params).await?;
            current()?;
        }
        let result = renderer_request(app, "main", operation, params).await?;
        let result = scope.redact(app, result).await?;
        current()?;
        Ok(result)
    }
}

struct VaultReview {
    selected: Value,
    arguments: Value,
    target: Value,
}

impl VaultReview {
    async fn prepare(app: &AppHandle, operation: &str, params: &Value) -> Result<Self, String> {
        let selected = review_target(app, operation, params).await?;
        let label = selected["label"]
            .as_str()
            .or_else(|| selected["title"].as_str())
            .or_else(|| selected["path"].as_str())
            .unwrap_or("Vault");
        let target = json!({"hostId":"","sessionId":"","label":label,"hostname":selected["hostname"].as_str().unwrap_or("")});
        let mut arguments = params.clone();
        if operation.starts_with("portforward.") {
            if let Some(rule) = selected.get("rule").filter(|rule| !rule.is_null()) {
                arguments["savedRule"] = rule.clone();
            }
            arguments["sshHost"] = selected["hostname"].clone();
        }
        Ok(Self {
            selected,
            arguments,
            target,
        })
    }

    async fn verify(
        self,
        app: &AppHandle,
        operation: &str,
        params: &mut Value,
    ) -> Result<(), String> {
        if self.selected != review_target(app, operation, params).await? {
            return Err("The approved Vault entry changed during review".into());
        }
        if operation.starts_with("portforward.") {
            params["approvedForward"] =
                json!({"rule":self.selected["rule"],"host":self.selected["host"]});
        }
        Ok(())
    }
}

async fn review_target(app: &AppHandle, operation: &str, params: &Value) -> Result<Value, String> {
    match operation {
        "host.update" | "host.delete" | "host.notes.set" | "host.connectScripts.set" => {
            reviewed_host(app, &params["hostId"]).await
        }
        "snippets.update" | "snippets.delete" => {
            reviewed_saved_entry(app, "snippets.get", "snippet", "snippetId", params).await
        }
        "scripts.update" | "scripts.delete" | "scripts.targets.set" => {
            reviewed_saved_entry(app, "scripts.get", "script", "scriptId", params).await
        }
        "note.update" | "note.delete" => {
            let result = renderer_request(app, "main", "note.list", json!({})).await?;
            result["notes"]
                .as_array()
                .and_then(|notes| notes.iter().find(|note| note["id"] == params["noteId"]))
                .cloned()
                .ok_or_else(|| "Vault note was not found".into())
        }
        "group.update" | "group.delete" => {
            let result = renderer_request(app, "main", "group.list", json!({})).await?;
            Ok(result["groups"]
                .as_array()
                .and_then(|groups| groups.iter().find(|group| group["path"] == params["path"]))
                .cloned()
                .unwrap_or(Value::Null))
        }
        operation if operation.starts_with("portforward.") => {
            reviewed_forward(app, operation, params).await
        }
        _ => Ok(Value::Null),
    }
}

async fn reviewed_host(app: &AppHandle, id: &Value) -> Result<Value, String> {
    let result = renderer_request(app, "main", "host.get", json!({"hostId":id})).await?;
    result
        .get("host")
        .cloned()
        .ok_or_else(|| "Vault host was not found".into())
}

async fn reviewed_saved_entry(
    app: &AppHandle,
    operation: &str,
    kind: &str,
    id: &str,
    params: &Value,
) -> Result<Value, String> {
    let result = renderer_request(app, "main", operation, json!({(id):params[id]})).await?;
    result
        .get(kind)
        .cloned()
        .ok_or_else(|| format!("Vault {kind} was not found"))
}

async fn reviewed_forward(app: &AppHandle, op: &str, params: &Value) -> Result<Value, String> {
    let rule = if op == "portforward.rules.create" {
        Value::Null
    } else {
        let saved = renderer_request(app, "main", "portforward.rules.list", json!({})).await?;
        saved["rules"]
            .as_array()
            .and_then(|rules| rules.iter().find(|rule| rule["id"] == params["ruleId"]))
            .cloned()
            .ok_or("Port forwarding rule was not found")?
    };
    let host_id = params.get("hostId").unwrap_or(&rule["hostId"]);
    let host = if op != "portforward.rules.delete" && op != "portforward.stop" {
        reviewed_host(app, host_id).await?
    } else {
        Value::Null
    };
    let label = params["label"]
        .as_str()
        .or_else(|| rule["label"].as_str())
        .unwrap_or("Port Forwarding");
    let hostname = host["hostname"].as_str().map(|hostname| {
        let port = host["port"].as_u64().unwrap_or(22);
        let username = host["username"].as_str().unwrap_or("");
        format!("{username}@{hostname}:{port}")
    });
    Ok(json!({"rule":rule,"host":host,"label":label,"hostname":hostname}))
}
