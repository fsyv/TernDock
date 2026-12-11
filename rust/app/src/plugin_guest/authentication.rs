use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{
    Plugins, array, connections::call_provider, extensions::validate, field, runtime::Guest,
};

const EVENT: &str = "netcatty:plugins:authentication-challenge";

#[derive(Default)]
pub(super) struct Authentication(Mutex<HashMap<String, Challenge>>);

struct Challenge {
    owner: String,
    request: String,
    challenge: String,
    reply: oneshot::Sender<Result<Value, String>>,
}

impl Authentication {
    pub(super) fn reply(&self, window: &WebviewWindow, payload: &Value) -> Result<Value, String> {
        let token = field(payload, "challengeRequestId")?;
        let mut state = self.0.lock().unwrap();
        let found = state.get(token).is_some_and(|entry| {
            entry.owner == window.label()
                && payload["requestId"] == entry.request
                && payload["challengeId"] == entry.challenge
        });
        if !found {
            return Err("Plugin authentication challenge is not owned by this window".into());
        }
        let entry = state.remove(token).unwrap();
        let reply = if payload["cancelled"] == true {
            Err("Plugin authentication was cancelled".into())
        } else {
            Ok(payload["response"].clone())
        };
        let _ = entry.reply.send(reply);
        Ok(Value::Null)
    }

    async fn prompt(
        &self,
        window: &WebviewWindow,
        request: &str,
        challenge: &Value,
    ) -> Result<Value, String> {
        let token = Uuid::new_v4().to_string();
        let id = field(challenge, "id")?;
        let (reply, awaited) = oneshot::channel();
        {
            let mut pending = self.0.lock().unwrap();
            if pending.len() >= 32 {
                return Err("Plugin authentication challenge limit exceeded".into());
            }
            pending.insert(
                token.clone(),
                Challenge {
                    owner: window.label().into(),
                    request: request.into(),
                    challenge: id.into(),
                    reply,
                },
            );
        }
        let _guard = Pending {
            owner: self,
            window,
            token: &token,
            request,
            id,
        };
        window
            .emit_to(
                EventTarget::webview_window(window.label()),
                EVENT,
                json!({"requestId": request, "challengeRequestId": token, "challenge": challenge}),
            )
            .map_err(super::error)?;
        tokio::time::timeout(Duration::from_secs(120), awaited)
            .await
            .map_err(|_| "Plugin authentication challenge timed out")?
            .map_err(|_| "Plugin authentication was cancelled")?
    }
}

struct Pending<'a> {
    owner: &'a Authentication,
    window: &'a WebviewWindow,
    token: &'a str,
    request: &'a str,
    id: &'a str,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.owner.0.lock().unwrap().remove(self.token).is_some() {
            let _ = self.window.emit_to(EventTarget::webview_window(self.window.label()), EVENT,
                json!({"requestId": self.request, "challengeRequestId": self.token, "challengeId": self.id, "cancelled": true}));
        }
    }
}

struct Cleanup {
    app: AppHandle,
    guest: Arc<Guest>,
    provider: String,
    operation: String,
    complete: bool,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.app
            .state::<Plugins>()
            .leases
            .release_operation(self.guest.identity(), &self.operation);
        if self.complete {
            return;
        }
        let (guest, provider, operation) = (
            self.guest.clone(),
            self.provider.clone(),
            self.operation.clone(),
        );
        tauri::async_runtime::spawn(async move {
            let _ = call_provider(
                &guest,
                "authentication",
                &provider,
                "cancel",
                json!({"operationId": operation}),
                1_000,
            )
            .await;
        });
    }
}

