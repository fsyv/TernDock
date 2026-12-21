use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio_util::sync::CancellationToken;

use super::{InstalledPlugin, Plugins, array, field, localize, localized_entry};
use crate::app_lock::AppLock;

const PROVIDER_JSON: usize = 128 * 1024;

#[derive(Default)]
pub(super) struct Extensions(Mutex<HashMap<(String, String), Arc<CancellationToken>>>);

impl Extensions {
    pub(super) fn cancel(&self, owner: &str, id: &str) -> bool {
        if let Some(token) = self.0.lock().unwrap().get(&(owner.into(), id.into())) {
            token.cancel();
            true
        } else {
            false
        }
    }

    pub(super) fn close(&self, owner: Option<&str>) {
        self.0.lock().unwrap().retain(|(label, _), token| {
            if owner.is_some_and(|owner| owner != label) {
                return true;
            }
            token.cancel();
            false
        });
    }

    pub(super) fn register(&self, owner: &str, id: &str) -> Result<ExtensionRequest<'_>, String> {
        if id.contains('\0') || !(1..=128).contains(&id.encode_utf16().count()) {
            return Err("Plugin extension request ID is invalid".into());
        }
        let key = (owner.to_owned(), id.to_owned());
        let mut pending = self.0.lock().unwrap();
        if pending.len() >= 64 || pending.contains_key(&key) {
            return Err("Plugin extension request limit reached or ID is already in use".into());
        }
        let token = Arc::new(CancellationToken::new());
        pending.insert(key.clone(), token.clone());
        Ok(ExtensionRequest {
            extensions: self,
            key,
            token,
        })
    }
}

pub(super) struct ExtensionRequest<'a> {
    extensions: &'a Extensions,
    key: (String, String),
    pub(super) token: Arc<CancellationToken>,
}

impl Drop for ExtensionRequest<'_> {
    fn drop(&mut self) {
        let mut active = self.extensions.0.lock().unwrap();
        // Window teardown can release a request ID before this task is polled again.
        if active
            .get(&self.key)
            .is_some_and(|token| Arc::ptr_eq(token, &self.token))
        {
            active.remove(&self.key);
        }
    }
}

struct Call<'a> {
    request_id: &'a str,
    kind: &'a str,
    provider_id: &'a str,
    operation: &'a str,
    payload: &'a Value,
    deadline_ms: u64,
}

fn permission(kind: &str) -> Result<&'static str, String> {
    match kind {
        "connection" => Ok("provider.connection"),
        "authentication" => Ok("provider.authentication"),
        "importer" => Ok("provider.importer"),
        "sync" => Ok("provider.sync"),
        _ => Err("Extension Provider kind is invalid".into()),
    }
}

