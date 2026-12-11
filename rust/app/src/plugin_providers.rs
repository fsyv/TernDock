mod validation;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::plugins::{
    package,
    store::{InstalledPlugin, PackageStore},
};

const CANCELLED: i32 = -32001;
const DATA_LOSS: i32 = -32015;
const PROVIDERS_PER_REQUEST: usize = 32;
const REQUESTS_PER_OWNER: usize = 64;

#[derive(Clone, Copy)]
struct Operation {
    kind: &'static str,
    name: &'static str,
    permissions: &'static [&'static str],
}

const VISUAL_OUTPUT: &[&str] = &["provider.terminal", "terminal.output", "terminal.decorate"];
const VISUAL: &[&str] = &["provider.terminal", "terminal.decorate"];
const COMPLETION: &[&str] = &["provider.terminal", "terminal.complete"];
const SEMANTIC: &[&str] = &["provider.terminal", "terminal.input", "terminal.decorate"];
const OPERATIONS: [Operation; 9] = [
    Operation {
        kind: "terminal.completion",
        name: "provideCompletions",
        permissions: COMPLETION,
    },
    Operation {
        kind: "terminal.decoration",
        name: "provideDecorations",
        permissions: VISUAL_OUTPUT,
    },
    Operation {
        kind: "terminal.link",
        name: "provideLinks",
        permissions: VISUAL_OUTPUT,
    },
    Operation {
        kind: "terminal.hover",
        name: "provideHovers",
        permissions: VISUAL_OUTPUT,
    },
    Operation {
        kind: "terminal.matcher",
        name: "provideMatches",
        permissions: VISUAL_OUTPUT,
    },
    Operation {
        kind: "terminal.semantic",
        name: "provideSemantics",
        permissions: SEMANTIC,
    },
    Operation {
        kind: "terminal.prompt",
        name: "provideAnnotations",
        permissions: VISUAL_OUTPUT,
    },
    Operation {
        kind: "terminal.background",
        name: "provideBackgrounds",
        permissions: VISUAL,
    },
    Operation {
        kind: "terminal.theme",
        name: "provideTheme",
        permissions: VISUAL,
    },
];

fn operation(kind: &str) -> Result<Operation, String> {
    if matches!(
        kind,
        "terminal.interceptor.input" | "terminal.interceptor.output"
    ) {
        return Err(
            "Raw terminal interceptor providers require the privileged PR 6 transport".into(),
        );
    }
    OPERATIONS
        .iter()
        .find(|entry| entry.kind == kind)
        .copied()
        .ok_or_else(|| "Terminal Provider kind is invalid".into())
}

pub(crate) struct Invocation {
    pub plugin: InstalledPlugin,
    pub provider: Value,
    pub kind: &'static str,
    pub operation: &'static str,
    pub request_id: String,
    pub deadline_ms: u64,
    pub payload: Arc<Value>,
    pub permissions: &'static [&'static str],
}

impl Invocation {
    pub(crate) fn rpc_payload(&self) -> Value {
        let mut request = self.contract_request();
        request["kind"] = json!(self.kind);
        request
    }

    fn contract_request(&self) -> Value {
        json!({"providerId": self.provider["id"], "operation": self.operation,
            "requestId": self.request_id, "deadlineMs": self.deadline_ms, "payload": self.payload.as_ref()})
    }
}

pub(crate) struct Reply {
    pub runtime_id: String,
    pub result: Value,
}

pub(crate) struct Failure {
    pub code: i32,
    pub message: String,
}

impl Failure {
    fn cancelled() -> Self {
        Self {
            code: CANCELLED,
            message: "Terminal Provider request was cancelled".into(),
        }
    }

    fn invalid_result(error: String) -> Self {
        Self {
            code: DATA_LOSS,
            message: format!("Plugin Provider returned an invalid result: {error}"),
        }
    }
}

#[derive(Default)]
pub(crate) struct ProviderRequests(Mutex<HashMap<String, HashMap<String, CancellationToken>>>);

pub(crate) struct ActiveRequest<'a> {
    requests: &'a ProviderRequests,
    owner: String,
    id: String,
    token: CancellationToken,
}

