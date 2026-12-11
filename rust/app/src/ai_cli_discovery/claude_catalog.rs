use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::{Value, json};

use super::{
    codex_app_server::Connection,
    environment::{Environment, read_bounded},
    resolve_selected,
};

pub(super) const NO_TOOLS_SETTINGS: &str = r#"{"disableAllHooks":true,"permissions":{"deny":["*"]}}"#;
pub(super) const RESTRICTED_ARGS: &[&str] = &[
    "--print",
    "--verbose",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--setting-sources",
    "",
    "--strict-mcp-config",
    "--tools",
    "",
    "--permission-mode",
    "dontAsk",
    "--disable-slash-commands",
    "--settings",
    NO_TOOLS_SETTINGS,
];

pub(super) async fn list(
    env: &Environment,
    binary: &Path,
    script: Option<&Path>,
) -> Result<Value, String> {
    let workspace = tempfile::Builder::new()
        .prefix("netcatty-claude-models-")
        .tempdir()
        .map_err(|_| "Claude Code model catalog could not prepare a working directory")?;
    let child_env = env.claude_catalog_child();
    let mut args = RESTRICTED_ARGS.to_vec();
    args.push("--no-session-persistence");
    let mut child = Connection::spawn_in(
        binary,
        script,
        &args,
        &child_env,
        false,
        Some(workspace.path()),
    )
    .map_err(|_| "Claude Code model catalog could not launch")?;
    // Initialization returns supportedModels() without sending an SDK user message.
    let response = initialize(&mut child).await?;
    let models = response["models"]
        .as_array()
        .filter(|models| models.len() <= 2048)
        .ok_or("Claude Code model catalog response is invalid")?;
    Ok(json!({"ok":true, "currentModelId":null, "models":map_models(models)}))
}

pub(super) async fn initialize(child: &mut Connection) -> Result<Value, String> {
    let id = uuid::Uuid::new_v4().to_string();
    child
        .write(json!({
            "type":"control_request", "request_id":id, "request":{"subtype":"initialize"}
        }))
        .await
        .map_err(|_| "Claude Code could not initialize")?;

    loop {
        let frame = child
            .next_message()
            .await
            .map_err(|_| "Claude Code closed during initialization")?;
        if frame["type"] == "control_request" {
            return Err("Claude Code requested an interaction during initialization".into());
        }
        if frame["type"] != "control_response" || frame["response"]["request_id"] != id {
            continue;
        }
        let response = &frame["response"];
        if response["subtype"] != "success" {
            return Err("Claude Code could not initialize its session".into());
        }
        return Ok(response["response"].clone());
    }
}

