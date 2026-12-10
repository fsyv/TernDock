use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::time::timeout;

use super::{
    Environment, environment::explicit_path, provider_models, provider_server, resolve_selected,
};

pub(super) fn binary(env: &Environment, command: Option<&str>) -> Option<PathBuf> {
    [
        command,
        env.get("MIMOCODE_BIN"),
        env.get("MIMOCODE_BIN_PATH"),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|path| !path.is_empty())
    .find_map(explicit_path)
    .or_else(|| resolve_selected(env, "mimo", None))
}

pub(super) async fn list(env: &Environment, binary: &Path) -> Result<Value, String> {
    let options = provider_server::Options {
        prefix: "MIMOCODE",
        user: "netcatty",
        config: r#"{"autoupdate":false}"#,
        startup: Duration::from_secs(10),
        reports_password: false,
        conversation: false,
    };
    let query = provider_server::with_server(env, binary, options, |server| async move {
        let response = server
            .get("/config/providers", "application/json")
            .await
            .map_err(|_| "MiMo Code providers unavailable")?;
        let data = provider_server::read_json(response).await?;
        if data.get("error").is_some_and(|value| !value.is_null()) {
            return Err("MiMo Code providers unavailable".into());
        }
        let mut catalog = provider_models::mimo(data.get("data").unwrap_or(&data));
        catalog["ok"] = Value::Bool(true);
        Ok(catalog)
    });
    timeout(Duration::from_secs(30), query)
        .await
        .map_err(|_| "MiMo Code model catalog timed out".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_cli_discovery::{Request, request};
    use std::{collections::HashMap, fs, net::Ipv4Addr};

    #[tokio::test]
    async fn reads_mimo_catalog_through_its_authenticated_loopback_endpoint() {
        let workspace = tempfile::tempdir().unwrap();
        let cli = workspace.path().join("mimo.cmd");
        fs::write(&cli, "@echo off\r\nnode.exe \"%~dp0fixture.cjs\" %*\r\n").unwrap();
        fs::write(workspace.path().join("fixture.cjs"), r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const profile = process.env.HOME;
assert.equal(process.argv[2], 'serve');
assert.equal(process.argv[3], '--hostname=127.0.0.1');
const port = Number(process.argv[4].replace('--port=', ''));
assert.deepEqual(JSON.parse(process.env.MIMOCODE_CONFIG_CONTENT), { autoupdate: false });
assert.equal(process.env.MIMOCODE_PERMISSION, undefined);
assert.equal(process.env.MIMOCODE_SERVER_USERNAME, 'netcatty');
assert(process.env.MIMOCODE_SERVER_PASSWORD.length > 32);
const required = 'Basic ' + Buffer.from(`netcatty:${process.env.MIMOCODE_SERVER_PASSWORD}`).toString('base64');
const server = http.createServer((req, res) => {
  assert.equal(req.method, 'GET');
  assert.equal(req.url, '/config/providers');
  assert.equal(req.headers.authorization, required);
  fs.writeFileSync(path.join(profile, 'served-port'), String(port));
  res.end(JSON.stringify({
    providers: [{ id: 'mimo', models: { auto: { name: 'Automatic' } } },
      { id: 'xiaomi', name: '小米', models: { pro: { name: path.basename(profile) } } }],
    default: { mimo: 'auto', xiaomi: 'pro' },
  }));
});
server.listen(port, '127.0.0.1', () => process.stderr.write(`mimo server listening on http://127.0.0.1:${port}\n`));
"#).unwrap();
        let alpha = workspace.path().join("目录 Alpha");
        let beta = workspace.path().join("目录 Beta");
        fs::create_dir(&alpha).unwrap();
        fs::create_dir(&beta).unwrap();
        let models = |profile: &Path, cache_only| Request::SdkModels {
            sdk_backend: "mimo".into(),
            agent_command: None,
            agent_env: Some(HashMap::from([
                ("MIMOCODE_BIN_PATH".into(), cli.to_str().unwrap().into()),
                ("HOME".into(), profile.to_str().unwrap().into()),
                ("MIMOCODE_PERMISSION".into(), "{}".into()),
            ])),
            force: None,
            cache_only: Some(cache_only),
        };
        let open = |request_type| request(request_type, "0.0.0");
        let first = open(models(&alpha, false)).await.unwrap();
        assert_eq!(
            first,
            serde_json::json!({ "ok": true, "currentModelId": "xiaomi/pro",
            "models": [{ "id": "xiaomi/pro", "name": "小米 目录 Alpha" }] })
        );
        assert_eq!(open(models(&alpha, true)).await.unwrap(), first);
        assert_eq!(
            open(models(&beta, true)).await.unwrap()["models"],
            serde_json::json!([])
        );
        assert_eq!(
            open(models(&beta, false)).await.unwrap()["models"][0]["name"],
            "小米 目录 Beta"
        );
        for directory in [alpha, beta] {
            let port: u16 = fs::read_to_string(directory.join("served-port"))
                .unwrap()
                .parse()
                .unwrap();
            timeout(Duration::from_secs(3), async {
                while tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                    .await
                    .is_ok()
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
        }
    }
}
