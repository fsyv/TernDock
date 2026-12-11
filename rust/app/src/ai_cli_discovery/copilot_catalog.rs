use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

use super::{
    Environment,
    environment::{explicit_path, read_bounded},
    provider_models,
};

const PROTOCOL: u64 = 3;
const HEADER_LIMIT: usize = 8192;
const FRAME_LIMIT: usize = 4 * 1024 * 1024;

pub(super) fn launch(
    env: &Environment,
    command: Option<&str>,
    bundled: Option<&Path>,
) -> Option<(PathBuf, Option<PathBuf>)> {
    if let Some(configured) = command
        .map(str::trim)
        .filter(|value| value.contains(['/', '\\']) || value.as_bytes().get(1) == Some(&b':'))
    {
        return launch_path(env, Path::new(configured));
    }
    let selected = env.resolve("copilot").or_else(|| {
        env.get("COPILOT_CLI_PATH")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    if let Some(path) = selected {
        return launch_path(env, &path);
    }
    bundled
        .filter(|path| path.is_file())
        .map(|path| (path.to_owned(), None))
}

fn launch_path(env: &Environment, path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let normalized = if path.extension().is_none() {
        path.to_str().and_then(explicit_path)
    } else {
        None
    };
    let path = normalized.as_deref().unwrap_or(path);
    if let Some(extension) = path.extension() {
        if extension.eq_ignore_ascii_case("exe") {
            return path.is_file().then(|| (path.to_owned(), None));
        }
        if extension.eq_ignore_ascii_case("js") {
            return path
                .is_file()
                .then(|| launch_loader(env, path.to_owned()))?;
        }
    }
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty())?;
    let loader = [
        dir.join("node_modules/@github/copilot/npm-loader.js"),
        dir.join("../@github/copilot/npm-loader.js"),
    ]
    .into_iter()
    .find(|entry| entry.is_file())
    .or_else(|| npm_shim_loader(path))?;
    launch_loader(env, loader)
}

fn npm_shim_loader(path: &Path) -> Option<PathBuf> {
    static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)node_modules[\\/]+@github[\\/]copilot[\\/][\w\\/.\-]+\.js")
            .expect("Copilot npm shim entry")
    });
    let bytes = read_bounded(path)?;
    let script = std::str::from_utf8(&bytes).ok()?;
    let loader = path.parent()?.join(ENTRY.find(script)?.as_str());
    loader.is_file().then_some(loader)
}

fn launch_loader(env: &Environment, loader: PathBuf) -> Option<(PathBuf, Option<PathBuf>)> {
    let dir = loader.parent()?;
    let npm_loader = loader
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("npm-loader.js"))
        && dir
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("copilot"))
        && dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("@github"));
    if npm_loader {
        for native in [
            dir.join("../copilot-win32-x64/copilot.exe"),
            dir.join("node_modules/@github/copilot-win32-x64/copilot.exe"),
        ] {
            if native.is_file() {
                return Some((native, None));
            }
        }
    }
    env.resolve("node").map(|node| (node, Some(loader)))
}

pub(super) async fn list(
    env: &Environment,
    binary: &Path,
    script: Option<&Path>,
) -> Result<Value, String> {
    let mut stage = "launching the CLI";
    timeout(
        Duration::from_secs(10),
        query(env, binary, script, &mut stage),
    )
    .await
    .map_err(|_| format!("GitHub Copilot model catalog timed out while {stage}"))?
}

async fn query(
    env: &Environment,
    binary: &Path,
    script: Option<&Path>,
    stage: &mut &'static str,
) -> Result<Value, String> {
    let mut rpc = Rpc::launch(env, binary, script)?;
    *stage = "connecting to the CLI";
    rpc.connect().await?;
    *stage = "waiting for the model list";
    let response = rpc.request(3, "models.list", json!({})).await?;
    if response.get("error").is_some() {
        return Err("GitHub Copilot CLI could not list its models".into());
    }
    Ok(
        json!({"ok":true,"currentModelId":null,"models":provider_models::copilot(&response["result"]["models"])}),
    )
}