impl ActiveRequest<'_> {
    pub(crate) fn token(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        if let Ok(mut owners) = self.requests.0.lock()
            && let Some(requests) = owners.get_mut(&self.owner)
        {
            if requests.get(&self.id) == Some(&self.token) {
                requests.remove(&self.id);
            }
            if requests.is_empty() {
                owners.remove(&self.owner);
            }
        }
    }
}

impl ProviderRequests {
    pub(crate) fn begin(&self, owner: &str, id: &str) -> Result<ActiveRequest<'_>, String> {
        validation::bounded_text(&json!(id), "Plugin terminal request ID", 128)?;
        let mut owners = self
            .0
            .lock()
            .map_err(|_| "Plugin terminal requests are unavailable")?;
        let requests = owners.entry(owner.into()).or_default();
        if requests.contains_key(id) {
            return Err("Plugin terminal request ID is already active".into());
        }
        if requests.len() >= REQUESTS_PER_OWNER {
            return Err("Too many active Plugin terminal requests".into());
        }
        let token = CancellationToken::new();
        requests.insert(id.into(), token.clone());
        Ok(ActiveRequest {
            requests: self,
            owner: owner.into(),
            id: id.into(),
            token,
        })
    }

    pub(crate) fn cancel(&self, owner: &str, id: &str) -> Result<bool, String> {
        validation::bounded_text(&json!(id), "Plugin terminal request ID", 128)?;
        let owners = self
            .0
            .lock()
            .map_err(|_| "Plugin terminal requests are unavailable")?;
        let token = owners.get(owner).and_then(|requests| requests.get(id));
        if let Some(token) = token {
            token.cancel();
        }
        Ok(token.is_some())
    }

    pub(crate) fn close_owner(&self, owner: &str) {
        if let Ok(mut owners) = self.0.lock()
            && let Some(requests) = owners.remove(owner)
        {
            for token in requests.into_values() {
                token.cancel();
            }
        }
    }
}

struct Provider {
    plugin: Arc<InstalledPlugin>,
    definition: Value,
}

impl Provider {
    fn id(&self) -> &str {
        self.definition["id"].as_str().unwrap_or_default()
    }

    fn view(&self, locale: &str) -> Value {
        let mut provider = self.definition.clone();
        provider["label"] = json!(localized(&provider["label"], locale));
        if !provider["description"].is_null() {
            provider["description"] = json!(localized(&provider["description"], locale));
        }
        let name = self
            .plugin
            .manifest
            .get("displayName")
            .unwrap_or(&self.plugin.manifest["name"]);
        json!({"pluginId": self.plugin.id, "pluginVersion": self.plugin.active_version,
            "pluginDisplayName": localized(name, locale), "provider": provider})
    }
}

fn localized<'a>(value: &'a Value, locale: &str) -> &'a str {
    let base = locale.split_once('-').map_or(locale, |(base, _)| base);
    value
        .as_str()
        .or_else(|| value[locale].as_str())
        .or_else(|| value[base].as_str())
        .or_else(|| value["en"].as_str())
        .or_else(|| value["default"].as_str())
        .or_else(|| value.as_object()?.values().next()?.as_str())
        .unwrap_or_default()
}

