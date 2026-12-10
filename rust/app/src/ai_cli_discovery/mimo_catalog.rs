mod models;

use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngExt;
use serde_json::Value;
use tokio::{io::AsyncReadExt, process::Command, sync::mpsc, time::timeout};

use super::{Environment, environment::explicit_path, resolve_selected};

const USER: &str = "netcatty";
const BANNER: &str = "server listening on ";
const BANNER_LIMIT: usize = 8192;
const CATALOG_LIMIT: usize = 4 * 1024 * 1024;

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
    timeout(Duration::from_secs(30), query(env, binary))
        .await
        .map_err(|_| "MiMo Code model catalog timed out".to_owned())?
}

async fn query(env: &Environment, binary: &Path) -> Result<Value, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "MiMo Code model catalog could not reserve a loopback port")?;
    let port = listener
        .local_addr()
        .map_err(|_| "MiMo Code model catalog could not read its loopback address")?
        .port();
    let password = URL_SAFE_NO_PAD.encode(rand::rng().random::<[u8; 32]>());
    let mut command = Command::new(binary);
    command
        .args(["serve", "--hostname=127.0.0.1", &format!("--port={port}")])
        .env_clear()
        .envs(env.values())
        .env("MIMOCODE_CONFIG_CONTENT", r#"{"autoupdate":false}"#)
        .env("MIMOCODE_SERVER_USERNAME", USER)
        .env("MIMOCODE_SERVER_PASSWORD", &password)
        .env_remove("MIMOCODE_PERMISSION")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000);
    drop(listener);
    let mut process = command
        .spawn()
        .map_err(|_| "MiMo Code model catalog could not launch")?;
    let handle = process
        .raw_handle()
        .ok_or("MiMo Code closed during launch")?;
    let _job = netcatty_windows_webview::processes::ProcessJob::attach(handle as isize)
        .map_err(|_| "MiMo Code model catalog could not manage the server process")?;
    let stdout = process
        .stdout
        .take()
        .ok_or("MiMo Code model catalog cannot read server output")?;
    let stderr = process
        .stderr
        .take()
        .ok_or("MiMo Code model catalog cannot read server output")?;
    let (ready, mut notification) = mpsc::channel(1);
    let logs = async {
        tokio::join!(
            monitor_banner(stdout, port, ready.clone()),
            monitor_banner(stderr, port, ready)
        )
    };
    let catalog = async {
        timeout(Duration::from_secs(10), notification.recv())
            .await
            .map_err(|_| "MiMo Code model catalog server did not become ready")?
            .ok_or("MiMo Code stopped before the model catalog became available")?;
        providers(port, &password).await
    };
    tokio::select! {
        result = catalog => result,
        _ = logs => Err("MiMo Code stopped while loading its model catalog".into()),
    }
}

async fn monitor_banner(
    mut stream: impl tokio::io::AsyncRead + Unpin,
    port: u16,
    ready: mpsc::Sender<()>,
) {
    let mut buffer = [0; 4096];
    let mut line = Vec::new();
    while let Ok(size) = stream.read(&mut buffer).await {
        if size == 0 {
            return;
        }
        for byte in &buffer[..size] {
            if *byte == b'\n' {
                if valid_banner(&String::from_utf8_lossy(&line), port) {
                    let _ = ready.try_send(());
                    let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
                    return;
                }
                line.clear();
            } else if line.len() < BANNER_LIMIT {
                line.push(*byte);
            }
        }
    }
}

fn valid_banner(line: &str, port: u16) -> bool {
    let address = line.split_once(BANNER).map(|(_, value)| value.trim());
    address
        .and_then(|address| url::Url::parse(address).ok())
        .is_some_and(|url| {
            url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port() == Some(port)
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

async fn providers(port: u16, password: &str) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "MiMo Code could not initialize its model catalog client")?;
    let mut response = client
        .get(format!("http://127.0.0.1:{port}/config/providers"))
        .basic_auth(USER, Some(password))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| "MiMo Code providers unavailable")?;
    let mut contents = Vec::new();
    while let Some(data) = response
        .chunk()
        .await
        .map_err(|_| "MiMo Code could not read the model catalog")?
    {
        if contents.len().saturating_add(data.len()) > CATALOG_LIMIT {
            return Err("MiMo Code model catalog is too large".into());
        }
        contents.extend_from_slice(&data);
    }
    let data: Value = serde_json::from_slice(&contents)
        .map_err(|_| "MiMo Code returned an invalid model catalog")?;
    if data.get("error").is_some_and(|value| !value.is_null()) {
        return Err("MiMo Code providers unavailable".into());
    }
    let mut catalog = models::normalize(data.get("data").unwrap_or(&data));
    catalog["ok"] = Value::Bool(true);
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_cli_discovery::{Request, request};
    use std::{collections::HashMap, fs};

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
