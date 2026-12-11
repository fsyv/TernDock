use std::collections::HashMap;

use serde_json::{Map, Value, json};

const JSON_BYTES: usize = 128 * 1024;
const THEME_KEYS: [&str; 20] = [
    "background",
    "foreground",
    "cursor",
    "selection",
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "brightBlack",
    "brightRed",
    "brightGreen",
    "brightYellow",
    "brightBlue",
    "brightMagenta",
    "brightCyan",
    "brightWhite",
];

pub(super) fn bounded_json(value: &Value, label: &str) -> Result<(), String> {
    let mut stack = vec![(value, 0)];
    let mut nodes = 0;
    while let Some((item, depth)) = stack.pop() {
        nodes += 1;
        if depth > 128 || nodes > 100_000 {
            return Err(format!("{label} must be a bounded JSON value"));
        }
        match item {
            Value::Array(items) => stack.extend(items.iter().map(|item| (item, depth + 1))),
            Value::Object(items) => stack.extend(items.values().map(|item| (item, depth + 1))),
            _ => {}
        }
    }
    if serde_json::to_vec(value)
        .map_err(|error| error.to_string())?
        .len()
        > JSON_BYTES
    {
        return Err(format!("{label} must be a bounded JSON value"));
    }
    Ok(())
}

pub(super) fn bounded_text<'a>(
    value: &'a Value,
    label: &str,
    maximum: usize,
) -> Result<&'a str, String> {
    value
        .as_str()
        .filter(|text| !text.contains('\0') && (1..=maximum).contains(&text.encode_utf16().count()))
        .ok_or_else(|| format!("{label} is invalid"))
}

fn visible<'a>(value: &'a Value, label: &str, maximum: usize) -> Result<&'a str, String> {
    let text = bounded_text(value, label, maximum)?;
    if text
        .chars()
        .any(|c| matches!(c as u32, 0..=0x1f | 0x7f..=0x9f | 0x202a..=0x202e | 0x2066..=0x2069))
    {
        return Err(format!("{label} contains unsafe control characters"));
    }
    Ok(text)
}

pub(super) fn integer(value: &Value, minimum: i64, maximum: i64) -> Option<i64> {
    value
        .as_f64()
        .filter(|v| v.fract() == 0.0 && *v >= minimum as f64 && *v <= maximum as f64)
        .map(|v| v as i64)
}

fn positive_line(value: &Value) -> bool {
    value.as_f64().is_some_and(|v| v >= 1.0 && v.fract() == 0.0)
}

pub(super) fn session_snapshot(value: &Value) -> Result<Value, String> {
    if !value.is_object() {
        return Err("Terminal session snapshot must be an object".into());
    }
    let protocol = value["protocol"]
        .as_str()
        .filter(|protocol| {
            (1..=256).contains(&protocol.len())
                && protocol.as_bytes()[0].is_ascii_alphanumeric()
                && protocol
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        })
        .ok_or("Terminal session protocol is invalid")?;
    let status = value["status"]
        .as_str()
        .filter(|status| matches!(*status, "connecting" | "connected" | "disconnected"))
        .ok_or("Terminal session status is invalid")?;
    let shell = if value["shellType"].is_null() {
        None
    } else {
        Some(
            value["shellType"]
                .as_str()
                .filter(|shell| {
                    matches!(*shell, "posix" | "fish" | "powershell" | "cmd" | "unknown")
                })
                .ok_or("Terminal session shell type is invalid")?,
        )
    };
    let alternate = if value["alternateScreen"].is_null() {
        None
    } else {
        Some(
            value["alternateScreen"]
                .as_bool()
                .ok_or("Terminal alternate-screen state is invalid")?,
        )
    };
    let session_id = bounded_text(&value["sessionId"], "Terminal session ID", 256)?;
    let mut result = json!({"sessionId": session_id});
    for (key, label, max) in [
        ("hostId", "Terminal host ID", 512),
        ("workspaceId", "Terminal workspace ID", 512),
    ] {
        if !value[key].is_null() {
            result[key] = json!(bounded_text(&value[key], label, max)?);
        }
    }
    result["protocol"] = json!(protocol);
    result["status"] = json!(status);
    for (key, label, max) in [
        ("cwd", "Terminal working directory", 4096),
        ("title", "Terminal title", 1024),
    ] {
        if !value[key].is_null() {
            result[key] = json!(bounded_text(&value[key], label, max)?);
        }
    }
    if let Some(shell) = shell {
        result["shellType"] = json!(shell);
    }
    for (key, label) in [("cols", "column count"), ("rows", "row count")] {
        if !value[key].is_null() {
            let dimension = integer(&value[key], 1, 16_384)
                .ok_or_else(|| format!("Terminal session {label} is invalid"))?;
            result[key] = json!(dimension);
        }
    }
    if let Some(alternate) = alternate {
        result["alternateScreen"] = json!(alternate);
    }
    Ok(result)
}

