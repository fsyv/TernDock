use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

fn entries(value: &Value) -> Vec<(Cow<'_, str>, &Value)> {
    if let Some(array) = value.as_array() {
        return array
            .iter()
            .enumerate()
            .map(|(index, value)| (Cow::Owned(index.to_string()), value))
            .collect();
    }
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut rows: Vec<_> = object
        .iter()
        .map(|(key, value)| (Cow::Borrowed(key.as_str()), value))
        .collect();
    rows.sort_by_key(|(key, _)| {
        key.parse::<u32>()
            .ok()
            .filter(|number| number.to_string() == key.as_ref())
            .unwrap_or(u32::MAX)
    });
    rows
}

fn present(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        _ => true,
    }
}

fn display(value: &Value) -> Cow<'_, str> {
    match value {
        Value::String(value) => Cow::Borrowed(value),
        Value::Object(_) => Cow::Borrowed("[object Object]"),
        Value::Array(values) => Cow::Owned(
            values
                .iter()
                .map(|item| {
                    if item.is_null() {
                        Cow::Borrowed("")
                    } else {
                        display(item)
                    }
                })
                .collect::<Vec<_>>()
                .join(","),
        ),
        value => Cow::Owned(value.to_string()),
    }
}

fn default_models(value: &Value) -> Vec<String> {
    let qualified = |provider: &str, model: &str| {
        if model.contains('/') {
            model.to_owned()
        } else {
            format!("{provider}/{model}")
        }
    };
    if let Some(model) = value.as_str() {
        return vec![model.to_owned()];
    }
    if let (Some(provider), Some(model)) = (value["providerID"].as_str(), value["modelID"].as_str())
    {
        return vec![format!("{provider}/{model}")];
    }
    if let Some(model) = value["model"].as_str() {
        return vec![
            value["provider"]
                .as_str()
                .map_or_else(|| model.to_owned(), |provider| qualified(provider, model)),
        ];
    }
    entries(value)
        .into_iter()
        .filter_map(|(provider, value)| {
            if let Some(model) = value
                .as_str()
                .filter(|model| !model.is_empty() && !provider.is_empty())
            {
                Some(qualified(&provider, model))
            } else {
                let model = value["modelID"].as_str()?;
                let provider = value["providerID"].as_str().unwrap_or(&provider);
                Some(format!("{provider}/{model}"))
            }
        })
        .collect()
}

fn provider_models(data: &Value, hidden_provider: Option<&str>) -> Vec<Value> {
    let mut models = Vec::new();
    for provider in data["providers"].as_array().into_iter().flatten() {
        let id = if present(&provider["id"]) {
            &provider["id"]
        } else {
            &provider["providerID"]
        };
        if !present(id) || hidden_provider.is_some_and(|hidden| id.as_str() == Some(hidden)) {
            continue;
        }
        let provider_name = if present(&provider["name"]) {
            display(&provider["name"])
        } else {
            display(id)
        };
        let id = display(id);
        for (model_id, info) in entries(&provider["models"]) {
            let name = if present(&info["name"]) {
                display(&info["name"])
            } else {
                Cow::Borrowed(model_id.as_ref())
            };
            models.push(
                json!({"id":format!("{id}/{model_id}"),"name":format!("{provider_name} {name}")}),
            );
        }
    }
    models
}

pub(super) fn mimo(data: &Value) -> Value {
    let models = provider_models(data, Some("mimo"));
    let visible: HashSet<_> = models
        .iter()
        .filter_map(|model| model["id"].as_str())
        .collect();
    let current = default_models(&data["default"])
        .into_iter()
        .find(|id| visible.contains(id.as_str()))
        .or_else(|| {
            models
                .first()
                .and_then(|model| model["id"].as_str())
                .map(str::to_owned)
        });
    json!({"currentModelId":current,"models":models})
}

fn default_v1(value: &Value) -> Option<String> {
    if let Some(id) = value.as_str() {
        return id.contains('/').then(|| id.to_owned());
    }
    if let Some(id) = value["model"].as_str().filter(|id| id.contains('/')) {
        return Some(id.to_owned());
    }
    for (provider, model) in [("providerID", "modelID"), ("provider", "model")] {
        if let (Some(provider), Some(model)) = (value[provider].as_str(), value[model].as_str()) {
            return Some(format!("{provider}/{model}"));
        }
    }
    entries(value).into_iter().find_map(|(provider, item)| {
        if let Some(id) = item
            .as_str()
            .filter(|id| !id.is_empty() && !provider.is_empty())
        {
            return Some(if id.contains('/') {
                id.to_owned()
            } else {
                format!("{provider}/{id}")
            });
        }
        let id = item["modelID"].as_str()?;
        let provider = item["providerID"].as_str().unwrap_or(&provider);
        Some(format!("{provider}/{id}"))
    })
}

pub(super) fn opencode_v1(data: &Value) -> Value {
    json!({"currentModelId":default_v1(&data["default"]),"models":provider_models(data, None)})
}

fn v2_id(model: &Value) -> Option<String> {
    let provider = model["providerID"]
        .as_str()
        .filter(|provider| !provider.is_empty());
    let catalog_id = model["id"].as_str().unwrap_or_default();
    if let Some(provider) = provider.filter(|_| !catalog_id.is_empty()) {
        let prefix = format!("{provider}/");
        return Some(if catalog_id.starts_with(&prefix) {
            catalog_id.to_owned()
        } else {
            format!("{prefix}{catalog_id}")
        });
    }
    if catalog_id.contains('/') {
        return Some(catalog_id.to_owned());
    }
    let provider = provider?;
    let id = model["modelID"].as_str().filter(|id| !id.is_empty())?;
    Some(format!("{provider}/{id}"))
}

pub(super) fn opencode_v2(models: &Value, providers: &Value, default: &Value) -> Value {
    let names: HashMap<_, _> = payload(providers)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|provider| {
            let id = provider["id"].as_str().filter(|id| !id.is_empty())?;
            let name = &provider["name"];
            Some((
                id,
                if present(name) {
                    display(name)
                } else {
                    Cow::Borrowed(id)
                },
            ))
        })
        .collect();
    let rows: Vec<_> = payload(models)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            if model["enabled"] == false {
                return None;
            }
            let id = v2_id(model)?;
            let (namespace, fallback) = id
                .split_once('/')
                .filter(|(provider, _)| !provider.is_empty())
                .unwrap_or((&id, &id));
            let provider = if present(&model["providerID"]) {
                display(&model["providerID"])
            } else {
                Cow::Borrowed(namespace)
            };
            let provider_name = names.get(provider.as_ref()).unwrap_or(&provider);
            let name = ["name", "modelID"]
                .into_iter()
                .find_map(|key| present(&model[key]).then(|| display(&model[key])))
                .unwrap_or(Cow::Borrowed(fallback));
            Some(json!({"id":id,"name":format!("{provider_name} {name}")}))
        })
        .collect();
    json!({"currentModelId":v2_id(payload(default)),"models":rows})
}

fn payload(value: &Value) -> &Value {
    value.get("data").unwrap_or(value)
}

pub(super) fn copilot(models: &Value) -> Vec<Value> {
    models
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| present(&model["id"]))
        .map(|model| {
            let id = &model["id"];
            let name = &model["name"];
            json!({"id":id,"name":if present(name) {name} else {id}})
        })
        .collect()
}