pub(super) fn validate(name: &str, value: &Value) -> Result<(), String> {
    static SCHEMA: OnceLock<Result<HashMap<&'static str, jsonschema::Validator>, String>> =
        OnceLock::new();
    let schema = SCHEMA
        .get_or_init(|| {
            let base = crate::plugins::package::contract_schema()?;
            [
                "ProviderRequest",
                "NativeDesktopOpen",
                "NativeDesktopReady",
                "NativeDesktopVideo",
                "NativeDesktopGrant",
                "ProviderResult",
            "SecretLeaseRef",
            "PluginNetworkAuthorization",
            "AuthenticationResult",
                "ConnectionValidateResult",
                "ConnectionProbeResult",
                "ConnectionOpenResult",
                "ConnectionControlPayload",
                "ConnectionResizePayload",
                "ConnectionSignalPayload",
                "ConnectionStatusResult",
                "ConnectionControlResult",
                "ImporterDetectResult",
                "ImporterParseResult",
                "ImporterRecord",
                "SyncConnectResult",
                "SyncDisconnectResult",
                "SyncGetAccountResult",
                "SyncCapabilitiesResult",
            "SyncReadObjectResult",
            "SyncWriteObjectResult",
                "SyncDeleteObjectResult",
                "SnippetListParams",
                "SnippetGetParams",
                "SnippetSaveParams",
                "SnippetDeleteParams",
                "TerminalReadScreenParams",
                "WorkspaceFocusTabParams",
                "VaultHostSelectedResources",
                "VaultHostBindingRevokeParams",
                "VaultResolveHostBindingsParams",
                "VaultHostMetadata",
                "VaultHostCreateFields",
                "VaultHostEditFields",
                "VaultUpdateHostNotesParams",
                "VaultUpdateHostTagsParams",
                "PluginAIHostRequest",
                "PluginAIHostResponse",
                "PluginAIEmptyParams",
                "PluginSelectedContextRef",
                "PluginSelectedContextListResult",
                "PluginSelectedContextContent",
                "PluginAIChatResult",
                "PluginAIStartTurnParams",
                "PluginAITurnResult",
                "PluginAITurnRef",
                "PluginAIStreamEvent",
                "PluginAIBooleanResult",
                "PluginAIChatRef",
                "PluginAIRegisterToolsParams",
                "PluginAISetContextParams",
                "PluginAIOpenSidebarParams",
                "PluginAICloseSidebarParams",
            ]
            .into_iter()
            .map(|name| {
                let mut schema = base.clone();
                schema["$ref"] = json!(format!("#/$defs/{name}"));
                let validator = jsonschema::draft202012::options()
                    .offline()
                    .should_validate_formats(true)
                    .build(&schema)
                    .map_err(|error| error.to_string())?;
                Ok((name, validator))
            })
            .collect()
        })
        .as_ref()
        .map_err(Clone::clone)?;
    schema
        .get(name)
        .filter(|schema| schema.is_valid(value))
        .ok_or_else(|| format!("Plugin {name} violates its contract"))?;
    Ok(())
}

impl Plugins {
    pub(super) fn list_extensions(&self, options: &Value) -> Result<Value, String> {
        let kind = field(options, "kind")?;
        permission(kind)?;
        let locale = options["locale"].as_str().unwrap_or("en");
        let mut results = Vec::new();
        for plugin in self.store.list()?.into_iter().filter(|item| item.enabled) {
            let name = plugin
                .manifest
                .get("displayName")
                .unwrap_or(&plugin.manifest["name"]);
            for provider in array(&plugin.manifest["contributes"]["providers"])
                .iter()
                .filter(|value| value["kind"] == kind)
            {
                results.push(json!({"pluginId": plugin.id, "pluginVersion": plugin.active_version,
                    "pluginDisplayName": localize(name, locale), "provider": localized_entry(provider, locale, &["label", "description"])}));
            }
        }
        Ok(json!(results))
    }

    pub(super) fn extension_provider(
        &self,
        kind: &str,
        id: &str,
    ) -> Result<(InstalledPlugin, Value), String> {
        self.store
            .list()?
            .into_iter()
            .filter(|item| item.enabled)
            .find_map(|plugin| {
                let provider = array(&plugin.manifest["contributes"]["providers"])
                    .iter()
                    .find(|entry| entry["id"] == id && entry["kind"] == kind)?
                    .clone();
                Some((plugin, provider))
            })
            .ok_or_else(|| "Plugin extension Provider is unavailable".into())
    }

    pub(super) async fn extension_invoke(
        &self,
        window: &WebviewWindow,
        request: &Value,
    ) -> Result<Value, String> {
        let id = field(request, "requestId")?;
        let kind = field(request, "kind")?;
        let operation = field(request, "operation")?;
        let definition = match (kind, operation) {
            ("connection", "validateConfiguration") => "ConnectionValidateResult",
            ("connection", "probe") => "ConnectionProbeResult",
            ("importer", "detect") => "ImporterDetectResult",
            ("sync", "connect") => "SyncConnectResult",
            ("sync", "disconnect") => "SyncDisconnectResult",
            ("sync", "getAccount") => "SyncGetAccountResult",
            ("sync", "getCapabilities") => "SyncCapabilitiesResult",
            ("sync", "deleteObject") => "SyncDeleteObjectResult",
            _ => {
                return Err(
                    "Stateful Provider operations require their dedicated host workflow".into(),
                );
            }
        };
        let deadline_ms = if request["deadlineMs"].is_null() {
            30_000
        } else {
            request["deadlineMs"]
                .as_u64()
                .filter(|value| (1..=300_000).contains(value))
                .ok_or("Extension Provider deadline is invalid")?
        };
        let call = Call {
            request_id: id,
            kind,
            provider_id: field(request, "providerId")?,
            operation,
            payload: &request["payload"],
            deadline_ms,
        };
        let running = self.extensions.register(window.label(), id)?;
        let result = tokio::select! {
            biased;
            _ = running.token.cancelled() => return Err("Plugin extension request was cancelled".into()),
            result = self.invoke_extension(window.app_handle(), window.label(), call) => result?,
        };
        validate(definition, &result)?;
        Ok(result)
    }

