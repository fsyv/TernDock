use std::borrow::Cow;
use std::collections::HashSet;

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

pub fn normalize(data: &Value) -> Value {
    let mut models = Vec::new();
    for provider in data["providers"].as_array().into_iter().flatten() {
        let id = if present(&provider["id"]) {
            &provider["id"]
        } else {
            &provider["providerID"]
        };
        if !present(id) || id.as_str() == Some("mimo") {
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
