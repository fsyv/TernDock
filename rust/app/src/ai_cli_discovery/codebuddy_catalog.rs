use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    codex_app_server::Connection,
    environment::{Environment, read_bounded},
    resolve_selected,
};

pub(super) const EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];
pub(super) const STREAM_ARGS: &[&str] = &[
    "--input-format=stream-json",
    "--output-format=stream-json",
    "--verbose",
    "--setting-sources",
    "none",
    "--strict-mcp-config",
    "--tools",
    "",
    "--permission-mode",
    "dontAsk",
];
const CATALOG_SETTINGS: &[&str] = &[
    "--settings",
    r#"{"disableAllHooks":true}"#,
    "--no-session-persistence",
];
const PUBLIC_ACCOUNT_FIELDS: &[&str] = &[
    "email",
    "organization",
    "subscriptionType",
    "tokenSource",
    "apiKeySource",
    "uid",
    "nickname",
    "type",
    "userId",
    "userName",
    "userNickname",
];

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct McpServer {
    name: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    server_info: Option<McpServerInfo>,
}

#[derive(Deserialize, Serialize)]
struct McpServerInfo {
    name: String,
    version: String,
}

pub(super) async fn mcp_status(env: &Environment, command: Option<&str>) -> Value {
    let Ok((binary, script)) = launch(env, command) else {
        return json!({"ok":true,"servers":[]});
    };
    let servers = tokio::time::timeout(Duration::from_secs(28), async {
        let args = [
            &[
                "--input-format=stream-json",
                "--output-format=stream-json",
                "--verbose",
                "--tools",
                "",
                "--permission-mode",
                "dontAsk",
            ][..],
            CATALOG_SETTINGS,
        ]
        .concat();
        let mut child = Connection::spawn_in(
            &binary,
            script.as_deref(),
            &args,
            &env.codebuddy_catalog_child(),
            false,
            None,
        )
        .map_err(|_| "CodeBuddy CLI could not launch")?;
        request(&mut child, json!({"subtype":"initialize"})).await?;
        let mut result = request(&mut child, json!({"subtype":"mcp_status"})).await?;
        let servers = result["mcp_servers"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .filter_map(|server| serde_json::from_value::<McpServer>(server.take()).ok())
            .collect::<Vec<_>>();
        Ok::<_, String>(servers)
    })
    .await;
    json!({"ok":true,"servers":servers.ok().and_then(Result::ok).unwrap_or_default()})
}

async fn probe_legacy(
    env: &Environment,
    binary: &Path,
    script: Option<&Path>,
    directory: &Path,
) -> Result<Value, String> {
    let args = [STREAM_ARGS, CATALOG_SETTINGS].concat();
    let mut child = Connection::spawn_in(binary, script, &args, env, false, Some(directory))
        .map_err(|_| "CodeBuddy CLI could not launch")?;
    request(&mut child, json!({"subtype":"initialize"})).await
}

pub(super) async fn account_info(env: &Environment, command: Option<&str>) -> Value {
    let Ok((binary, script)) = launch(env, command) else {
        return json!({"ok":true,"account":null});
    };
    let account = tokio::time::timeout(Duration::from_secs(28), async {
        let directory = tempfile::Builder::new()
            .prefix("netcatty-codebuddy-account-")
            .tempdir()
            .map_err(|_| "CodeBuddy CLI workspace could not be created")?;
        probe_legacy(
            &env.codebuddy_catalog_child(),
            &binary,
            script.as_deref(),
            directory.path(),
        )
        .await
    })
    .await;
    let account = match account {
        Ok(Ok(response)) => {
            let mut account = response["account"].as_object().cloned().unwrap_or_default();
            account.retain(|key, value| {
                PUBLIC_ACCOUNT_FIELDS.contains(&key.as_str())
                    && (value.is_string() || value.is_number() || value.is_null())
            });
            Value::Object(account)
        }
        Ok(Err(_)) | Err(_) => Value::Null,
    };
    json!({"ok":true,"account":account})
}

pub(super) async fn list(
    env: &Environment,
    binary: &Path,
    script: Option<&Path>,
) -> Result<Value, String> {
    let workspace = tempfile::Builder::new()
        .prefix("netcatty-codebuddy-models-")
        .tempdir()
        .map_err(|_| "CodeBuddy model catalog could not prepare its working directory")?;
    let env = env.codebuddy_catalog_child();
    let start = |args: &[&str]| {
        Connection::spawn_in(binary, script, args, &env, false, Some(workspace.path()))
            .map_err(|_| "CodeBuddy model catalog could not launch".to_owned())
    };

    let session_id = uuid::Uuid::new_v4().to_string();
    let mut args = [STREAM_ARGS, CATALOG_SETTINGS].concat();
    args.extend(["--session-id", &session_id]);
    let v2 = match start(&args) {
        Ok(mut child) => v2_models(&mut child).await,
        Err(error) => Err(error),
    };
    let models = match v2 {
        Ok(models) => models,
        Err(_) => {
            let response = probe_legacy(&env, binary, script, workspace.path()).await?;
            map_models(&response["models"])
        }
    };
    Ok(json!({"ok":true,"currentModelId":null,"models":models}))
}

async fn v2_models(child: &mut Connection) -> Result<Vec<Value>, String> {
    initialize(child, None).await?;
    let models_request = json!({"subtype":"get_available_models"});
    let raw = request(child, models_request.clone()).await?;
    if raw["rawModels"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
    {
        return Ok(map_models(&raw["rawModels"]));
    }
    let simple = request(child, models_request).await?;
    Ok(map_models(&simple["availableModels"]))
}

pub(super) async fn initialize(
    child: &mut Connection,
    ask_user: Option<bool>,
) -> Result<(), String> {
    let mut payload = json!({"subtype":"initialize","hasPrompt":true});
    if let Some(ask_user) = ask_user {
        payload["capabilities"] = json!({"askUserQuestion":ask_user,"elicitation":{"form":true}});
    }
    request(child, payload).await.map(|_| ())
}

async fn request(child: &mut Connection, payload: Value) -> Result<Value, String> {
    let id = uuid::Uuid::new_v4().to_string();
    child
        .write(json!({"type":"control_request","request_id":id,"request":payload}))
        .await
        .map_err(|_| "CodeBuddy model catalog could not send a request")?;
    loop {
        let frame = child
            .next_message()
            .await
            .map_err(|_| "CodeBuddy closed during model discovery")?;
        if frame["type"] == "control_request" {
            return Err("CodeBuddy requested an interaction during model discovery".into());
        }
        if frame["type"] != "control_response" || frame["response"]["request_id"] != id {
            continue;
        }
        let response = &frame["response"];
        if response["subtype"] != "success" {
            return Err("CodeBuddy rejected its model discovery request".into());
        }
        return Ok(response["response"].clone());
    }
}

fn map_models(models: &Value) -> Vec<Value> {
    models
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = first_text(model, &["id", "modelId", "value"])?;
            let name = first_text(model, &["name", "displayName"]).unwrap_or(id);
            let reasoning = &model["reasoning"];
            let advertised = reasoning["supportedEfforts"].as_array();
            let selected: Vec<_> = EFFORTS
                .iter()
                .copied()
                .filter(|level| {
                    advertised.is_some_and(|items| items.iter().any(|item| item == *level))
                })
                .collect();
            let levels = if selected.is_empty() {
                EFFORTS
            } else {
                &selected
            };
            let default = reasoning["defaultEffort"]
                .as_str()
                .filter(|level| levels.contains(level))
                .unwrap_or_else(|| {
                    if levels.contains(&"medium") {
                        "medium"
                    } else {
                        levels[0]
                    }
                });
            let mut row = json!({
                "id":id,"name":name,"thinkingLevels":levels,
                "defaultThinkingLevel":default,"encodeDefaultThinking":false
            });
            if let Some(description) = model.get("description") {
                row["description"] = description.clone();
            }
            Some(row)
        })
        .collect()
}

