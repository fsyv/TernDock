use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow, ipc::Channel};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::{InstalledPlugin, Plugins, array, field, permissions::declarations};
use crate::app_lock::AppLock;
use crate::terminal::{
    TerminalEvent,
    flow::{self, OutputFlow},
};

const EVENT: &str = "netcatty:plugins:host-interaction";
const DURATION: Duration = Duration::from_secs(60);
const CLIPBOARD_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Interactions(Mutex<State>);

#[derive(Default)]
struct State {
    ready: bool,
    active: Option<Pending>,
    rates: HashMap<String, (Instant, u32)>,
    target: Option<SelectionTarget>,
    selections: HashMap<String, Selection>,
}

struct Pending {
    id: Uuid,
    token: Option<Uuid>,
    plugin: String,
    reply: mpsc::Sender<Response>,
    terminal: bool,
    committing: bool,
    host_stream: bool,
}

enum Response {
    Action(Value),
    Stream(Box<HostStreamCommit>),
}

pub(super) struct HostStreamCommit {
    pub(super) options: crate::ssh::SshOptions,
    pub(super) output: Channel<TerminalEvent>,
    pub(super) completed: oneshot::Sender<()>,
}

#[derive(Clone, PartialEq, Eq)]
struct SelectionTarget {
    session: String,
    renderer: String,
    label: String,
}

#[derive(Clone)]
struct Selection {
    target: SelectionTarget,
    flow: Weak<OutputFlow>,
    runtime: String,
    plugin: String,
    expires: Instant,
}

impl Interactions {
    pub(super) fn ready(&self, ready: bool) -> bool {
        let mut state = self.0.lock().unwrap();
        state.ready = ready;
        if !ready {
            state.active = None;
            state.target = None;
            state.selections.clear();
        }
        true
    }

    pub(super) fn cancel(&self, plugin: Option<&str>) {
        let mut state = self.0.lock().unwrap();
        if state
            .active
            .as_ref()
            .is_some_and(|item| plugin.is_none_or(|id| item.plugin == id))
        {
            state.active = None;
        }
        if let Some(id) = plugin {
            state.rates.remove(id);
        }
        state
            .selections
            .retain(|_, selection| plugin.is_some_and(|id| selection.plugin != id));
    }

    pub(super) fn select(&self, request: &Value) -> Result<bool, String> {
        contract()?
            .target
            .validate(request)
            .map_err(|_| "Invalid selected terminal target")?;
        let target = if let Some(session) = request["sessionId"].as_str() {
            Some(SelectionTarget {
                session: session.into(),
                renderer: field(request, "rendererId")?.into(),
                label: field(request, "label")?.into(),
            })
        } else {
            None
        };
        let mut state = self.0.lock().unwrap();
        if state.target != target {
            state.target = target;
            state.selections.clear();
            if state.active.as_ref().is_some_and(|active| active.terminal) {
                state.active = None;
            }
        }
        Ok(true)
    }

    fn terminal(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        handle: Option<&str>,
    ) -> Result<Selection, String> {
        let state = self.0.lock().unwrap();
        let selection = if let Some(handle) = handle {
            state
                .selections
                .get(handle)
                .filter(|selection| selection.plugin == plugin.id && selection.runtime == runtime)
                .cloned()
                .ok_or("Terminal selection handle is unavailable")?
        } else {
            let target = state
                .target
                .clone()
                .ok_or("Select a live terminal in the main window first")?;
            let flow = flow::for_session(app, "main", &target.session)
                .filter(|flow| !flow.closed())
                .ok_or("Selected terminal has no active owned connection")?;
            Selection {
                target,
                flow: Arc::downgrade(&flow),
                runtime: runtime.into(),
                plugin: plugin.id.clone(),
                expires: Instant::now() + Duration::from_secs(120),
            }
        };
        if !current_terminal(app, &state, &selection) {
            return Err("Selected terminal connection changed".into());
        }
        Ok(selection)
    }

