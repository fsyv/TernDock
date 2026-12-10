use std::path::{Path, PathBuf};
use std::sync::{
    LazyLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use super::{
    Environment,
    environment::explicit_path,
    provider_models,
    provider_server::{self, Server},
    run,
};

pub(super) fn binary(env: &Environment, command: Option<&str>) -> Option<PathBuf> {
    [command, env.get("OPENCODE_BIN")]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .find_map(explicit_path)
        .or_else(|| env.resolve("opencode"))
}

pub(super) async fn list(env: &Environment, binary: &Path) -> Result<Value, String> {
    let v2 = is_v2(env, binary).await;
    let config = if v2 {
        let caller = env
            .get("OPENCODE_CONFIG_CONTENT")
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let mut config = caller
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        config.remove("permission");
        config.remove("autoupdate");
        config.remove("username");
        config.insert("share".to_owned(), json!("disabled"));
        config.insert("update".to_owned(), json!("disable"));
        Value::Object(config).to_string()
    } else {
        r#"{"autoupdate":false}"#.to_owned()
    };
    let options = provider_server::Options {
        prefix: "OPENCODE",
        user: "opencode",
        config: &config,
        startup: Duration::from_secs(60),
        reports_password: v2,
        conversation: false,
    };
    let query = provider_server::with_server(env, binary, options, |server| async move {
        let mut catalog = if v2 {
            settled_catalog(&server).await?
        } else {
            let payload = catalog_get(&server, "/config/providers", false).await?;
            provider_models::opencode_v1(payload.get("data").unwrap_or(&payload))
        };
        catalog["ok"] = Value::Bool(true);
        Ok(catalog)
    });
    timeout(Duration::from_secs(70), query)
        .await
        .map_err(|_| "OpenCode model catalog timed out".to_owned())?
}

pub(super) async fn is_v2(env: &Environment, binary: &Path) -> bool {
    run(binary, &["--version"], env, Duration::from_secs(8))
        .await
        .ok()
        .and_then(|output| major_version(&output.merged()))
        .is_some_and(|major| major >= 2)
}

fn major_version(output: &str) -> Option<u32> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^0-9.])v?(\d+)\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.-]+)?(?:$|[^0-9.])")
            .expect("OpenCode version")
    });
    static NOISE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u:\b)(?:Error|TypeError|ReferenceError|SyntaxError|ERR_[A-Z_]+|\d{1,3}(?:\.\d{1,3}){3})(?-u:\b)").expect("OpenCode probe diagnostics")
    });
    let output = provider_server::without_color(output);
    output.lines().map(str::trim).find_map(|line| {
        let lower = line.to_ascii_lowercase();
        if line.is_empty()
            || ["file://", "node://", "at "]
                .iter()
                .any(|prefix| lower.starts_with(prefix))
            || lower.contains("http://")
            || lower.contains("https://")
            || NOISE.is_match(line)
        {
            return None;
        }
        let captures = VERSION.captures(line)?;
        let prefix = lower[..captures.get(0)?.start()].trim_end();
        if prefix.ends_with("node.js") || prefix.ends_with("bun") {
            return None;
        }
        captures[1].parse().ok().filter(|major| *major <= 100)
    })
}

async fn catalog_get(server: &Server, path: &str, optional: bool) -> Result<Value, String> {
    match server.get(path, "application/json").await {
        Ok(response) => provider_server::read_json(response).await.or_else(|error| {
            if optional {
                Ok(Value::Null)
            } else {
                Err(error)
            }
        }),
        Err(error)
            if error.status() == Some(reqwest::StatusCode::UNAUTHORIZED)
                && path.starts_with("/api/") =>
        {
            Err("ai.opencode.v2.unauthorized".into())
        }
        Err(_) if optional => Ok(Value::Null),
        Err(_) => Err("OpenCode model catalog unavailable".into()),
    }
}

async fn snapshot(server: &Server) -> Result<Value, String> {
    let models = catalog_get(server, "/api/model", false).await?;
    let providers = catalog_get(server, "/api/provider", true).await?;
    let default = catalog_get(server, "/api/model/default", true).await?;
    Ok(provider_models::opencode_v2(&models, &providers, &default))
}