pub(super) fn session_event(value: &Value) -> Result<Value, String> {
    let kind = value["type"]
        .as_str()
        .filter(|kind| {
            matches!(
                *kind,
                "snapshot"
                    | "created"
                    | "connected"
                    | "reconnected"
                    | "cwdChanged"
                    | "titleChanged"
                    | "resized"
                    | "alternateScreenChanged"
                    | "commandSubmitted"
                    | "commandCompleted"
                    | "disconnected"
                    | "disposed"
            )
        })
        .ok_or("Terminal session event is invalid")?;
    let session = session_snapshot(&value["session"])?;
    let mut event = json!({"type":kind,"session":session});
    if !value["exitCode"].is_null() {
        let code = integer(
            &value["exitCode"],
            -9_007_199_254_740_991,
            9_007_199_254_740_991,
        )
        .ok_or("Terminal session exit code is invalid")?;
        event["exitCode"] = json!(code);
    }
    bounded_json(&event, "Terminal session event")?;
    Ok(event)
}

pub(super) fn payload(kind: &str, payload: &Value) -> Result<(), String> {
    match kind {
        "terminal.completion" => {
            let input = visible(&payload["input"], "Terminal completion input", 4096)?;
            if integer(&payload["cursor"], 0, input.encode_utf16().count() as i64).is_none() {
                return Err("Terminal completion cursor is invalid".into());
            }
            if !one_of(&payload["hostOs"], &["linux", "windows", "macos"]) {
                return Err("Terminal completion host OS is invalid".into());
            }
            if !payload["cwdSource"].is_null()
                && !one_of(&payload["cwdSource"], &["prompt", "fallback", "none"])
            {
                return Err("Terminal completion CWD source is invalid".into());
            }
            if integer(&payload["maximum"], 1, 100).is_none() {
                return Err("Terminal completion maximum is invalid".into());
            }
        }
        "terminal.decoration" => {
            visible(&payload["reason"], "Terminal decoration reason", 128)?;
        }
        "terminal.link" | "terminal.hover" => {
            visible(&payload["line"], "Terminal Provider line", 8192)?;
            if !positive_line(&payload["bufferLineNumber"]) {
                return Err("Terminal Provider buffer line number is invalid".into());
            }
        }
        "terminal.matcher" => {
            matcher_lines(payload)?;
        }
        "terminal.semantic" => {
            visible(&payload["command"], "Terminal semantic command", 4096)?;
        }
        "terminal.prompt" => {
            if payload["reason"] != "commandCompleted" {
                return Err("Terminal prompt reason is invalid".into());
            }
            prompt_line(payload)?;
        }
        "terminal.background" => {
            visible(&payload["reason"], "Terminal background reason", 128)?;
            color(&payload["terminalBackground"], "Terminal background color")?;
        }
        "terminal.theme" => {
            visible(&payload["reason"], "Terminal theme reason", 128)?;
            let theme = record(&payload["currentTheme"], "Current terminal theme")?;
            if !theme
                .get("type")
                .is_some_and(|v| one_of(v, &["dark", "light"]))
            {
                return Err("Current terminal theme type is invalid".into());
            }
            let colors = record(
                &payload["currentTheme"]["colors"],
                "Current terminal theme colors",
            )?;
            for key in THEME_KEYS {
                let value = colors
                    .get(key)
                    .filter(|value| value.is_string())
                    .ok_or_else(|| format!("Current terminal theme {key} is required"))?;
                color(value, &format!("Current terminal theme {key}"))?;
            }
            if colors.keys().any(|key| !THEME_KEYS.contains(&key.as_str())) {
                return Err("Current terminal theme contains an unknown color".into());
            }
        }
        _ => return Err("Terminal Provider kind is invalid".into()),
    }
    Ok(())
}

