mod expression;

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

pub(crate) fn evaluate(expression: &Value, context: &Value) -> bool {
    match expression {
        Value::Null => true,
        Value::String(value) if value.is_empty() => true,
        Value::String(value) => expression::evaluate(value, context),
        _ => false,
    }
}

pub(crate) fn assert_key(plugin_id: &str, key: &str) -> Result<(), String> {
    static PLUGIN_ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$")
            .unwrap()
    });
    if plugin_id.len() > 128 || !PLUGIN_ID.is_match(plugin_id) {
        return Err("Plugin ID is invalid".into());
    }
    let suffix = key
        .strip_prefix(plugin_id)
        .and_then(|key| key.strip_prefix('.'))
        .unwrap_or_default();
    if key.len() > 256
        || !suffix
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        || suffix
            .bytes()
            .any(|byte| !byte.is_ascii_alphanumeric() && !b"_:-".contains(&byte))
    {
        return Err(format!(
            "Plugin Context Key must be namespaced to {plugin_id}"
        ));
    }
    Ok(())
}

pub(crate) fn platform_keybinding<'a>(binding: &'a Value, platform: &str) -> Option<&'a str> {
    let platform_key = match platform {
        "win32" | "windows" => "windows",
        "darwin" | "macos" => "mac",
        "linux" => "linux",
        _ => "key",
    };
    let selected = &binding[platform_key];
    if selected.is_null() {
        binding["key"].as_str()
    } else {
        selected.as_str()
    }
}

pub(crate) fn accelerator(shortcut: &str) -> Option<String> {
    if !(1..=128).contains(&shortcut.encode_utf16().count()) {
        return None;
    }
    let mut tokens = shortcut
        .split('+')
        .map(|token| token.trim_matches(expression::whitespace));
    let mut modifiers = Vec::new();
    let mut seen = HashSet::new();
    let mut primary = false;
    let mut key = None;
    for (index, token) in tokens.by_ref().enumerate() {
        if index >= 5 || key.is_some() {
            return None;
        }
        let lower = token.to_lowercase();
        if let Some(modifier) = modifier(&lower) {
            let is_primary = matches!(modifier, "Control" | "CommandOrControl" | "Command");
            if !seen.insert(modifier) || (is_primary && primary) {
                return None;
            }
            primary |= is_primary;
            modifiers.push(modifier);
        } else {
            key = Some(accelerator_key(&lower)?);
        }
    }
    let key = key?;
    modifiers.push(&key);
    Some(modifiers.join("+"))
}

fn modifier(token: &str) -> Option<&'static str> {
    Some(match token {
        "alt" | "option" => "Alt",
        "cmd" | "command" | "meta" => "Command",
        "cmdorctrl" | "commandorcontrol" | "mod" => "CommandOrControl",
        "control" | "ctrl" => "Control",
        "shift" => "Shift",
        _ => return None,
    })
}

fn accelerator_key(token: &str) -> Option<String> {
    if matches!(token.as_bytes(), [byte] if byte.is_ascii_alphanumeric())
        || token.strip_prefix('f').is_some_and(|num| {
            !num.starts_with('0')
                && num.bytes().all(|byte| byte.is_ascii_digit())
                && num
                    .parse::<u8>()
                    .is_ok_and(|value| (1..=24).contains(&value))
        })
    {
        return Some(token.to_ascii_uppercase());
    }
    Some(
        match token {
            "arrowdown" | "down" => "Down",
            "arrowleft" | "left" => "Left",
            "arrowright" | "right" => "Right",
            "arrowup" | "up" => "Up",
            "backspace" => "Backspace",
            "delete" => "Delete",
            "end" => "End",
            "enter" => "Enter",
            "escape" | "esc" => "Esc",
            "home" => "Home",
            "insert" => "Insert",
            "minus" => "-",
            "pagedown" => "PageDown",
            "pageup" => "PageUp",
            "plus" => "+",
            "space" => "Space",
            "tab" => "Tab",
            _ => return None,
        }
        .into(),
    )
}