fn first_text<'a>(model: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|key| model[*key].as_str())
        .find(|text| !text.is_empty())
}

pub(super) fn launch(
    env: &Environment,
    command: Option<&str>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let configured = command
        .map(str::trim)
        .filter(|command| command.contains(['/', '\\', ':']))
        .or_else(|| {
            env.get("CODEBUDDY_CODE_PATH")
                .map(str::trim)
                .filter(|path| !path.is_empty())
        });
    let path = configured
        .map(Path::new)
        .filter(|path| path.is_file())
        .and_then(|path| std::path::absolute(path).ok())
        .or_else(|| resolve_selected(env, "codebuddy", configured))
        .ok_or("CodeBuddy CLI was not found")?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let script = match extension.as_str() {
        "exe" | "com" => return Ok((path, None)),
        "js" | "mjs" | "cjs" => path,
        "cmd" | "bat" | "ps1" => {
            shim_entry(&path).ok_or("CodeBuddy npm shim does not resolve to its CLI entry point")?
        }
        "" => shim_entry(&path).unwrap_or(path),
        _ => return Err("CodeBuddy requires a native executable or JavaScript entry point".into()),
    };
    let node = env
        .resolve("node")
        .ok_or("Node.js was not found for the configured CodeBuddy entry point")?;
    Ok((node, Some(script)))
}