pub(super) fn result(kind: &str, result: &Value, payload: &Value) -> Result<(), String> {
    match kind {
        "terminal.completion" => completion(result),
        "terminal.decoration" => decoration(result),
        "terminal.link" => ranges(result, payload, "Terminal link", "links", |item| {
            let uri = visible(&item["uri"], "Terminal link URI", 2048)?;
            let url = url::Url::parse(uri).map_err(|_| "Invalid URL")?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err("Terminal link URI is invalid".into());
            }
            optional_visible(&item["label"], "Terminal link label", 256)
        }),
        "terminal.hover" => ranges(result, payload, "Terminal hover", "hovers", |item| {
            visible(&item["contents"], "Terminal hover contents", 2048).map(|_| ())
        }),
        "terminal.matcher" => matcher(result, payload),
        "terminal.semantic" => {
            record(result, "Terminal semantic result")?;
            visible(&payload["command"], "Terminal semantic command", 4096)?;
            optional_visible(
                &result["classification"],
                "Terminal semantic classification",
                128,
            )?;
            optional_visible(
                &result["description"],
                "Terminal semantic description",
                1024,
            )?;
            for key in ["destructive", "idempotent"] {
                if !result[key].is_null() && !result[key].is_boolean() {
                    return Err(format!("Terminal semantic {key} flag is invalid"));
                }
            }
            if !result["annotations"].is_null() {
                annotations(&result["annotations"], "Terminal semantic annotations")?;
            }
            Ok(())
        }
        "terminal.prompt" => {
            record(result, "Terminal prompt result")?;
            prompt_line(payload)?;
            annotations(&result["annotations"], "Terminal prompt annotations")
        }
        "terminal.background" => background(result),
        "terminal.theme" => {
            let fields = record(result, "Terminal theme result")?;
            let colors = record(&result["colors"], "Terminal theme colors")?;
            if fields.keys().any(|key| key != "colors")
                || colors.keys().any(|key| !THEME_KEYS.contains(&key.as_str()))
            {
                return Err("Terminal theme result contains an unknown property".into());
            }
            for (key, value) in colors {
                color(value, &format!("Terminal theme {key}"))?;
            }
            Ok(())
        }
        _ => Err("Terminal Provider kind is invalid".into()),
    }
}

fn completion(result: &Value) -> Result<(), String> {
    record(result, "Terminal completion result")?;
    for item in array(&result["items"], 0, 100, "Terminal completion items")? {
        record(item, "Terminal completion item")?;
        let text = visible(&item["text"], "Terminal completion text", 4096)?;
        if !item["displayText"].is_null()
            && visible(
                &item["displayText"],
                "Terminal completion display text",
                4096,
            )? != text
        {
            return Err("Terminal completion display text must match the inserted text".into());
        }
        optional_visible(
            &item["description"],
            "Terminal completion description",
            2048,
        )?;
        if !item["score"].is_null() && !item["score"].is_number() {
            return Err("Terminal completion score is invalid".into());
        }
    }
    Ok(())
}

fn decoration(result: &Value) -> Result<(), String> {
    record(result, "Terminal decoration result")?;
    for rule in array(&result["rules"], 0, 64, "Terminal decoration rules")? {
        record(rule, "Terminal decoration rule")?;
        visible(&rule["id"], "Terminal decoration rule ID", 128)?;
        visible(&rule["label"], "Terminal decoration rule label", 256)?;
        for pattern in array(
            &rule["patterns"],
            1,
            16,
            "Terminal decoration rule patterns",
        )? {
            visible(pattern, "Terminal decoration pattern", 512)?;
        }
        if !rule["color"].is_string() {
            return Err("Terminal decoration rule color is required".into());
        }
        color(&rule["color"], "Terminal decoration rule color")?;
    }
    Ok(())
}

fn matcher_lines(payload: &Value) -> Result<HashMap<&str, usize>, String> {
    let mut lines = HashMap::new();
    let mut count = 0;
    for item in array(&payload["lines"], 1, 32, "Terminal matcher payload lines")? {
        record(item, "Terminal matcher payload line")?;
        let id = visible(&item["lineId"], "Terminal matcher line ID", 64)?;
        let line = visible(&item["line"], "Terminal matcher line", 8192)?
            .encode_utf16()
            .count();
        count += line;
        if count > 96 * 1024 {
            return Err("Terminal matcher payload exceeds its line budget".into());
        }
        if lines.insert(id, line).is_some() {
            return Err("Terminal matcher line IDs must be unique".into());
        }
        if !positive_line(&item["bufferLineNumber"]) {
            return Err("Terminal matcher buffer line number is invalid".into());
        }
    }
    Ok(lines)
}