    async fn invoke_extension(
        &self,
        app: &AppHandle,
        owner: &str,
        call: Call<'_>,
    ) -> Result<Value, String> {
        let (plugin, provider) = self.extension_provider(call.kind, call.provider_id)?;
        let permission = permission(call.kind)?;
        let revision = self.permissions.revision(&plugin);
        let mut request = json!({"providerId": call.provider_id, "operation": call.operation,
            "requestId": call.request_id, "deadlineMs": call.deadline_ms});
        if !call.payload.is_null() {
            request["payload"] = call.payload.clone();
        }
        if serde_json::to_vec(&request).map_err(super::error)?.len() > PROVIDER_JSON {
            return Err("Plugin extension Provider payload is too large".into());
        }
        validate("ProviderRequest", &request)?;
        if let (Some(schema), Some(config)) = (
            provider.get("configurationSchema"),
            call.payload.get("configuration"),
        ) {
            let mut schema = schema.clone();
            if call.kind == "sync" {
                let properties = schema["properties"].clone();
                if let Some(required) = schema["required"].as_array_mut() {
                    required.retain(|name| {
                        name.as_str().is_none_or(|name| {
                            !matches!(
                                name,
                                "password" | "token" | "secret" | "apiKey" | "accessToken"
                            ) && properties[name]["writeOnly"] != true
                        })
                    });
                }
            }
            let validator = jsonschema::draft202012::options()
                .offline()
                .build(&schema)
                .map_err(super::error)?;
            validator.validate(config).map_err(|error| {
                format!("Provider configuration failed host schema validation: {error}")
            })?;
        }
        self.authorize_resource(
            app,
            owner,
            &plugin,
            (permission, call.provider_id),
            "Use plugin extension Provider",
            None,
        )
        .await?;
        let guest = {
            let _guard = self.mutation.lock().await;
            self.assert_extension(app, &plugin, &revision)?;
            self.ensure(app, plugin.clone()).await?
        };
        request["kind"] = json!(call.kind);
        let raw = guest.provide(request, call.deadline_ms).await?;
        self.assert_extension(app, &plugin, &revision)?;
        if serde_json::to_vec(&raw).map_err(super::error)?.len() > PROVIDER_JSON {
            return Err("Plugin extension Provider result is too large".into());
        }
        validate("ProviderResult", &raw)?;
        if raw["requestId"] != call.request_id {
            return Err("Plugin extension Provider returned a mismatched request ID".into());
        }
        match raw["status"].as_str() {
            Some("ok") => Ok(raw.get("result").cloned().unwrap_or(Value::Null)),
            Some("cancelled") => Err("Plugin extension request was cancelled".into()),
            _ => Err(raw["error"]["message"]
                .as_str()
                .unwrap_or("Plugin extension Provider failed")
                .into()),
        }
    }

    pub(super) fn assert_extension(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        revision: &str,
    ) -> Result<(), String> {
        app.state::<AppLock>().require_unlocked()?;
        if self.permissions.revision(plugin) != revision
            || !self.store.get(&plugin.id)?.is_some_and(|current| {
                current.enabled && current.archive_sha256 == plugin.archive_sha256
            })
        {
            return Err("Plugin extension Provider changed during the request".into());
        }
        Ok(())
    }
}