fn shim_entry(path: &Path) -> Option<PathBuf> {
    let directory = path.parent()?;
    let relative = Path::new("node_modules/@tencent-ai/codebuddy-code/bin/codebuddy");
    if let Some(entry) = [
        directory.join(relative),
        directory.join("..").join(relative),
    ]
    .into_iter()
    .find(|entry| entry.is_file())
    {
        return Some(entry);
    }
    static REFERENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)([^"\s]*codebuddy-code[\\/]bin[\\/]codebuddy)"#).unwrap()
    });
    static PREFIX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)^%~dp0[\\/]?").unwrap());
    let contents = String::from_utf8(read_bounded(path)?).ok()?;
    REFERENCE
        .captures_iter(&contents)
        .map(|reference| directory.join(PREFIX.replace(&reference[1], "").as_ref()))
        .find(|entry| entry.is_file())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::time::Duration;

    use super::*;
    use crate::ai_cli_discovery::{Request, request_with_catalog};

    #[tokio::test]
    async fn queries_codebuddy_raw_simple_and_legacy_catalogs() {
        let directory = tempfile::tempdir().unwrap();
        let cli = directory.path().join("CodeBuddy 验收.js");
        let cache = directory.path().join("sdk-model-catalog.json");
        fs::write(
            &cli,
            r#"
const assert = require('node:assert/strict');
const args = process.argv.slice(2);
assert(args.includes('--strict-mcp-config'));
assert(args.includes('--no-session-persistence'));
assert.equal(args[args.indexOf('--tools') + 1], '');
assert.equal(args[args.indexOf('--setting-sources') + 1], 'none');
assert.equal(process.env.CODEBUDDY_CODE_ENTRYPOINT, 'sdk-ts');
assert.equal(process.env.CODEBUDDY_CODE_PATH, undefined);
assert.equal(process.env.NODE_OPTIONS, undefined);
const profile = process.env.CODEBUDDY_API_KEY;
const v2 = args.includes('--session-id');
let requests = 0;
const lines = require('node:readline').createInterface({ input: process.stdin });
lines.on('line', line => {
  const packet = JSON.parse(line);
  const { request, request_id } = packet;
  assert.equal(packet.type, 'control_request');
  const respond = (id, response, subtype = 'success') => console.log(JSON.stringify({
    type: 'control_response', response: { request_id: id, subtype, response }
  }));
  if (requests++ === 0) {
    assert.deepEqual(request, v2 ? {subtype:'initialize',hasPrompt:true} : {subtype:'initialize'});
    if (profile === 'account' || profile === 'empty-account' || profile === 'account-error') {
      assert(!v2);
      const account = { email: 'fixture@example.test', organization: '验收', apiKeySource: 'CODEBUDDY_API_KEY', uid: 123,
        token: 'fixture-credential', nested: { token: 'another-fixture-credential' } };
      respond(request_id, profile === 'account' ? { account } : {}, profile === 'account-error' ? 'error' : 'success');
      return;
    }
    assert(['raw', 'simple', 'legacy'].includes(profile));
    assert(v2 || profile === 'legacy');
    respond('unrelated', { models: [{ value:'wrong' }] });
    respond(request_id, v2 ? {} : {models:[{ value:'legacy',displayName:'Legacy' }]});
    return;
  }
  assert(v2);
  assert.deepEqual(request, {subtype:'get_available_models'});
  if (profile === 'legacy') respond(request_id, {}, 'error');
  if (profile === 'raw') {
    assert.equal(requests, 2);
    respond(request_id, {rawModels:[{id:'raw',modelId:'wrong',name:'Raw',description:'Details',
      reasoning:{supportedEfforts:['max','unknown','low','low'],defaultEffort:'max'}}, {}, null]});
  }
  if (profile === 'simple') {
    assert(requests <= 3);
    respond(request_id, requests === 2 ? {rawModels:[]} : {availableModels:[{modelId:'simple'}]});
  }
});
"#,
        )
        .unwrap();
        let load = |profile: &str, cache_only| {
            request_with_catalog(
                Request::SdkModels {
                    sdk_backend: "codebuddy".into(),
                    agent_command: Some("codebuddy".into()),
                    agent_env: Some(HashMap::from([
                        ("CODEBUDDY_CODE_PATH".into(), cli.to_str().unwrap().into()),
                        ("CODEBUDDY_API_KEY".into(), profile.into()),
                        ("NODE_OPTIONS".into(), "--invalid-flag".into()),
                    ])),
                    force: None,
                    cache_only: Some(cache_only),
                },
                env!("CARGO_PKG_VERSION"),
                Some(&cache),
                None,
            )
        };
        let raw = load("raw", false).await.unwrap();
        assert_eq!(raw["source"], "live");
        assert_eq!(raw["currentModelId"], Value::Null);
        assert_eq!(
            raw["models"],
            json!([{"id":"raw","name":"Raw","description":"Details",
            "thinkingLevels":["low","max"],"defaultThinkingLevel":"max","encodeDefaultThinking":false}])
        );
        assert_eq!(load("simple", true).await.unwrap()["models"], json!([]));
        let simple = load("simple", false).await.unwrap();
        assert_eq!(
            simple["models"],
            json!([{"id":"simple","name":"simple",
            "thinkingLevels":["minimal","low","medium","high","xhigh","max"],
            "defaultThinkingLevel":"medium","encodeDefaultThinking":false}])
        );
        let legacy = load("legacy", false).await.unwrap();
        assert_eq!(legacy["models"][0]["id"], "legacy");
        assert_eq!(legacy["models"][0]["name"], "Legacy");
        for (profile, account) in [
            (
                "account",
                json!({"email":"fixture@example.test","organization":"验收","apiKeySource":"CODEBUDDY_API_KEY","uid":123}),
            ),
            ("empty-account", json!({})),
            ("account-error", Value::Null),
        ] {
            let result = request_with_catalog(
                Request::CodebuddyAccountInfo {
                    agent_command: Some(cli.to_str().unwrap().into()),
                    agent_env: Some(HashMap::from([(
                        "CODEBUDDY_API_KEY".into(),
                        profile.into(),
                    )])),
                },
                env!("CARGO_PKG_VERSION"),
                None,
                None,
            )
            .await
            .unwrap();
            assert_eq!(result, json!({"ok":true,"account":account}));
        }
        assert!(cache.is_file());
        fs::remove_file(&cli).unwrap();
        assert_eq!(load("raw", true).await.unwrap()["models"], raw["models"]);
        assert_eq!(
            load("simple", true).await.unwrap()["models"],
            simple["models"]
        );
    }

    #[test]
    fn finds_codebuddy_npm_entries_from_windows_shims() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory
            .path()
            .join("node_modules/@tencent-ai/codebuddy-code/bin/codebuddy");
        let shim = directory.path().join("codebuddy.ps1");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        fs::write(&shim, "npm shim").unwrap();
        assert_eq!(shim_entry(&shim).unwrap(), script);

        let script = directory
            .path()
            .join("vendor/@tencent-ai/codebuddy-code/bin/codebuddy");
        let shim = directory.path().join("codebuddy.cmd");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "#!/usr/bin/env node\n").unwrap();
        fs::write(
            &shim,
            "\"%~dp0vendor\\@tencent-ai\\codebuddy-code\\bin\\codebuddy\"",
        )
        .unwrap();
        fs::remove_file(
            directory
                .path()
                .join("node_modules/@tencent-ai/codebuddy-code/bin/codebuddy"),
        )
        .unwrap();
        assert_eq!(shim_entry(&shim).unwrap(), script);
    }

    #[tokio::test]
    #[ignore = "requires NETCATTY_TEST_CODEBUDDY_BINARY and an isolated profile"]
    async fn reads_the_real_codebuddy_model_catalog() {
        let path = std::env::var("NETCATTY_TEST_CODEBUDDY_BINARY").unwrap();
        let env = Environment::read();
        let (binary, script) = launch(&env, Some(&path)).unwrap();
        let models = tokio::time::timeout(
            Duration::from_secs(28),
            list(&env, &binary, script.as_deref()),
        )
        .await
        .unwrap()
        .unwrap();
        let models = models["models"].as_array().unwrap();
        assert!(!models.is_empty());
        assert!(models.iter().all(|model| model["id"].as_str().is_some()));
        println!("Read {} models from CodeBuddy", models.len());
    }
}