fn matcher(result: &Value, payload: &Value) -> Result<(), String> {
    record(result, "Terminal matcher result")?;
    let lines = matcher_lines(payload)?;
    for item in array(&result["matches"], 0, 64, "Terminal matcher result")? {
        record(item, "Terminal matcher item")?;
        let id = visible(&item["lineId"], "Terminal matcher line ID", 64)?;
        if !lines
            .get(id)
            .is_some_and(|length| valid_range(item, *length))
        {
            return Err("Terminal matcher range is invalid".into());
        }
        visible(&item["label"], "Terminal matcher label", 256)?;
        if !item["severity"].is_null()
            && !one_of(&item["severity"], &["info", "warning", "error", "success"])
        {
            return Err("Terminal matcher severity is invalid".into());
        }
        color(&item["color"], "Terminal matcher color")?;
    }
    Ok(())
}

fn prompt_line(payload: &Value) -> Result<(), String> {
    if !payload["promptLine"].is_null() {
        visible(&payload["promptLine"], "Terminal prompt line", 8192)?;
        if !positive_line(&payload["bufferLineNumber"]) {
            return Err("Terminal prompt buffer line number is invalid".into());
        }
    } else if !payload["bufferLineNumber"].is_null() {
        return Err("Terminal prompt line number requires a prompt line".into());
    }
    Ok(())
}

fn background(result: &Value) -> Result<(), String> {
    record(result, "Terminal background result")?;
    if !result["refreshAfterMs"].is_null()
        && integer(&result["refreshAfterMs"], 250, 60_000).is_none()
    {
        return Err("Terminal background refresh cadence is invalid".into());
    }
    for layer in array(&result["layers"], 0, 4, "Terminal background layers")? {
        record(layer, "Terminal background layer")?;
        visible(&layer["id"], "Terminal background layer ID", 128)?;
        if !layer["color"].is_string() {
            return Err("Terminal background layer color is required".into());
        }
        color(&layer["color"], "Terminal background layer color")?;
        if !layer["opacity"].is_null()
            && layer["opacity"]
                .as_f64()
                .is_none_or(|value| !(0.0..=0.35).contains(&value))
        {
            return Err("Terminal background layer opacity is invalid".into());
        }
    }
    Ok(())
}

fn annotations(value: &Value, label: &str) -> Result<(), String> {
    for annotation in array(value, 0, 8, label)? {
        record(annotation, &format!("{label} item"))?;
        visible(&annotation["text"], &format!("{label} text"), 512)?;
        color(&annotation["color"], &format!("{label} color"))?;
    }
    Ok(())
}

fn ranges<F>(
    value: &Value,
    payload: &Value,
    label: &str,
    property: &str,
    item_check: F,
) -> Result<(), String>
where
    F: Fn(&Value) -> Result<(), String>,
{
    record(value, &format!("{label} result"))?;
    let items = array(&value[property], 0, 64, &format!("{label} result"))?;
    let length = payload["line"]
        .as_str()
        .map(|line| line.encode_utf16().count())
        .filter(|length| *length <= 8192)
        .ok_or_else(|| format!("{label} payload line is invalid"))?;
    for item in items {
        record(item, &format!("{label} item"))?;
        if !valid_range(item, length) {
            return Err(format!("{label} range is invalid"));
        }
        item_check(item)?;
    }
    Ok(())
}

fn valid_range(item: &Value, line_len: usize) -> bool {
    let max = line_len as i64;
    integer(&item["start"], 0, max)
        .is_some_and(|start| integer(&item["length"], 1, max - start).is_some())
}

fn optional_visible(value: &Value, label: &str, maximum: usize) -> Result<(), String> {
    if !value.is_null() {
        visible(value, label, maximum)?;
    }
    Ok(())
}

fn color(value: &Value, label: &str) -> Result<(), String> {
    if value.is_null() {
        return Ok(());
    }
    let value = visible(value, label, 9)?;
    if !matches!(value.as_bytes(), [b'#', digits @ ..] if matches!(digits.len(), 6|8) && digits.iter().all(u8::is_ascii_hexdigit))
    {
        return Err(format!("{label} is invalid"));
    }
    Ok(())
}

fn one_of(value: &Value, choices: &[&str]) -> bool {
    value
        .as_str()
        .is_some_and(|string| choices.contains(&string))
}

fn record<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{label} must be an object"))
}

fn array<'a>(
    value: &'a Value,
    minimum: usize,
    maximum: usize,
    label: &str,
) -> Result<&'a [Value], String> {
    value
        .as_array()
        .filter(|array| (minimum..=maximum).contains(&array.len()))
        .map(Vec::as_slice)
        .ok_or_else(|| format!("{label} is invalid"))
}