pub(super) fn launch(
    env: &Environment,
    configured: Option<&str>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let configured = configured
        .map(str::trim)
        .filter(|command| command.contains(['/', '\\', ':']))
        .or_else(|| {
            env.get("CLAUDE_CODE_EXECUTABLE")
                .map(str::trim)
                .filter(|command| !command.is_empty())
        });
    let script = configured
        .map(Path::new)
        .filter(|path| matches!(extension(path).as_str(), "js" | "mjs" | "cjs") && path.is_file())
        .and_then(|path| std::path::absolute(path).ok());
    let path = script
        .or_else(|| resolve_selected(env, "claude", configured))
        .ok_or("Claude Code CLI not found")?;
    let path = if matches!(extension(&path).as_str(), "cmd" | "bat") {
        native_shim(&path)
            .ok_or("Claude Code requires a native executable or JavaScript entry point")?
    } else {
        path
    };
    match extension(&path).as_str() {
        "js" | "mjs" | "cjs" => env
            .resolve("node")
            .map(|node| (node, Some(path)))
            .ok_or("Node.js was not found for the configured Claude Code entry point".into()),
        "ps1" => Err("Claude Code requires a native executable or JavaScript entry point".into()),
        _ => Ok((path, None)),
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|suffix| suffix.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn native_shim(path: &Path) -> Option<PathBuf> {
    let base = path.parent()?;
    let package = Path::new("node_modules")
        .join("@anthropic-ai")
        .join("claude-code");
    let direct = [
        base.join(&package).join("cli.js"),
        base.join(&package).join("bin").join("claude.exe"),
        base.join("..")
            .join(&package)
            .join("bin")
            .join("claude.exe"),
    ];
    if let Some(binary) = direct.into_iter().find(|candidate| candidate.is_file()) {
        return Some(binary);
    }
    static SHIM: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"(?i)"%~dp0[\\/]([^"\r\n]+\.exe)""#).unwrap());
    let contents = String::from_utf8(read_bounded(path)?).ok()?;
    SHIM.captures_iter(&contents)
        .map(|reference| base.join(&reference[1]))
        .find(|binary| binary.is_file())
}

fn map_models(models: &[Value]) -> Vec<Value> {
    let mut names = HashMap::new();
    let rows: Vec<_> = models
        .iter()
        .filter_map(|model| {
            let id = first_text(model, &["value", "id", "modelId"])?;
            let name = first_text(model, &["displayName", "name"]).unwrap_or(id);
            *names.entry(name).or_insert(0) += 1;
            Some((id, name, model))
        })
        .collect();
    let mut used_names: HashSet<String> = names.keys().map(|name| (*name).to_owned()).collect();
    rows.into_iter()
        .map(|(id, name, model)| {
            let display = if names[name] > 1 {
                let mut alias = format!("[{id}] {name}");
                let mut suffix = 1;
                while !used_names.insert(alias.clone()) {
                    suffix += 1;
                    alias = format!("[{id} #{suffix}] {name}");
                }
                alias
            } else {
                name.to_owned()
            };
            let advertised = model
                .get("supportedEffortLevels")
                .filter(|levels| !levels.is_null())
                .or_else(|| model.pointer("/thinking/effort_options"));
            let levels: Vec<_> = if model["supportsEffort"] == false {
                Vec::new()
            } else if let Some(levels) = advertised.and_then(Value::as_array) {
                levels
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|level| matches!(*level, "low" | "medium" | "high" | "xhigh" | "max"))
                    .collect()
            } else {
                vec!["low", "medium", "high", "max"]
            };
            let mut row = json!({"id":id, "name":display, "thinkingLevels":levels});
            if let Some(description) = model.get("description") {
                row["description"] = description.clone();
            }
            if let Some(&first) = levels.first() {
                row["defaultThinkingLevel"] = json!(if levels.contains(&"medium") {
                    "medium"
                } else {
                    first
                });
            }
            row
        })
        .collect()
}

fn first_text<'a>(value: &'a Value, fields: &[&str]) -> Option<&'a str> {
    fields
        .iter()
        .find_map(|&key| value[key].as_str().filter(|text| !text.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_cli_discovery::{Request, request};

    #[tokio::test]
    async fn reads_an_idle_claude_catalog_and_keeps_provider_profiles_separate() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("验收 Claude CLI.js");
        std::fs::write(
            &path,
            r#"
const assert = require("node:assert/strict");
const args = process.argv.slice(2);
assert(args.includes("--no-session-persistence"));
assert(args.includes("--strict-mcp-config"));
assert.equal(args[args.indexOf("--tools") + 1], "");
assert.equal(args[args.indexOf("--permission-mode") + 1], "dontAsk");
assert.equal(process.env.NODE_OPTIONS, undefined);
const apiKey = process.env.ANTHROPIC_API_KEY;
assert(["fixture-profile-1", "fixture-profile-2"].includes(apiKey));
const profile = apiKey.endsWith("-1") ? "one" : "two";
const lines = require("node:readline").createInterface({ input: process.stdin });
lines.on("line", line => {
  const message = JSON.parse(line);
  assert.equal(message.type, "control_request");
  assert.deepEqual(message.request, { subtype: "initialize" });
  const reply = (id, models) => console.log(JSON.stringify({
    type: "control_response", response: { request_id: id, subtype: "success", response: { models } }
  }));
  console.log("CLI startup notice");
  reply("unrelated", [{value:"wrong"}]);
  reply(message.request_id, [
    { value: profile, displayName: "Sonnet", supportedEffortLevels: ["medium", "xhigh", "unknown"] },
    { id: "second", name: "Sonnet", thinking: { effort_options: ["low", "high"] } },
    { modelId: "legacy", displayName: "[" + profile + "] Sonnet", supportsEffort: false },
    { name:"missing-id" }
  ]);
});
"#,
        ).unwrap();
        let read = |profile: &str, cache_only| Request::SdkModels {
            sdk_backend: "claude".into(),
            agent_command: Some(path.to_str().unwrap().into()),
            agent_env: Some(HashMap::from([
                ("ANTHROPIC_API_KEY".into(), profile.into()),
                ("NODE_OPTIONS".into(), "--invalid-flag".into()),
            ])),
            force: None,
            cache_only: Some(cache_only),
        };
        let version = env!("CARGO_PKG_VERSION");
        let miss = request(read("fixture-profile-1", true), version)
            .await
            .unwrap();
        assert_eq!(miss["models"], json!([]));
        let first = request(read("fixture-profile-1", false), version)
            .await
            .unwrap();
        assert_eq!(
            first,
            json!({
                "ok":true,"currentModelId":null,"models":[
                    {"id":"one","name":"[one #2] Sonnet","thinkingLevels":["medium","xhigh"],"defaultThinkingLevel":"medium"},
                    {"id":"second","name":"[second] Sonnet","thinkingLevels":["low","high"],"defaultThinkingLevel":"low"},
                    {"id":"legacy","name":"[one] Sonnet","thinkingLevels":[]}
                ]
            })
        );
        let second = request(read("fixture-profile-2", false), version)
            .await
            .unwrap();
        assert_eq!(second["models"][0]["id"], "two");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            request(read("fixture-profile-1", true), version)
                .await
                .unwrap(),
            first
        );
        assert_eq!(
            request(read("fixture-profile-2", true), version)
                .await
                .unwrap(),
            second
        );
    }

    #[test]
    fn unwraps_the_windows_claude_npm_shim() {
        let directory = tempfile::tempdir().unwrap();
        let shim = directory.path().join("claude.cmd");
        let native = directory.path().join("native Claude").join("claude.exe");
        std::fs::create_dir(native.parent().unwrap()).unwrap();
        std::fs::write(&native, "").unwrap();
        std::fs::write(
            &shim,
            "@echo off\r\n\"%~dp0\\native Claude\\claude.exe\" %*\r\n",
        )
        .unwrap();
        assert_eq!(native_shim(&shim).unwrap(), native);

        let cli = directory
            .path()
            .join("node_modules/@anthropic-ai/claude-code/cli.js");
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        std::fs::write(&cli, "").unwrap();
        assert_eq!(native_shim(&shim).unwrap(), cli);
    }

    #[tokio::test]
    #[ignore = "requires NETCATTY_TEST_CLAUDE_BINARY and an isolated profile"]
    async fn initializes_the_real_claude_model_catalog() {
        let path = std::env::var("NETCATTY_TEST_CLAUDE_BINARY").unwrap();
        let env = Environment::read();
        let (binary, script) = launch(&env, Some(&path)).unwrap();
        let value = list(&env, &binary, script.as_deref()).await.unwrap();
        let models = value["models"].as_array().unwrap();
        assert!(!models.is_empty());
        assert!(
            models
                .iter()
                .all(|model| model["id"].is_string() && model["name"].is_string())
        );
        println!(
            "Claude Code returned {} models without starting a turn.",
            models.len()
        );
    }
}