    fn issue_selection(
        &self,
        app: &AppHandle,
        mut selection: Selection,
        text: Value,
    ) -> Result<Value, String> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let mut state = self.0.lock().unwrap();
        if !current_terminal(app, &state, &selection) {
            return Err("Selected terminal connection changed".into());
        }
        state
            .selections
            .retain(|_, entry| entry.expires > Instant::now());
        if state.selections.len() >= 64
            || state
                .selections
                .values()
                .filter(|entry| entry.runtime == selection.runtime)
                .count()
                >= 4
        {
            return Err("Terminal selection handle limit reached".into());
        }
        let bytes = ring::rand::generate::<[u8; 48]>(&ring::rand::SystemRandom::new())
            .map_err(|_| "Terminal selection handle could not be issued")?
            .expose();
        let token = URL_SAFE_NO_PAD.encode(bytes);
        selection.expires = Instant::now() + Duration::from_secs(120);
        state.selections.insert(token.clone(), selection);
        Ok(
            json!({"text": text, "handle": token, "expiresAt": chrono::Utc::now().timestamp_millis() + 120_000}),
        )
    }

    pub(super) fn respond(&self, response: &Value) -> Result<Value, String> {
        self.respond_with(response, None)
    }

    pub(super) async fn commit_stream(
        &self,
        response: &Value,
        options: crate::ssh::SshOptions,
        output: Channel<TerminalEvent>,
    ) -> Result<Value, String> {
        let (completed, completion) = oneshot::channel();
        let result = self.respond_with(
            response,
            Some(HostStreamCommit {
                options,
                output,
                completed,
            }),
        )?;
        if result == true {
            completion
                .await
                .map_err(|_| "Reviewed host connection could not be opened")?;
        }
        Ok(result)
    }

    fn respond_with(
        &self,
        response: &Value,
        prepared: Option<HostStreamCommit>,
    ) -> Result<Value, String> {
        contract()?
            .response
            .validate(response)
            .map_err(|_| "Host interaction response is invalid")?;
        let Some(id) = response["requestId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return Ok(json!(false));
        };
        let Some(token) = response["actionToken"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return Ok(json!(false));
        };
        let mut state = self.0.lock().unwrap();
        let Some(active) = state
            .active
            .as_mut()
            .filter(|item| item.id == id && item.token == Some(token))
        else {
            return Ok(json!(false));
        };
        let commit_stream =
            active.host_stream && active.committing && response["action"] == "commit";
        if commit_stream != prepared.is_some() {
            return Ok(json!(false));
        }
        let reply = match prepared {
            Some(prepared) => Response::Stream(Box::new(prepared)),
            None => Response::Action(response.clone()),
        };
        if active.reply.try_send(reply).is_err() {
            return Ok(json!(false));
        }
        if !active.host_stream && active.committing && response["action"] == "commit" {
            let completion = Uuid::new_v4();
            active.token = Some(completion);
            active.committing = false;
            Ok(json!({"completionToken":completion}))
        } else {
            active.token = None;
            Ok(json!(true))
        }
    }

    fn begin(
        &self,
        window: &WebviewWindow,
        plugin: &str,
        terminal: bool,
        host_stream: bool,
    ) -> Result<(RequestGuard<'_>, mpsc::Receiver<Response>), String> {
        let id = Uuid::new_v4();
        let (reply, responses) = mpsc::channel(2);
        let mut state = self.0.lock().unwrap();
        if !state.ready || state.active.is_some() {
            return Err("Host interaction limit reached or the window is unavailable".into());
        }
        let now = Instant::now();
        let rate = state.rates.entry(plugin.into()).or_insert((now, 0));
        if now.duration_since(rate.0) >= DURATION {
            *rate = (now, 0);
        }
        if rate.1 >= 60 {
            return Err("Host interaction limit reached".into());
        }
        rate.1 += 1;
        state.active = Some(Pending {
            id,
            plugin: plugin.into(),
            token: None,
            reply,
            terminal,
            committing: false,
            host_stream,
        });
        Ok((
            RequestGuard {
                interactions: self,
                window: window.clone(),
                id,
            },
            responses,
        ))
    }

    pub(super) async fn review_host_stream(
        &self,
        window: &WebviewWindow,
        plugin: &InstalledPlugin,
        mut event: Value,
        active: impl Fn() -> Result<(), String>,
    ) -> Result<Option<ReviewedHostStream<'_>>, String> {
        active()?;
        let (guard, mut responses) = self.begin(window, &plugin.id, false, true)?;
        event["requestId"] = json!(guard.id);
        event["pluginId"] = json!(plugin.id);
        event["pluginVersion"] = json!(plugin.active_version);
        event["expiresAt"] =
            json!(chrono::Utc::now().timestamp_millis() + DURATION.as_millis() as i64);
        let mut remember = false;
        let review = async {
            if event["phase"] != "commit" {
                self.present(window, guard.id, event.clone())?;
                let response = receive_action(&mut responses).await?;
                active()?;
                match response["action"].as_str() {
                    Some("cancel") => return Ok(None),
                    Some("submit") => remember = response["remember"] == true,
                    _ => return Err("Host stream review did not authorize the connection".into()),
                }
            }
            event["phase"] = json!("commit");
            self.present(window, guard.id, event)?;
            let response = responses
                .recv()
                .await
                .ok_or("Host stream review was revoked")?;
            active()?;
            match response {
                Response::Stream(commit) => Ok::<_, String>(Some(commit)),
                Response::Action(action) if action["action"] == "cancel" => Ok(None),
                _ => Err("Host stream review did not commit".into()),
            }
        };
        let approved = tokio::time::timeout(DURATION, review)
            .await
            .map_err(|_| "Host stream review expired")??;
        Ok(approved.map(|commit| ReviewedHostStream {
            commit: *commit,
            remember,
            _guard: guard,
        }))
    }

    fn present(&self, window: &WebviewWindow, id: Uuid, mut event: Value) -> Result<(), String> {
        let token = Uuid::new_v4();
        {
            let mut state = self.0.lock().unwrap();
            let active = state
                .active
                .as_mut()
                .filter(|item| item.id == id)
                .ok_or("Host interaction was revoked")?;
            active.token = Some(token);
            active.committing = event["phase"] == "commit";
        }
        event["actionToken"] = json!(token);
        window
            .emit_to(EventTarget::webview_window(window.label()), EVENT, event)
            .map_err(|error| error.to_string())
    }
}

