//! The Rust port of `pathLikeCommand.cjs`.

#![forbid(unsafe_code)]

use serde_json::Value;

fn string_value(command: &Value) -> Result<String, String> {
    if crate::js::is_undefined(command) {
        return Ok("undefined".into());
    }
    if let Some(number) = crate::js::as_number(command) {
        return Ok(crate::js::number_to_string(number));
    }
    match command {
        Value::String(text) => Ok(text.clone()),
        Value::Array(items) => items
            .iter()
            .map(|value| {
                if value.is_null() || crate::js::is_undefined(value) {
                    Ok(String::new())
                } else {
                    string_value(value)
                }
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|strings| strings.join(",")),
        Value::Object(map) if map.contains_key("toString") => {
            Err("TypeError: Cannot convert object to primitive value".into())
        }
        Value::Object(_) => Ok("[object Object]".into()),
        _ => Ok(command.to_string()),
    }
}

fn normalize_command(command: &Value) -> Result<String, String> {
    if command.is_null()
        || command.as_bool() == Some(false)
        || crate::js::is_undefined(command)
        || crate::js::as_number(command).is_some_and(|n| n == 0.0 || n.is_nan())
    {
        return Ok(String::new());
    }
    Ok(string_value(command)?
        .trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
        .to_owned())
}

/// Port of `isPathLikeCommand` (`pathLikeCommand.cjs:3`).
pub fn is_path_like_command(command: serde_json::Value) -> Result<serde_json::Value, String> {
    let normalized = normalize_command(&command)?;
    let drive = matches!(normalized.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    Ok(Value::Bool(normalized.contains(['/', '\\']) || drive))
}

/// Port of `getCommandBasename` (`pathLikeCommand.cjs:8`).
pub fn get_command_basename(command: serde_json::Value) -> Result<serde_json::Value, String> {
    let normalized = normalize_command(&command)?;
    let name = normalized.rsplit(['\\', '/']).next().unwrap_or_default();
    Ok(Value::String(name.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn handles_both_path_separators_and_drive_relative_commands() {
        assert_eq!(is_path_like_command(json!("z:cmd")), Ok(json!(true)));
        assert_eq!(
            get_command_basename(json!(" \u{feff}C:\\Tools/pwsh.EXE ")),
            Ok(json!("pwsh.exe"))
        );
        assert_eq!(get_command_basename(json!("C:\\Tools\\")), Ok(json!("")));
    }
}
