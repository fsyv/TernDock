use std::collections::HashMap;

use serde_json::{Value, json};

use super::{
    CODEX_STATUS_TIMEOUT,
    environment::{self, Environment},
    resolve_selected, run,
};

pub(super) async fn check(
    env: &Environment,
    path: Option<&str>,
    settings: Option<&HashMap<String, String>>,
) -> Value {
    let path = path.map(str::trim).filter(|path| !path.is_empty());
    let Some(binary) = resolve_selected(env, "codex", path) else {
        return unknown(match path {
            Some(path) => format!("Codex CLI path not found: {path}"),
            None => "Codex CLI not found".into(),
        });
    };
    let child_env = env.with_status_homes(settings);
    let result = match run(
        &binary,
        &["login", "status"],
        &child_env,
        CODEX_STATUS_TIMEOUT,
    )
    .await
    {
        Ok(result) => result,
        Err(error) => return unknown(error),
    };
    let output = result.merged();
    let mut state = normalize_state(&output);
    let custom = custom_provider(&child_env, settings);
    if custom.is_some() && state != "connected_chatgpt" {
        state = "connected_custom_config";
    }
    json!({"state":state,"isConnected":state.starts_with("connected_"),"rawOutput":output,
        "exitCode":result.exit_code,"customConfig":custom})
}

fn unknown(error: String) -> Value {
    json!({"state":"unknown","isConnected":false,"rawOutput":error,"exitCode":null,"customConfig":null})
}

pub(super) fn normalize_state(output: &str) -> &'static str {
    let output = output.to_lowercase();
    if output.contains("logged in using chatgpt") {
        return "connected_chatgpt";
    }
    if output.contains("logged in using an api key") || output.contains("logged in using api key") {
        return "connected_api_key";
    }
    if output.contains("not logged in") {
        return "not_logged_in";
    }
    "unknown"
}

fn custom_provider(env: &Environment, settings: Option<&HashMap<String, String>>) -> Option<Value> {
    let file = env
        .config_directory("CODEX_HOME", ".codex")?
        .join("config.toml");
    let bytes = environment::read_bounded(&file)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let (root, providers) = read_config(text);
    let name = root
        .get("model_provider")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty() && *v != "openai")?;
    let provider = providers.get(name)?;
    let env_key = provider
        .get("env_key")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty());
    let env_key_value = env_key
        .and_then(|key| env.status_key(settings, key))
        .filter(|value| !value.trim().is_empty());
    let hardcoded = provider
        .get("api_key")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty());
    let auth_hash = hardcoded
        .or_else(|| env_key_value.as_deref().map(str::trim))
        .map(|material| {
            let digest = ring::digest::digest(&ring::digest::SHA256, material.as_bytes());
            digest
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        });
    Some(
        json!({"providerName":name,"displayName":provider.get("name").filter(|value| !value.is_empty()).copied().unwrap_or(name),
        "baseUrl":provider.get("base_url").filter(|value| !value.is_empty()),"envKey":env_key,"envKeyPresent":env_key_value.is_some(),
        "hasHardcodedApiKey":hardcoded.is_some(),"model":root.get("model").map(|v| v.trim()).filter(|v| !v.is_empty()),"authHash":auth_hash}),
    )
}

type Table<'a> = HashMap<&'a str, &'a str>;

fn read_config(text: &str) -> (Table<'_>, HashMap<&str, Table<'_>>) {
    let mut root = HashMap::new();
    let mut providers: HashMap<&str, Table<'_>> = HashMap::new();
    let mut current_provider = None;
    let mut at_top = true;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = strip_comment(line).trim();
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .filter(|section| !section.is_empty() && !section.contains(']'))
        {
            current_provider = section
                .trim()
                .strip_prefix("model_providers.")
                .filter(|name| !name.is_empty());
            at_top = false;
            if let Some(provider) = current_provider {
                providers.entry(provider).or_default();
            }
        } else if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let value = value.trim();
            if key
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
                && !value.is_empty()
            {
                let value = ['"', '\'']
                    .into_iter()
                    .find_map(|quote| {
                        value
                            .strip_prefix(quote)
                            .and_then(|value| value.strip_suffix(quote))
                    })
                    .unwrap_or(value);
                if at_top {
                    root.insert(key, value);
                } else if let Some(provider) = current_provider {
                    providers.entry(provider).or_default().insert(key, value);
                }
            }
        }
    }
    (root, providers)
}

fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    for (offset, ch) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if let Some(active) = quote {
            if active == '"' && ch == '\\' {
                escaped = true;
            }
            if ch == active {
                quote = None;
            }
        } else if matches!(ch, '"' | '\'') {
            quote = Some(ch);
        } else if ch == '#' {
            return &line[..offset];
        }
    }
    line
}