async fn settled_catalog(server: &Server) -> Result<Value, String> {
    let Ok(stream) = server.get("/api/event", "text/event-stream").await else {
        return snapshot(server).await;
    };
    let content_type = stream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .unwrap_or_default();
    if !content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
    {
        return snapshot(server).await;
    }
    let updates = AtomicU64::new(0);
    let watcher = async {
        observe_updates(stream, &updates).await;
        std::future::pending::<Result<Value, String>>().await
    };
    let settled = async {
        let started = Instant::now();
        let mut seen = updates.load(Ordering::Relaxed);
        let mut current = snapshot(server).await?;
        let mut quiet_at = (seen == updates.load(Ordering::Relaxed)).then(Instant::now);
        let mut refetched_after_deadline = false;
        loop {
            let update = updates.load(Ordering::Relaxed);
            let past_deadline = started.elapsed() >= Duration::from_secs(8);
            if seen != update {
                if past_deadline && refetched_after_deadline {
                    return Ok(current);
                }
                refetched_after_deadline |= past_deadline;
                seen = update;
                current = snapshot(server).await?;
                quiet_at = (seen == updates.load(Ordering::Relaxed)).then(Instant::now);
                continue;
            }
            if past_deadline
                || quiet_at.is_some_and(|since| since.elapsed() >= Duration::from_millis(400))
            {
                return Ok(current);
            }
            sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::select! { result = settled => result, result = watcher => result }
}

async fn observe_updates(mut response: reqwest::Response, updates: &AtomicU64) {
    const LIMIT: usize = 1024 * 1024;
    let mut line = Vec::new();
    let mut event = Vec::new();
    let mut previous_cr = false;
    while let Ok(Some(chunk)) = response.chunk().await {
        for byte in chunk {
            let skip = byte == b'\n' && previous_cr;
            previous_cr = byte == b'\r';
            if skip {
                continue;
            }
            if byte != b'\n' && byte != b'\r' {
                if line.len() == LIMIT {
                    return;
                }
                line.push(byte);
                continue;
            }
            if line.is_empty() {
                if let Ok(value) = serde_json::from_slice::<Value>(&event)
                    && matches!(
                        value["type"].as_str(),
                        Some("model.updated" | "provider.updated")
                    )
                {
                    updates.fetch_add(1, Ordering::Relaxed);
                }
                event.clear();
            } else if let Some(data) = line.strip_prefix(b"data:") {
                if event.len().saturating_add(data.len()) >= LIMIT {
                    return;
                }
                if !event.is_empty() {
                    event.push(b'\n')
                }
                event.extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
            }
            line.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, fs};

    use serde_json::json;

    use crate::ai_cli_discovery::{Request, request};

    #[tokio::test]
    async fn reads_v1_catalog_and_refetches_v2_after_a_provider_update() {
        let fixture = tempfile::tempdir().unwrap();
        let cli = fixture.path().join("opencode.cmd");
        fs::write(&cli, "@echo off\r\nnode.exe \"%~dp0fixture.cjs\" %*\r\n").unwrap();
        fs::write(fixture.path().join("fixture.cjs"), r#"
const assert = require('node:assert/strict');
const http = require('node:http');
const v2 = process.env.OPENCODE_CONFIG_DIR === 'fixture-v2';
if (process.argv[2] === '--version') {
  console.error('Node.js v22.23.2');
  console.error(v2 ? '\x1b[32m2.2.0\x1b[0m' : '1.17.9');
  process.exit(0);
}
assert.equal(process.argv[2], 'serve');
assert.equal(process.argv[3], '--hostname=127.0.0.1');
const port = Number(process.argv[4].replace('--port=', ''));
const configuredPassword = process.env.OPENCODE_SERVER_PASSWORD;
assert(configuredPassword.length > 32);
const password = v2 ? 'password-reported-by-the-fixture-cli' : configuredPassword;
const expected = 'Basic ' + Buffer.from(`opencode:${password}`).toString('base64');
const config = JSON.parse(process.env.OPENCODE_CONFIG_CONTENT);
assert.deepEqual(config, v2 ? {share:'disabled', update:'disable', model:'adapter/alias'} : {autoupdate:false});
let stream;
let reads = 0;
const server = http.createServer((req, res) => {
  assert.equal(req.method, 'GET');
  assert.equal(req.headers.authorization, expected);
  const send = value => res.end(JSON.stringify(value));
  if (!v2) {
    assert.equal(req.url, '/config/providers');
    send({default:{fixture:'old'},providers:[{id:'fixture',name:'测试',models:{old:{name:'V1'}}}]});
    return;
  }
  if (req.url === '/api/event') {
    assert.equal(req.headers.accept, 'text/event-stream');
    res.writeHead(200, {'content-type':'text/event-stream'});
    res.flushHeaders();
    stream = res;
  } else if (req.url === '/api/model') {
    if (reads++ === 0) {
      assert(stream);
      stream.write('data: {"type":"provider.updated"}\r');
      setTimeout(() => {
        stream.write('\n\r\n');
        setTimeout(() => send([{providerID:'adapter',id:'stale',name:'stale'}]), 35);
      }, 20);
    } else {
      send({data:[{providerID:'adapter',id:'alias',modelID:'upstream',name:'V2'},
        {providerID:'adapter',id:'disabled',enabled:false}]});
    }
  } else if (req.url === '/api/provider') {
    send([{id:'adapter', name:'测试'}]);
  } else if (req.url === '/api/model/default') {
    send({data:{providerID:'adapter',id:'alias',modelID:'upstream'}});
  } else {
    res.writeHead(404).end();
  }
});
server.listen(port, '127.0.0.1', () => {
  console.log(`opencode server listening on http://127.0.0.1:${port}`);
  if (v2) setTimeout(() => console.error(`server password: ${password}`), 20);
});
"#).unwrap();
        for (version, id, name) in [
            ("v1", "fixture/old", "测试 V1"),
            ("v2", "adapter/alias", "测试 V2"),
        ] {
            let result = request(
                Request::SdkModels {
                    sdk_backend: "opencode".into(),
                    agent_command: Some(cli.to_str().unwrap().into()),
                    agent_env: Some(HashMap::from([
                        ("OPENCODE_CONFIG_DIR".into(), format!("fixture-{version}")),
                        (
                            "OPENCODE_CONFIG_CONTENT".into(),
                            r#"{"model":"adapter/alias","permission":"ask","username":"old"}"#
                                .into(),
                        ),
                    ])),
                    force: Some(true),
                    cache_only: None,
                },
                "0.0.0",
            )
            .await
            .unwrap();
            assert_eq!(
                result,
                json!({"ok":true,"currentModelId":id,"models":[{"id":id,"name":name}]})
            );
        }
    }
}
