use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::{items, strings, text};

pub(crate) fn validate_setting_value(setting: &Value, value: &Value) -> Result<(), String> {
    if setting.get("pattern").is_some()
        && value.as_str().is_some_and(|text| text.encode_utf16().count() > 4096) {
        return Err("Plugin setting exceeds the patterned text limit".into());
    }
    let mut setting = setting.clone();
    if setting["secret"] == true {
        setting["secret"] = Value::Bool(false);
        setting["control"] = Value::String("text".into());
    }
    setting["default"] = value.clone();
    validate_setting(&setting).map_err(|error| format!("Invalid plugin setting value: {error}"))
}

pub(super) fn validate_setting(setting: &Value) -> Result<(), String> {
    let control = text(&setting["control"]);
    let default = setting.get("default");
    let secret = setting["secret"] == true;
    let sync = setting["sync"] == true;
    let choice = matches!(control, "radio" | "select" | "multiselect");
    let collection = matches!(control, "list" | "table");
    let numeric = matches!(control, "number" | "slider");
    if secret && (default.is_some() || control != "password" || sync) {
        return Err("must use password control without a default or sync when secret".into());
    }
    if control == "password" && !secret {
        return Err("must be marked secret".into());
    }
    if sync
        && (matches!(text(&setting["scope"]), "device" | "session")
            || matches!(control, "file" | "directory"))
    {
        return Err("cannot sync a device, session, file, or directory value".into());
    }
    if choice != setting.get("options").is_some()
        || (choice && items(&setting["options"]).next().is_none())
    {
        return Err("has invalid options for its control".into());
    }
    let mut option_values = HashSet::new();
    for option in items(&setting["options"]) {
        let value = text(&option["value"]);
        if !option_values.insert(value) {
            return Err(format!("has duplicate option value '{value}'"));
        }
    }
    let min = setting["minimum"].as_f64();
    let max = setting["maximum"].as_f64();
    let step = setting["step"].as_f64();
    if (control == "slider" && (min.is_none() || max.is_none()))
        || (!numeric && (min.is_some() || max.is_some() || step.is_some()))
        || min.zip(max).is_some_and(|(min, max)| min > max)
    {
        return Err("has invalid numeric bounds for its control".into());
    }
    if let Some(pattern) = setting["pattern"].as_str() {
        if !matches!(control, "text" | "textarea" | "password") {
            return Err("must not declare a text pattern".into());
        }
        static UNSAFE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\(\?|\\(?:[1-9]|k<)|\)(?:[*+?]|\{[0-9]+(?:,[0-9]*)?\})").unwrap()
        });
        if pattern.is_empty()
            || pattern.encode_utf16().count() > 512
            || UNSAFE_PATTERN.is_match(pattern)
        {
            return Err("pattern uses an unsafe regular-expression feature".into());
        }
        let pattern = Regex::new(pattern).map_err(|_| "pattern is invalid".to_owned())?;
        if default
            .and_then(Value::as_str)
            .is_some_and(|value| !pattern.is_match(value))
        {
            return Err("default does not match its pattern".into());
        }
    }
    if collection != setting.get("valueSchema").is_some()
        || (!collection && setting["sortable"] == true)
    {
        return Err("has invalid valueSchema or sorting for its control".into());
    }
    if let Some(schema) = setting.get("valueSchema") {
        validate_restricted(schema, Some("array"))?;
        let validator = jsonschema::draft202012::options()
            .offline()
            .build(schema)
            .map_err(|error| format!("valueSchema is invalid: {error}"))?;
        if default.is_some_and(|default| !validator.is_valid(default)) {
            return Err("default does not match valueSchema".into());
        }
    }
    if let Some(default) = default {
        let valid = match control {
            "switch" => default.is_boolean(),
            "radio" | "select" => default
                .as_str()
                .is_some_and(|value| option_values.contains(value)),
            "multiselect" => default.as_array().is_some_and(|values| {
                let mut selected = HashSet::new();
                values.iter().all(|value| {
                    value.as_str().is_some_and(|value| {
                        option_values.contains(value) && selected.insert(value)
                    })
                })
            }),
            "number" | "slider" => default.as_f64().is_some_and(|value| {
                min.is_none_or(|min| value >= min)
                    && max.is_none_or(|max| value <= max)
                    && step.is_none_or(|step| {
                        let count = (value - min.unwrap_or_default()) / step;
                        let delta = (count - count.round()).abs();
                        delta.is_nan() || delta <= 1e-9
                    })
            }),
            "list" | "table" => default.is_array(),
            "text" | "textarea" | "password" | "color" | "font" | "file" | "directory"
            | "keybinding" => default.is_string(),
            _ => true,
        };
        if !valid {
            return Err("has an invalid default".into());
        }
    }
    Ok(())
}