impl Plugins {
    pub(super) async fn authenticate(
        &self,
        window: &WebviewWindow,
        request: &Value,
        connection_plugin: &str,
    ) -> Result<Value, String> {
        let app = window.app_handle();
        let provider = field(request, "authenticationProviderId")?;
        let request_id = field(request, "requestId")?;
        let (plugin, definition) = self.extension_provider("authentication", provider)?;
        let revision = self.permissions.revision(&plugin);
        let configuration = request
            .get("configuration")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(schema) = definition.get("configurationSchema") {
            jsonschema::draft202012::options()
                .offline()
                .build(schema)
                .map_err(super::error)?
                .validate(&configuration)
                .map_err(|error| {
                    format!("Authentication configuration failed host schema validation: {error}")
                })?;
        }
        self.authorize_resource(
            app,
            window.label(),
            &plugin,
            ("provider.authentication", provider),
            "Authenticate a plugin connection",
            None,
        )
        .await?;
        let guest = {
            let _guard = self.mutation.lock().await;
            self.assert_extension(app, &plugin, &revision)?;
            self.ensure(app, plugin.clone()).await?
        };
        let operation = format!("authentication:{}", Uuid::new_v4());
        let mut cleanup = Cleanup {
            app: app.clone(),
            guest: guest.clone(),
            provider: provider.into(),
            operation: operation.clone(),
            complete: false,
        };
        let mut payload = json!({"operationId": operation, "connectionProviderId": field(request, "providerId")?, "configuration": configuration});
        if let Some(credential) = request.get("credential") {
            payload["credential"] = credential.clone();
        }
        let mut reply =
            call_provider(&guest, "authentication", provider, "begin", payload, 30_000).await?;
        for index in 0..=32 {
            validate("AuthenticationResult", &reply)?;
            self.assert_extension(app, &plugin, &revision)?;
            match reply["status"].as_str() {
                Some("authenticated") => {
                    if reply["credential"]["kind"] == "secret" && connection_plugin != plugin.id {
                        return Err(
                            "Cross-plugin authentication must return a host-owned CredentialRef"
                                .into(),
                        );
                    }
                    cleanup.complete = true;
                    return Ok(reply["credential"].clone());
                }
                Some("challenge") if index < 32 => {}
                Some("challenge") => {
                    return Err("Plugin authentication challenge limit exceeded".into());
                }
                _ => {
                    cleanup.complete = true;
                    return Err(reply["message"]
                        .as_str()
                        .unwrap_or("Plugin authentication did not complete")
                        .into());
                }
            }
            let challenge = &reply["challenge"];
            let response = self
                .authentication
                .prompt(window, request_id, challenge)
                .await?;
            self.assert_extension(app, &plugin, &revision)?;
            let response = validate_response(challenge, response)?;
            let response = if matches!(challenge["kind"].as_str(), Some("password" | "otp")) {
                self.leases.challenge(
                    (&plugin.id, guest.identity(), &revision),
                    &operation,
                    field(&json!({"text": response}), "text")?.into(),
                )?
            } else {
                response
            };
            reply = call_provider(
                &guest,
                "authentication",
                provider,
                "respond",
                json!({"operationId": operation,
                "challengeId": challenge["id"], "response": response}),
                30_000,
            )
            .await?;
        }
        Err("Plugin authentication did not complete".into())
    }
}

fn validate_response(challenge: &Value, response: Value) -> Result<Value, String> {
    let valid = match challenge["kind"].as_str() {
        Some("text" | "password" | "otp") => response
            .as_str()
            .is_some_and(|text| !text.is_empty() && text.chars().count() <= 8192),
        Some("choice") => {
            let choices = array(&challenge["choices"]);
            let allowed = |answer: &Value| choices.iter().any(|choice| choice["id"] == *answer);
            if challenge["multiple"] == true {
                response.as_array().is_some_and(|answers| {
                    let mut seen = HashSet::new();
                    (1..=64).contains(&answers.len())
                        && answers.iter().all(|answer| {
                            answer.as_str().is_some_and(|id| seen.insert(id)) && allowed(answer)
                        })
                })
            } else {
                allowed(&response)
            }
        }
        _ => response.is_boolean(),
    };
    if valid {
        Ok(response)
    } else {
        Err("Plugin authentication response is invalid".into())
    }
}