pub(super) struct Rpc {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    _child: Child,
    _job: netcatty_windows_webview::processes::ProcessJob,
}

impl Rpc {
    pub(super) fn launch(
        env: &Environment,
        binary: &Path,
        script: Option<&Path>,
    ) -> Result<Self, String> {
        let mut command = Command::new(binary);
        if let Some(script) = script {
            command.arg(script);
        }
        command
            .args(["--headless", "--no-auto-update", "--stdio"])
            .env_clear()
            .envs(env.values())
            .env_remove("NODE_DEBUG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|_| "Could not launch the GitHub Copilot CLI")?;
        let handle = child
            .raw_handle()
            .ok_or("GitHub Copilot CLI closed during launch")?;
        let job = netcatty_windows_webview::processes::ProcessJob::attach(handle as isize)
            .map_err(|_| "Could not manage the GitHub Copilot CLI process")?;
        Ok(Self {
            input: child
                .stdin
                .take()
                .ok_or("GitHub Copilot CLI input is unavailable")?,
            output: BufReader::new(
                child
                    .stdout
                    .take()
                    .ok_or("GitHub Copilot CLI output is unavailable")?,
            ),
            _child: child,
            _job: job,
        })
    }

    pub(super) async fn connect(&mut self) -> Result<(), String> {
        let mut handshake = self.request(1, "connect", json!({})).await?;
        if handshake["error"]["code"] == -32601
            || handshake["error"]["message"] == "Unhandled method connect"
        {
            handshake = self.request(2, "ping", json!({})).await?;
        }
        if handshake["result"]["protocolVersion"].as_u64() != Some(PROTOCOL) {
            return Err("GitHub Copilot CLI reported an unsupported SDK protocol version".into());
        }
        Ok(())
    }

    pub(super) async fn send(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<(), String> {
        let request =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
                .map_err(|_| "Could not encode the GitHub Copilot SDK request")?;
        let header = format!("Content-Length: {}\r\n\r\n", request.len());
        self.input
            .write_all(header.as_bytes())
            .await
            .map_err(|_| "Could not write the GitHub Copilot SDK request")?;
        self.input
            .write_all(&request)
            .await
            .map_err(|_| "Could not write the GitHub Copilot SDK request")?;
        self.input
            .flush()
            .await
            .map_err(|_| "Could not write the GitHub Copilot SDK request".into())
    }

    pub(super) async fn request(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.send(id, method, params).await?;
        loop {
            let response = self.read_frame().await?;
            if response.get("method").is_none() && response["id"].as_u64() == Some(id) {
                return Ok(response);
            }
            if response.get("method").is_some() && response.get("id").is_some() {
                return Err("GitHub Copilot asked for an unexpected client action".into());
            }
        }
    }

    pub(super) async fn read_frame(&mut self) -> Result<Value, String> {
        let mut remaining = HEADER_LIMIT;
        let mut length = None;
        let mut header = String::new();
        loop {
            header.clear();
            let size = (&mut self.output)
                .take(remaining as u64)
                .read_line(&mut header)
                .await
                .map_err(|_| "Could not read the GitHub Copilot catalog response")?;
            if size == 0 || !header.ends_with('\n') {
                return Err("GitHub Copilot sent an incomplete SDK frame".into());
            }
            remaining -= size;
            let line = header.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                break;
            }
            let (name, value) = line
                .split_once(':')
                .ok_or("GitHub Copilot sent an invalid SDK frame header")?;
            if name.eq_ignore_ascii_case("Content-Length") {
                let size = value
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|size| (1..=FRAME_LIMIT).contains(size))
                    .ok_or("GitHub Copilot sent an invalid SDK frame length")?;
                if length.replace(size).is_some() {
                    return Err("GitHub Copilot sent more than one SDK frame length".into());
                }
            }
        }
        let mut data = vec![0; length.ok_or("GitHub Copilot omitted the SDK frame length")?];
        self.output
            .read_exact(&mut data)
            .await
            .map_err(|_| "GitHub Copilot sent an incomplete SDK message")?;
        serde_json::from_slice(&data)
            .map_err(|_| "GitHub Copilot sent an invalid SDK message".into())
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, fs};