pub(super) fn validate_restricted(root: &Value, root_type: Option<&str>) -> Result<(), String> {
    let mut stack = vec![(root, 0)];
    let mut count = 0;
    while let Some((schema, depth)) = stack.pop() {
        count += 1;
        if count > 256 || depth > 8 {
            return Err("valueSchema is too complex".into());
        }
        let map = schema
            .as_object()
            .ok_or("valueSchema must contain plain schema objects")?;
        for keyword in map.keys().map(String::as_str) {
            if !matches!(
                keyword,
                "additionalProperties"
                    | "const"
                    | "enum"
                    | "items"
                    | "maxItems"
                    | "maxLength"
                    | "maximum"
                    | "minItems"
                    | "minLength"
                    | "minimum"
                    | "properties"
                    | "required"
                    | "type"
            ) {
                return Err(format!("valueSchema keyword is not allowed: {keyword}"));
            }
        }
        let kind = text(&schema["type"]);
        if !matches!(
            kind,
            "array" | "boolean" | "integer" | "null" | "number" | "object" | "string"
        ) {
            return Err("every valueSchema node must declare one supported type".into());
        }
        if depth == 0
            && let Some(required) = root_type
            && kind != required
        {
            return Err(format!("valueSchema root must use type {required}"));
        }
        let controls = [
            (
                &["items", "minItems", "maxItems"][..],
                kind == "array",
                "array",
            ),
            (
                &["properties", "required", "additionalProperties"][..],
                kind == "object",
                "object",
            ),
            (&["minLength", "maxLength"][..], kind == "string", "string"),
            (
                &["minimum", "maximum"][..],
                matches!(kind, "integer" | "number"),
                "number or integer",
            ),
        ];
        for (keys, possible, label) in controls {
            if !possible && keys.iter().any(|key| map.contains_key(*key)) {
                return Err(format!("valueSchema keywords require type {label}"));
            }
        }
        if kind == "array" {
            if !schema["items"].is_object() {
                return Err("array valueSchema nodes require one items schema".into());
            }
            stack.push((&schema["items"], depth + 1));
        } else if kind == "object" {
            let properties = schema["properties"]
                .as_object()
                .ok_or("object valueSchema nodes require properties")?;
            if schema["additionalProperties"] != false {
                return Err("object valueSchema nodes must deny additionalProperties".into());
            }
            for (name, child) in properties {
                if name.is_empty()
                    || name.encode_utf16().count() > 128
                    || name.contains('\0')
                    || matches!(name.as_str(), "__proto__" | "constructor" | "prototype")
                {
                    return Err(format!("valueSchema property name is invalid: {name}"));
                }
                stack.push((child, depth + 1));
            }
            if let Some(required) = map.get("required") {
                let names: HashSet<_> = strings(required).collect();
                if required
                    .as_array()
                    .is_none_or(|values| values.len() != names.len())
                    || names.iter().any(|name| !properties.contains_key(*name))
                {
                    return Err("valueSchema required fields are invalid".into());
                }
            }
        }
        for key in ["minItems", "maxItems", "minLength", "maxLength"] {
            if let Some(value) = map.get(key)
                && value
                    .as_f64()
                    .is_none_or(|v| !(0.0..=9007199254740991.0).contains(&v) || v.fract() != 0.0)
            {
                return Err(format!(
                    "valueSchema {key} must be a non-negative safe integer"
                ));
            }
        }
        for key in ["minimum", "maximum"] {
            if let Some(value) = map.get(key)
                && !value.is_number()
            {
                return Err(format!("valueSchema {key} must be finite"));
            }
        }
        for (min, max) in [
            ("minItems", "maxItems"),
            ("minLength", "maxLength"),
            ("minimum", "maximum"),
        ] {
            if schema[min]
                .as_f64()
                .zip(schema[max].as_f64())
                .is_some_and(|(min, max)| min > max)
            {
                return Err(format!("valueSchema {min} must not exceed {max}"));
            }
        }
        if kind == "integer"
            && schema["minimum"]
                .as_f64()
                .zip(schema["maximum"].as_f64())
                .is_some_and(|(min, max)| min.ceil() > max.floor())
        {
            return Err("valueSchema integer range must contain a valid integer".into());
        }
        if let Some(options) = map.get("enum")
            && options
                .as_array()
                .is_none_or(|v| v.is_empty() || v.len() > 256)
        {
            return Err("valueSchema enum is invalid".into());
        }
    }
    Ok(())
}