fn find_providers(
    store: &PackageStore,
    options: &Value,
    operation: Operation,
) -> Result<Vec<Provider>, String> {
    let preferred = match &options["preferredProviderIds"] {
        Value::Null => &[][..],
        Value::Array(ids) if ids.len() <= 256 => ids.as_slice(),
        _ => return Err("Preferred Terminal Provider IDs are invalid".into()),
    };
    let mut preferred_ids = HashMap::new();
    for (index, id) in preferred.iter().enumerate() {
        let id = id
            .as_str()
            .filter(|id| (1..=256).contains(&id.encode_utf16().count()))
            .ok_or("Preferred Terminal Provider IDs are invalid")?;
        if preferred_ids.insert(id, index).is_some() {
            return Err("Preferred Terminal Provider IDs are invalid".into());
        }
    }
    let mut providers = Vec::new();
    for plugin in store.list()? {
        if !plugin.enabled || plugin.runtime.quarantined_at.is_some() {
            continue;
        }
        let plugin = Arc::new(plugin);
        let Some(definitions) = plugin.manifest["contributes"]["providers"].as_array() else {
            continue;
        };
        providers.extend(
            definitions
                .iter()
                .filter(|value| value["kind"] == operation.kind)
                .map(|value| Provider {
                    plugin: plugin.clone(),
                    definition: value.clone(),
                }),
        );
    }
    let collator = icu_collator::Collator::try_new(Default::default(), Default::default())
        .map_err(|error| error.to_string())?;
    providers.sort_by(|a, b| {
        let rank = |p: &Provider| preferred_ids.get(p.id()).copied().unwrap_or(usize::MAX);
        rank(a)
            .cmp(&rank(b))
            .then_with(|| collator.compare(&a.plugin.id, &b.plugin.id))
            .then_with(|| collator.compare(a.id(), b.id()))
    });
    Ok(providers)
}

fn locale(options: &Value) -> Result<&str, String> {
    if options["locale"].is_null() {
        return Ok("en");
    }
    options["locale"]
        .as_str()
        .filter(|value| (1..=128).contains(&value.encode_utf16().count()))
        .ok_or_else(|| "Terminal Provider locale is invalid".into())
}

pub(crate) fn list(store: &PackageStore, options: &Value) -> Result<Value, String> {
    let operation = operation(options["kind"].as_str().unwrap_or_default())?;
    let locale = locale(options)?;
    let values: Vec<_> = find_providers(store, options, operation)?
        .iter()
        .map(|provider| provider.view(locale))
        .collect();
    Ok(json!(values))
}

pub(crate) async fn provide<F, Fut>(
    store: &PackageStore,
    request: &Value,
    cancellation: CancellationToken,
    invoke: F,
) -> Result<Value, String>
where
    F: Fn(Invocation, CancellationToken) -> Fut,
    Fut: Future<Output = Result<Reply, Failure>>,
{
    let operation = operation(request["kind"].as_str().unwrap_or_default())?;
    if validation::bounded_text(&request["operation"], "Terminal Provider operation", 128)?
        != operation.name
    {
        return Err("Terminal Provider operation does not match its kind".into());
    }
    let session = validation::session_snapshot(&request["session"])?;
    let request_payload = request.get("payload");
    if let Some(payload) = request_payload {
        validation::bounded_json(payload, "Provider payload")?;
    }
    let mut payload = match request_payload {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(other) => json!({"value":other}),
        None => json!({}),
    };
    payload["session"] = session;
    validation::bounded_json(&payload, "Provider request payload")?;
    validation::payload(operation.kind, &payload)?;
    locale(request)?;
    let providers = find_providers(store, request, operation)?;
    let deadline = match &request["deadlineMs"] {
        Value::Null => 1_500,
        value => validation::integer(value, 1, 300_000)
            .ok_or("Terminal Provider deadline is invalid")? as u64,
    };
    let contract = contract()?;
    let payload = Arc::new(payload);
    let results = futures_util::future::join_all(providers.into_iter().take(PROVIDERS_PER_REQUEST).map(|provider| {
        let invoke = &invoke;
        let token = cancellation.clone();
        let payload = payload.clone();
        async move {
            let request_id = format!("provider-{}", Uuid::new_v4());
            let mut response = json!({"pluginId": provider.plugin.id, "pluginVersion": provider.plugin.active_version,
                "providerId": provider.id(), "kind": operation.kind, "requestId": request_id});
            let pending = Invocation { plugin: provider.plugin.as_ref().clone(), provider: provider.definition, kind: operation.kind, operation: operation.name,
                request_id: request_id.clone(), deadline_ms: deadline, payload: payload.clone(), permissions: operation.permissions };
            let result = if !contract.request.is_valid(&pending.contract_request()) {
                Err(Failure { code: -32003, message: "Provider request is invalid".into() })
            } else {
                tokio::select! { biased;
                    _ = token.cancelled() => Err(Failure::cancelled()),
                    response = invoke(pending, token.clone()) => response.and_then(|reply| checked_response(contract, &request_id, operation.kind, &payload, reply)),
                }
            };
            match result {
                Ok(reply) => {
                    response["runtimeId"] = json!(reply.runtime_id);
                    if let Some(fields) = reply.result.as_object() {
                        for (key, value) in fields { response[key] = value.clone(); }
                    }
                }
                Err(error) if error.code == CANCELLED => response["status"] = json!("cancelled"),
                Err(error) => {
                    let message: String = error.message.chars().take(2048).collect();
                    response["status"] = json!("failed");
                    response["error"] = json!({"code":error.code,"message":if message.is_empty() { "Plugin Provider failed" } else { &message }});
                }
            }
            response
        }
    })).await;
    Ok(json!(results))
}