pub(super) struct ReviewedHostStream<'a> {
    pub(super) commit: HostStreamCommit,
    pub(super) remember: bool,
    _guard: RequestGuard<'a>,
}

async fn receive_action(responses: &mut mpsc::Receiver<Response>) -> Result<Value, String> {
    match responses.recv().await {
        Some(Response::Action(action)) => Ok(action),
        _ => Err("Host interaction was revoked".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn host_stream_commit_requires_native_options_and_consumes_its_token() {
        let interactions = Interactions::default();
        let id = Uuid::new_v4();
        let token = Uuid::new_v4();
        let (reply, mut received) = mpsc::channel(2);
        interactions.0.lock().unwrap().active = Some(Pending {
            id,
            token: Some(token),
            plugin: "test".into(),
            reply,
            terminal: false,
            committing: true,
            host_stream: true,
        });
        let response = json!({"requestId":id,"actionToken":token,"action":"commit"});
        assert_eq!(interactions.respond(&response).unwrap(), false);
        assert!(received.try_recv().is_err());

        let native_commit = interactions.commit_stream(
            &response,
            serde_json::from_value(json!({"hostname":"localhost","hostId":"test-server"})).unwrap(),
            Channel::new(|_| Ok(())),
        );
        let (native_commit, _) = tokio::join!(native_commit, async {
            let Some(Response::Stream(commit)) = received.recv().await else {
                panic!("Expected the native stream options");
            };
            assert_eq!(interactions.respond(&response).unwrap(), false);
            commit.completed.send(()).unwrap();
        });
        assert_eq!(native_commit.unwrap(), true);
        assert!(received.try_recv().is_err());
    }
}

fn current_terminal(app: &AppHandle, state: &State, selection: &Selection) -> bool {
    selection.expires > Instant::now()
        && state.target.as_ref() == Some(&selection.target)
        && flow::for_session(app, "main", &selection.target.session).is_some_and(|flow| {
            !flow.closed() && Weak::ptr_eq(&selection.flow, &Arc::downgrade(&flow))
        })
}

struct Contract {
    request: jsonschema::Validator,
    vault_request: jsonschema::Validator,
    response: jsonschema::Validator,
    input: jsonschema::Validator,
    target: jsonschema::Validator,
}

fn contract() -> Result<&'static Contract, String> {
    static CONTRACT: OnceLock<Result<Contract, String>> = OnceLock::new();
    CONTRACT
        .get_or_init(|| {
            let base = crate::plugins::package::contract_schema()?;
            let build = |name: &str| {
                let mut schema = base.clone();
                schema["$ref"] = json!(format!("#/$defs/{name}"));
                jsonschema::draft202012::options()
                    .offline()
                    .should_validate_formats(true)
                    .build(&schema)
                    .map_err(|error| error.to_string())
            };
            Ok(Contract {
                request: build("HostInteractionRequest")?,
                vault_request: build("VaultHostActionRequest")?,
                response: build("HostInteractionResponse")?,
                input: build("HostSingleLineInputText")?,
                target: build("HostTerminalTarget")?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

struct RequestGuard<'a> {
    interactions: &'a Interactions,
    window: WebviewWindow,
    id: Uuid,
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.interactions.0.lock().unwrap();
        if state
            .active
            .as_ref()
            .is_some_and(|entry| entry.id == self.id)
        {
            state.active = None;
        }
        drop(state);
        let _ = self.window.emit_to(
            EventTarget::webview_window(self.window.label()),
            EVENT,
            json!({"requestId": self.id, "closed": true}),
        );
    }
}

impl Plugins {
    pub(super) async fn interact(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        params: &Value,
    ) -> Result<Value, String> {
        self.interact_with_stream_permission(app, plugin, runtime, params, "network.stream")
            .await
    }

    pub(super) async fn interact_with_stream_permission(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        params: &Value,
        stream_permission: &str,
    ) -> Result<Value, String> {
        let kind = field(params, "kind")?;
        let vault = matches!(
            kind,
            "vault.selectHosts" | "vault.requestHostDraft" | "vault.requestConnect"
        );
        let stream_review = matches!(kind, "network.stream.confirm" | "network.stream.tlsConfirm");
        let schema = contract()?;
        let request = if vault || stream_review {
            &schema.vault_request
        } else {
            &schema.request
        };
        request
            .validate(params)
            .map_err(|_| "Host interaction request is invalid")?;
        if vault
            && !["required", "optional"].iter().any(|key| {
                array(&plugin.manifest["features"][*key])
                    .iter()
                    .any(|value| value == "vault.host-actions")
            })
        {
            return Err("Vault host actions feature was not declared".into());
        }
        let target = if vault && !params["target"].is_null() {
            Some(self.vault_hosts.target(plugin, runtime, params)?)
        } else {
            None
        };
        let durable_host = if kind == "vault.requestConnect" {
            params["hostBindingToken"]
                .as_str()
                .map(|token| self.bound_vault_host(plugin, token))
                .transpose()?
        } else {
            None
        };
        let selection = match kind {
            "terminal.selection.read" | "terminal.input.propose" => {
                let feature = if kind == "terminal.selection.read" {
                    "terminal.selection-sharing"
                } else {
                    "terminal.input-drafts"
                };
                if !["required", "optional"].iter().any(|key| {
                    array(&plugin.manifest["features"][*key])
                        .iter()
                        .any(|value| value == feature)
                }) {
                    return Err("Terminal sharing feature was not declared".into());
                }
                let handle = if kind == "terminal.input.propose" {
                    Some(field(params, "handle")?)
                } else {
                    None
                };
                Some(self.interactions.terminal(app, plugin, runtime, handle)?)
            }
            _ => None,
        };
        let (permission, resource) = match kind {
            "clipboard.read" => ("clipboard.read", "clipboard:text"),
            "clipboard.write" => ("clipboard.write", "clipboard:text"),
            "input" | "quickPick" | "confirm" | "openExternalUrl" => ("ui.interact", "*"),
            "terminal.selection.read" => ("terminal.selection.read", "*"),
            "terminal.input.propose" => ("terminal.input.propose", "*"),
            "vault.selectHosts" => ("vault.metadata", "*"),
            "vault.requestHostDraft" => ("vault.write", "*"),
            "vault.requestConnect" => ("ui.interact", "*"),
            "network.stream.confirm" | "network.stream.tlsConfirm" => {
                (stream_permission, field(params, "endpoint")?)
            }
            _ => return Err("Host interaction operation is unavailable".into()),
        };
        if !declarations(plugin).any(|(name, resources)| {
            name == permission
                && (stream_review
                    || resources.is_empty()
                    || resources.iter().any(|item| item == resource || item == "*"))
        }) {
            return Err(format!("Plugin permission is undeclared: {permission}"));
        }
        let revision = self.permissions.revision(plugin);
        let modes = self.read_values(&self.file(plugin, "permissions"))?;
        let mode = modes
            .get(permission)
            .and_then(Value::as_str)
            .unwrap_or(if vault { "ask" } else { "allow" });
        if mode == "deny" {
            return Err("Plugin permission is disabled".into());
        }
        let window = app
            .get_webview_window("main")
            .ok_or("Host interactions require the focused main window")?;
        let active = || -> Result<(), String> {
            app.state::<AppLock>().require_unlocked()?;
            if !window.is_visible().unwrap_or(false)
                || !window.is_focused().unwrap_or(false)
                || app.get_webview_window(runtime).is_none()
                || revision != self.permissions.revision(plugin)
                || !self.store.get(&plugin.id)?.is_some_and(|current| {
                    current.enabled && current.archive_sha256 == plugin.archive_sha256
                })
            {
                return Err("Host interaction was revoked or the main window lost focus".into());
            }
            if let Some(selection) = &selection
                && !current_terminal(app, &self.interactions.0.lock().unwrap(), selection)
            {
                return Err("Selected terminal connection changed".into());
            }
            if target.is_some() {
                self.vault_hosts.target(plugin, runtime, params)?;
            }
            if let (Some(host), Some(token)) = (&durable_host, params["hostBindingToken"].as_str())
                && self.bound_vault_host(plugin, token)? != *host
            {
                return Err("Saved host binding changed".into());
            }
            Ok(())
        };
        if serde_json::to_vec(params)
            .map_err(|error| error.to_string())?
            .len()
            > 4_259_840
        {
            return Err("Host interaction exceeds its size limit".into());
        }
        let mut normalized = params.clone();
        if kind == "openExternalUrl" {
            let url = field(params, "url")?;
            if url.chars().any(|char| char.is_ascii_control()) {
                return Err("External URL is invalid".into());
            }
            let url = url::Url::parse(url).map_err(|error| error.to_string())?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err("Only HTTPS URLs without credentials may be opened".into());
            }
            normalized["url"] = json!(url.as_str());
        }
        if kind == "quickPick" {
            let items = array(&params["items"]);
            let mut ids = HashSet::new();
            if !items.iter().all(|item| ids.insert(item["id"].as_str())) {
                return Err("Host interaction choice IDs must be unique".into());
            }
        }
        if kind == "clipboard.write" {
            bounded_clipboard(field(params, "text")?)?;
        }
        if kind == "terminal.input.propose" {
            let text = field(params, "text")?;
            if text.len() > 4096 || text.contains('\0') {
                return Err("Terminal input draft exceeds its limit".into());
            }
        }
        active()?;
        let (_guard, mut responses) =
            self.interactions
                .begin(&window, &plugin.id, selection.is_some(), false)?;
        let id = _guard.id;
        if mode == "allow" && kind.starts_with("clipboard.") {
            let value = self
                .clipboard_interaction(kind, &normalized, &active)
                .await?;
            self.permissions
                .audit(&plugin.id, "ui.interaction", permission, mode);
            return Ok(json!({"cancelled": false, "value": value}));
        }
        let mut event = json!({"requestId": id, "pluginId": plugin.id, "pluginVersion": plugin.active_version,
            "expiresAt": chrono::Utc::now().timestamp_millis() + DURATION.as_millis() as i64,
            "phase": "request", "request": normalized, "permissionMode": mode});
        if let Some(selection) = &selection {
            event["terminalSessionId"] = json!(selection.target.session);
            event["terminalRendererId"] = json!(selection.target.renderer);
            event["terminalLabel"] = json!(selection.target.label);
        }
        if let Some(target) = &target {
            event["vaultTarget"] = target.clone();
        }
        if let Some(host) = &durable_host {
            event["vaultTarget"] = json!({"resourceId":host,"revision":"durable"});
            event["durableHostId"] = json!(host);
        }
        let flow = async {
            self.interactions.present(&window, id, event.clone())?;
            let response = receive_action(&mut responses).await?;
            active()?;
            if response["action"] == "cancel" {
                return Ok(json!({"cancelled": true}));
            }
            if stream_review {
                if response["action"] != "submit" {
                    return Err("Network stream review action is invalid".into());
                }
                return Ok(
                    json!({"cancelled":false, "approved":true, "remember":response["remember"] == true}),
                );
            }
            if vault {
                if response["action"] != "submit" {
                    return Err("Host action was cancelled or invalid".into());
                }
                if kind == "vault.selectHosts" {
                    let selected =
                        self.selected_vault_hosts(plugin, runtime, &normalized, &response)?;
                    self.permissions.audit(&plugin.id, kind, permission, mode);
                    return Ok(selected);
                }
                if kind == "vault.requestHostDraft" {
                    super::extensions::validate(
                        if target.is_some() {
                            "VaultHostEditFields"
                        } else {
                            "VaultHostCreateFields"
                        },
                        &response["draft"],
                    )?;
                    event["reviewedDraft"] = response["draft"].clone();
                } else if !response["scriptsRun"].is_boolean() {
                    return Err("Connection script disclosure is required".into());
                }
                event["phase"] = json!("commit");
                self.interactions.present(&window, id, event)?;
                let commit = receive_action(&mut responses).await?;
                if commit["action"] == "cancel" {
                    return Ok(json!({"cancelled":true}));
                }
                if commit["action"] != "commit" {
                    return Err("Host action did not commit".into());
                }
                let complete = receive_action(&mut responses).await?;
                active()?;
                if complete["action"] != "complete" {
                    return Err("Host action did not complete".into());
                }
                self.permissions.audit(&plugin.id, kind, permission, mode);
                return Ok(
                    json!({"cancelled":false,"status":if kind == "vault.requestConnect" { "requested" } else { "saved" }}),
                );
            }
            let value = if matches!(kind, "clipboard.read" | "terminal.selection.read")
                && response["action"] == "preview"
            {
                let preview = if kind == "terminal.selection.read" {
                    let text = field(&response, "value")?;
                    if text.is_empty() || text.len() > 4096 || text.contains('\0') {
                        return Err("Select between 1 and 4096 bytes of terminal text".into());
                    }
                    if mode == "allow" {
                        let value = self.interactions.issue_selection(
                            app,
                            selection.clone().unwrap(),
                            json!(text),
                        )?;
                        self.permissions
                            .audit(&plugin.id, "ui.interaction", permission, mode);
                        return Ok(json!({"cancelled": false, "value": value}));
                    }
                    json!(text)
                } else {
                    self.clipboard_interaction(kind, &normalized, &active)
                        .await?
                };
                event["phase"] = json!("preview");
                event["previewText"] = preview.clone();
                self.interactions.present(&window, id, event)?;
                let response = receive_action(&mut responses).await?;
                active()?;
                match response["action"].as_str() {
                    Some("cancel") => return Ok(json!({"cancelled": true})),
                    Some("submit") => {
                        if let Some(selection) = &selection {
                            self.interactions
                                .issue_selection(app, selection.clone(), preview)?
                        } else {
                            preview
                        }
                    }
                    _ => return Err("Host interaction action is invalid".into()),
                }
            } else {
                if response["action"] != "submit"
                    || matches!(kind, "clipboard.read" | "terminal.selection.read")
                {
                    return Err("Host interaction action is invalid".into());
                }
                match kind {
                    "input" => {
                        let text = field(&response, "value")?;
                        if text.len() > 4096
                            || text.contains('\0')
                            || !contract()?.input.is_valid(&response["value"])
                        {
                            return Err("Host input must be a single line".into());
                        }
                        json!(text)
                    }
                    "quickPick" => {
                        let choice = field(&response, "value")?;
                        if !array(&params["items"])
                            .iter()
                            .any(|item| item["id"] == choice)
                        {
                            return Err("Host interaction choice is invalid".into());
                        }
                        json!(choice)
                    }
                    "openExternalUrl" => {
                        crate::external_links::open_external_link(
                            window.clone(),
                            field(&normalized, "url")?.into(),
                        )
                        .await?;
                        json!(true)
                    }
                    "clipboard.write" => {
                        self.clipboard_interaction(kind, &normalized, &active)
                            .await?
                    }
                    _ => json!(true),
                }
            };
            self.permissions
                .audit(&plugin.id, "ui.interaction", permission, mode);
            Ok(json!({"cancelled": false, "value": value}))
        };
        tokio::time::timeout(DURATION, flow)
            .await
            .map_err(|_| "Host interaction expired")?
    }

    async fn clipboard_interaction(
        &self,
        kind: &str,
        request: &Value,
        active: &impl Fn() -> Result<(), String>,
    ) -> Result<Value, String> {
        active()?;
        let text = if kind == "clipboard.write" {
            Some(bounded_clipboard(field(request, "text")?)?.to_owned())
        } else {
            None
        };
        let result = tauri::async_runtime::spawn_blocking(move || {
            let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
            if let Some(text) = text {
                clipboard
                    .set_text(text)
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>(json!(true))
            } else {
                let text = match clipboard.get_text() {
                    Ok(text) => text,
                    Err(arboard::Error::ContentNotAvailable) => String::new(),
                    Err(error) => return Err(error.to_string()),
                };
                Ok(json!(bounded_clipboard(&text)?))
            }
        })
        .await
        .map_err(|error| error.to_string())??;
        active()?;
        Ok(result)
    }
}

fn bounded_clipboard(text: &str) -> Result<&str, String> {
    if text.len() > CLIPBOARD_BYTES || text.contains('\0') {
        return Err("Host interaction text exceeds its limit".into());
    }
    Ok(text)
}