    use super::*;
    use crate::ai_cli_discovery::{Request, request};

    #[tokio::test]
    async fn model_catalog_uses_stdio_frames_and_falls_back_to_the_legacy_ping() {
        let fixture = tempfile::tempdir().unwrap();
        let cli = fixture.path().join("Copilot 测试.js");
        fs::write(&cli, r#"
const assert = require('node:assert/strict');
assert.deepEqual(process.argv.slice(2), ['--headless', '--no-auto-update', '--stdio']);
const methods = [];
let input = Buffer.alloc(0);
const emit = value => {
  const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...value }));
  const header = `Content-Length: ${body.length}\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n`;
  process.stdout.write(header.slice(0, 8));
  process.stdout.write(header.slice(8));
  process.stdout.write(body);
};
process.stdin.on('data', bytes => {
  input = Buffer.concat([input, bytes]);
  while (input.length > 0) {
    const boundary = input.indexOf('\r\n\r\n');
    if (boundary < 0) return;
    const length = Number(input.subarray(0,boundary).toString().split(':')[1]);
    const end = boundary + 4 + length;
    if (input.length < end) return;
    const call = JSON.parse(input.subarray(boundary + 4, end));
    input = input.subarray(end);
    methods.push(call.method);
    assert.deepEqual(call.params, {});
    if (call.method === 'connect') {
      if (process.env.COPILOT_HOME === 'profile-legacy') emit({id:call.id,error:{code:-32601,message:'Unhandled method connect'}});
      else emit({id:call.id,result:{protocolVersion:3}});
    } else if (call.method === 'ping') {
      emit({id:call.id,result:{protocolVersion:3}});
    } else if (call.method === 'models.list') {
      assert.deepEqual(methods, process.env.COPILOT_HOME === 'profile-legacy' ? ['connect','ping','models.list'] : ['connect','models.list']);
      emit({method:'log', params:{message:'fixture update'}});
      emit({id:call.id,result:{models:[{id:'profile-model', name:process.env.COPILOT_HOME}, null, {id:'auto',name:''}]}});
    } else {
      assert.fail(`Unexpected method ${call.method}`);
    }
  }
});
"#).unwrap();
        let load = |profile: &str, cache_only| {
            request(
                Request::SdkModels {
                    sdk_backend: "copilot".into(),
                    agent_command: Some(cli.to_str().unwrap().into()),
                    agent_env: Some(HashMap::from([("COPILOT_HOME".into(), profile.into())])),
                    force: None,
                    cache_only: Some(cache_only),
                },
                "0.0.0",
            )
        };
        for profile in ["profile-modern", "profile-legacy"] {
            assert_eq!(load(profile, true).await.unwrap()["models"], json!([]));
            let result = load(profile, false).await.unwrap();
            assert_eq!(
                result,
                json!({"ok":true,"currentModelId":null,
                "models":[{"id":"profile-model","name":profile},{"id":"auto","name":"auto"}]})
            );
            assert_eq!(load(profile, true).await.unwrap(), result);
        }
    }

    #[test]
    fn uses_the_native_copilot_binary_in_both_npm_layouts() {
        let fixture = tempfile::tempdir().unwrap();
        let env = Environment::read();
        let github = fixture.path().join("node_modules/@github");
        let root = github.join("copilot");
        let loader = root.join("npm-loader.js");
        fs::create_dir_all(&root).unwrap();
        fs::write(&loader, "").unwrap();
        let native = github.join("copilot-win32-x64/copilot.exe");
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(&native, "").unwrap();
        let global_shim = fixture.path().join("copilot.cmd");
        let local_shim = fixture.path().join("node_modules/.bin/copilot.ps1");
        for shim in [&global_shim, &local_shim, &loader] {
            let (binary, script) = launch_path(&env, shim).unwrap();
            assert_eq!(
                binary.canonicalize().unwrap(),
                native.canonicalize().unwrap()
            );
            assert!(script.is_none());
        }
    }
}