fn checked_response(
    contract: &Contract,
    id: &str,
    kind: &str,
    payload: &Value,
    reply: Reply,
) -> Result<Reply, Failure> {
    contract
        .result
        .validate(&reply.result)
        .map_err(|error| Failure::invalid_result(error.to_string()))?;
    validation::bounded_json(&reply.result, "Provider result").map_err(Failure::invalid_result)?;
    if reply.result["status"] == "ok" {
        validation::result(kind, &reply.result["result"], payload)
            .map_err(Failure::invalid_result)?;
    }
    if reply.result["requestId"] != id {
        return Err(Failure {
            code: DATA_LOSS,
            message: "Plugin Provider returned a mismatched request ID".into(),
        });
    }
    Ok(reply)
}

struct Contract {
    request: jsonschema::Validator,
    result: jsonschema::Validator,
}

fn contract() -> Result<&'static Contract, String> {
    static CONTRACT: OnceLock<Result<Contract, String>> = OnceLock::new();
    CONTRACT
        .get_or_init(|| {
            let schema = package::contract_schema()?;
            let build = |definition| {
                let mut schema = schema.clone();
                schema["$ref"] = json!(format!("#/$defs/{definition}"));
                jsonschema::draft202012::options()
                    .offline()
                    .build(&schema)
                    .map_err(|error| error.to_string())
            };
            Ok(Contract {
                request: build("ProviderRequest")?,
                result: build("ProviderResult")?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn normalized_session_event(value: &Value) -> Result<Value, String> {
    validation::session_event(value)
}

pub(crate) fn active_plugin_ids(store: &PackageStore) -> Result<Vec<String>, String> {
    let mut ids = HashSet::new();
    for plugin in store.list()? {
        if plugin.enabled
            && plugin.runtime.quarantined_at.is_none()
            && plugin.manifest["contributes"]["providers"]
                .as_array()
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|value| operation(value["kind"].as_str().unwrap_or_default()).is_ok())
                })
        {
            ids.insert(plugin.id);
        }
    }
    let mut ids: Vec<_> = ids.into_iter().collect();
    ids.sort();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_is_scoped_to_the_requesting_window_and_generation() {
        let requests = ProviderRequests::default();
        let original = requests.begin("main", "suggestion").unwrap();
        let other = requests.begin("editor", "suggestion").unwrap();
        assert!(requests.begin("main", "suggestion").is_err());
        assert!(requests.cancel("editor", "suggestion").unwrap());
        assert!(other.token().is_cancelled());
        assert!(!original.token().is_cancelled());
        requests.close_owner("main");
        assert!(original.token().is_cancelled());
        let replacement = requests.begin("main", "suggestion").unwrap();
        drop(original);
        assert!(requests.cancel("main", "suggestion").unwrap());
        assert!(replacement.token().is_cancelled());
    }

    #[test]
    fn visible_result_offsets_use_utf16_and_cannot_escape_the_source_line() {
        let payload = json!({"line":"📄文"});
        let result = |start, length| json!({"links":[{"start":start,"length":length,"uri":"https://example.org/"}]});
        assert!(validation::result("terminal.link", &result(0, 3), &payload).is_ok());
        assert!(validation::result("terminal.link", &result(2, 1), &payload).is_ok());
        assert!(validation::result("terminal.link", &result(2, 2), &payload).is_err());
    }
}
