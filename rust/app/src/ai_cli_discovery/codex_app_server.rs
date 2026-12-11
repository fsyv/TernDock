use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

#[cfg(windows)]
use super::codebuddy_catalog;
use super::{
    catalog_store, claude_catalog, copilot_catalog, mimo_catalog, opencode_catalog,
    environment::{Environment, catalog_env_keys},
    resolve_selected, run,
};

pub(crate) mod turns;

pub(super) async fn status(env: &Environment, command: Option<&str>) -> Value {
    let (binary, script) = match launch(env, command) {
        Ok(launch) => launch,
        Err(error) => return json!({"ok":true,"available":false,"error":error}),
    };
    let mut args = vec!["app-server", "--help"];
    if let Some(script) = script.as_deref().and_then(Path::to_str) {
        args.insert(0, script);
    }
    let result = run(&binary, &args, env, Duration::from_secs(5)).await;
    match result {
        Ok(output) if output.exit_code == Some(0) => {
            let text = output.merged().to_ascii_lowercase();
            if ["run the app server", "--listen", "--stdio"]
                .iter()
                .any(|flag| text.contains(flag))
            {
                json!({"ok":true,"available":true})
            } else {
                json!({"ok":true,"available":false,"error":"This Codex CLI does not advertise App Server support."})
            }
        }
        Ok(output) => json!({"ok":true,"available":false,"error":output.merged()}),
        Err(error) => json!({"ok":true,"available":false,"error":error}),
    }
}

fn launch(env: &Environment, command: Option<&str>) -> Result<(PathBuf, Option<PathBuf>), String> {
    let command = command.map(str::trim).filter(|command| !command.eq_ignore_ascii_case("codex"));
    let script = command.map(Path::new).filter(|path| {
        path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| {
            ["js", "mjs", "cjs"].iter().any(|suffix| extension.eq_ignore_ascii_case(suffix))
        }) && path.is_file()
    }).and_then(|path| std::path::absolute(path).ok());
    let binary = script.or_else(|| resolve_selected(env, "codex", command)).ok_or("Codex CLI not found")?;
    let extension = binary
        .extension()
        .and_then(|suffix| suffix.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "cmd" | "bat" | "ps1" => Err(
            "Codex App Server requires a native Codex executable or a JavaScript entry point"
                .into(),
        ),
        "js" | "cjs" | "mjs" => env
            .resolve("node")
            .map(|node| (node, Some(binary)))
            .ok_or("Node.js was not found for the configured Codex entry point".into()),
        _ => Ok((binary, None)),
    }
}

struct CachedModel {
    alias: String,
    exact: String,
    at: Instant,
    value: Value,
}

static CATALOG: LazyLock<Mutex<VecDeque<CachedModel>>> = LazyLock::new(Mutex::default);

pub(super) struct CatalogOptions<'a> {
    pub(super) force: bool,
    pub(super) cache_only: bool,
    pub(super) persisted: Option<&'a Path>,
    pub(super) bundled_copilot: Option<&'a Path>,
}

pub(super) async fn catalog(
    env: &Environment,
    backend: &str,
    command: Option<&str>,
    settings: Option<&HashMap<String, String>>,
    version: &str,
    options: CatalogOptions<'_>,
) -> Value {
    let CatalogOptions { force, cache_only, persisted, bundled_copilot } = options;
    let env = env.for_catalog(settings, backend);
    let cursor_configured = settings
        .and_then(|settings| settings.get("NETCATTY_CURSOR_CLI_BIN"))
        .map(String::as_str)
        .and_then(cursor_override)
        .or_else(|| command.and_then(cursor_override));
    let alias = catalog_key(&(
        backend,
        command,
        env.home(),
        env.get("CODEX_HOME"),
        env.get("PATH"),
        persisted,
        settings.map(|vars| vars.iter().collect::<BTreeMap<_, _>>()),
        catalog_env_keys(backend).iter().map(|name| env.get(name)).collect::<Vec<_>>(),
    ));
    let process = match backend {
        "codex" => launch(&env, command),
        "claude" => claude_catalog::launch(&env, command),
        #[cfg(windows)]
        "codebuddy" => codebuddy_catalog::launch(&env, command),
        "cursor" => cursor_binary(&env, cursor_configured).map(|path| (path, None))
            .ok_or_else(|| "Cursor Agent CLI was not found".into()),
        "mimo" => mimo_catalog::binary(&env, command).map(|path| (path, None))
            .ok_or_else(|| "MiMo Code CLI was not found".into()),
        "opencode" => opencode_catalog::binary(&env, command).map(|path| (path, None))
            .ok_or_else(|| "OpenCode CLI not found or not runnable".into()),
        "copilot" => copilot_catalog::launch(&env, command, bundled_copilot)
            .ok_or_else(|| "GitHub Copilot CLI was not found".into()),
        _ => resolve_selected(&env, backend, command).map(|path| (path, None))
            .ok_or_else(|| "Agent CLI was not found".into()),
    };
    let exact = process.as_ref().ok().map(|process| catalog_key(&(&alias, process)));
    let saved = CATALOG
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|row| row.alias == alias && exact.as_ref().is_none_or(|key| row.exact == *key))
        .map(|row| (row.value.clone(), row.at));
    if let Some((value, _)) = saved
        .as_ref()
        .filter(|(_, at)| cache_only || !force && at.elapsed() < Duration::from_secs(300))
    {
        return value.clone();
    }
    let on_disk = if let Some(path) = persisted {
        let path = path.to_owned();
        let alias = alias.clone();
        let exact = exact.clone();
        tokio::task::spawn_blocking(move || catalog_store::lookup(&path, &alias, exact.as_deref()))
            .await.ok().flatten()
    } else {
        None
    };
    if let Some(entry) = on_disk.as_ref().filter(|entry| cache_only || !force && entry.fresh()) {
        return entry.value();
    }
    let fallback = |warning| json!({"ok":true,"currentModelId":null,"models":[],"warning":warning});
    let last_known = || on_disk.as_ref().map(catalog_store::Entry::value)
        .or_else(|| saved.as_ref().map(|(value, _)| value.clone()));
    if cache_only {
        return json!({"ok":true,"currentModelId":null,"models":[]});
    }
    let (binary, script) = match process {
        Ok(process) => process,
        Err(error) => return last_known().unwrap_or_else(|| fallback(error)),
    };
    let fetched = match backend {
        "codex" => timeout(
            Duration::from_secs(30),
            query_catalog(&binary, script.as_deref(), &env, version),
        )
        .await
        .map_err(|_| "Codex App Server model catalog timed out".to_owned())
        .and_then(|result| result),
        "claude" => timeout(Duration::from_secs(28), claude_catalog::list(&env, &binary, script.as_deref()))
            .await
            .map_err(|_| "Claude Code model catalog timed out".into())
            .and_then(|result| result),
        #[cfg(windows)]
        "codebuddy" => timeout(Duration::from_secs(28), codebuddy_catalog::list(&env, &binary, script.as_deref()))
            .await
            .map_err(|_| "CodeBuddy model catalog timed out".into())
            .and_then(|result| result),
        "cursor" => cursor_catalog(&env, &binary).await,
        "mimo" => mimo_catalog::list(&env, &binary).await,
        "opencode" => opencode_catalog::list(&env, &binary).await,
        "copilot" => copilot_catalog::list(&env, &binary, script.as_deref()).await,
        _ => acp_catalog(&env, backend, &binary, version).await,
    };
    match fetched {
        Ok(mut value)
            if value["models"]
                .as_array()
                .is_some_and(|models| !models.is_empty()) =>
        {
            let fetched_at = chrono::Utc::now().timestamp_millis();
            if persisted.is_some() {
                value["source"] = json!("live");
                value["fetchedAt"] = json!(catalog_store::timestamp(fetched_at));
            }
            if let Some(exact) = exact {
                {
                    let mut cache = CATALOG.lock().unwrap();
                    cache.retain(|row| row.exact != exact);
                    cache.push_back(CachedModel {
                        alias: alias.clone(),
                        exact: exact.clone(),
                        at: Instant::now(),
                        value: value.clone(),
                    });
                    while cache.len() > 32 {
                        cache.pop_front();
                    }
                }
                if let Some(path) = persisted {
                    let path = path.to_owned();
                    let value = value.clone();
                    let _ = tokio::task::spawn_blocking(move || catalog_store::save(&path, alias, exact, &value, fetched_at)).await;
                }
            }
            value
        }
        Ok(value) => last_known().unwrap_or(value),
        Err(error) => last_known().unwrap_or_else(|| fallback(error)),
    }
}

fn catalog_key(value: &impl serde::Serialize) -> String {
    let encoded = serde_json::to_vec(value).unwrap_or_default();
    ring::digest::digest(&ring::digest::SHA256, &encoded).as_ref().iter()
        .map(|byte| format!("{byte:02x}")).collect()
}

async fn query_catalog(
    binary: &Path,
    script: Option<&Path>,
    env: &Environment,
    version: &str,
) -> Result<Value, String> {
    let mut server = Connection::start(binary, script, env, version).await?;
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let page = server
            .request("model/list", json!({"cursor":cursor,"limit":100}))
            .await?;
        let data = page["data"]
            .as_array()
            .ok_or("Codex model list response is invalid")?;
        models.extend(data.iter().filter_map(normalize_model));
        if models.len() > 2048 {
            return Err("Codex returned too many models".into());
        }
        let Some(next) = page["nextCursor"].as_str().filter(|next| !next.is_empty()) else {
            break;
        };
        if seen.len() >= 32 || !seen.insert(next.to_owned()) {
            return Err("Codex model list pagination is invalid".into());
        }
        cursor = json!(next);
    }
    let current = models
        .iter()
        .find(|model| model["isDefault"] == true)
        .and_then(|model| {
            let id = model["id"].as_str()?;
            let effort = model["defaultThinkingLevel"].as_str();
            Some(match effort {
                Some(level)
                    if model["thinkingLevels"]
                        .as_array()
                        .is_some_and(|levels| levels.iter().any(|item| item == level)) =>
                {
                    format!("{id}/{level}")
                }
                _ => id.to_owned(),
            })
        });
    Ok(json!({"ok":true,"currentModelId":current,"models":models}))
}

impl Connection {
    fn is_running(&mut self) -> bool {
        self._child.try_wait().is_ok_and(|status| status.is_none())
    }

    async fn start(
        binary: &Path,
        script: Option<&Path>,
        env: &Environment,
        version: &str,
    ) -> Result<Self, String> {
        let mut server = Self::spawn(binary, script, &["app-server", "--stdio"], env, false)?;
        server.request("initialize", json!({
            "clientInfo": {"name": "netcatty", "title": "Netcatty", "version": version},
            "capabilities": {"experimentalApi": true, "requestAttestation": false, "mcpServerOpenaiFormElicitation": false},
        })).await?;
        server
            .write(json!({"method":"initialized","params":{}}))
            .await?;
        Ok(server)
    }

    fn spawn(
        binary: &Path,
        script: Option<&Path>,
        args: &[&str],
        env: &Environment,
        jsonrpc: bool,
    ) -> Result<Self, String> {
        Self::spawn_in(binary, script, args, env, jsonrpc, None)
    }

    pub(super) fn spawn_in(
        binary: &Path,
        script: Option<&Path>,
        args: &[&str],
        env: &Environment,
        jsonrpc: bool,
        cwd: Option<&Path>,
    ) -> Result<Self, String> {
        let mut command = Command::new(binary);
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        command
            .args(script)
            .args(args)
            .env_clear()
            .envs(env.values())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .creation_flags(0x0800_0000);
        let mut child = command.spawn().map_err(error)?;
        let handle = child
            .raw_handle()
            .ok_or("The SDK process exited during launch")?;
        let job = netcatty_windows_webview::processes::ProcessJob::attach(handle as isize)
            .map_err(error)?;
        let input = child
            .stdin
            .take()
            .ok_or("SDK process input is unavailable")?;
        let output = child
            .stdout
            .take()
            .ok_or("SDK process output is unavailable")?;
        Ok(Connection {
            _job: job,
            _child: child,
            input: Some(input),
            output: BufReader::new(output),
            next_id: 0,
            line: Vec::new(),
            queued: VecDeque::new(),
            jsonrpc,
        })
    }
}

fn normalize_model(model: &Value) -> Option<Value> {
    let id = model["id"].as_str().filter(|id| !id.is_empty())?;
    if model["hidden"] == true {
        return None;
    }
    let levels: Vec<_> = model["supportedReasoningEfforts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            entry["reasoningEffort"]
                .as_str()
                .filter(|effort| !effort.is_empty())
        })
        .collect();
    let mut row = json!({"id":id,"name": model["displayName"].as_str().filter(|name| !name.is_empty()).unwrap_or(id),
        "thinkingLevels":levels,"isDefault":model["isDefault"] == true});
    for (field, key) in [
        ("description", "description"),
        ("defaultReasoningEffort", "defaultThinkingLevel"),
    ] {
        if let Some(text) = model[field].as_str().filter(|text| !text.is_empty()) {
            row[key] = json!(text);
        }
    }
    Some(row)
}

pub(super) struct Connection {
    _job: netcatty_windows_webview::processes::ProcessJob,
    _child: tokio::process::Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    next_id: u32,
    line: Vec<u8>,
    queued: VecDeque<Value>,
    jsonrpc: bool,
}

impl Connection {
    pub(super) async fn write(&mut self, mut value: Value) -> Result<(), String> {
        if self.jsonrpc {
            value["jsonrpc"] = json!("2.0");
        }
        let mut line = serde_json::to_vec(&value).map_err(error)?;
        line.push(b'\n');
        self.input.as_mut().ok_or("SDK process input is closed")?.write_all(&line).await.map_err(error)
    }

    fn close_input(&mut self) {
        self.input.take();
    }

    async fn finish(&mut self) {
        let _ = timeout(Duration::from_secs(2), self._child.wait()).await;
    }

    async fn begin_request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(json!({"id":id,"method":method,"params":params}))
            .await?;
        Ok(u64::from(id))
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.begin_request(method, params).await?;
        loop {
            let response = self.next_message().await?;
            if response.get("method").is_some() {
                if let Some(id) = response.get("id") {
                    if response["method"] == "item/tool/requestUserInput" && self.queued.len() < 64
                    {
                        self.queued.push_back(response);
                    } else {
                        self.decline(&response, id).await?;
                    }
                } else if self.queued.len() < 64 && response.to_string().len() <= 65_536 {
                    self.queued.push_back(response);
                }
                continue;
            }
            if response["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(result) = response.get("result") {
                return Ok(result.clone());
            }
            return Err(response["error"]["message"]
                .as_str()
                .unwrap_or("Codex App Server returned an error")
                .chars()
                .take(512)
                .collect());
        }
    }

    async fn decline(&mut self, request: &Value, id: &Value) -> Result<(), String> {
        let reply = match request["method"].as_str() {
            Some("item/tool/requestUserInput") => json!({"answers":{}}),
            Some("item/permissions/requestApproval") => json!({"permissions":{},"scope":"turn"}),
            Some("item/commandExecution/requestApproval" | "item/fileChange/requestApproval") => json!({"decision":"decline"}),
            _ => return self.write(json!({"id":id,"error":{"code":-32601,"message":"This server request is unavailable in this session"}})).await,
        };
        self.write(json!({"id":id,"result":reply})).await
    }

    pub(super) async fn next_message(&mut self) -> Result<Value, String> {
        const LIMIT: usize = 8 * 1024 * 1024;
        loop {
            let remaining = LIMIT + 1 - self.line.len();
            let bytes = (&mut self.output)
                .take(remaining as u64)
                .read_until(b'\n', &mut self.line)
                .await
                .map_err(error)?;
            if bytes == 0 || self.line.len() > LIMIT {
                return Err("SDK process output closed or exceeded its message limit".into());
            }
            let parsed = serde_json::from_slice(&self.line);
            self.line.clear();
            if let Ok(value) = parsed {
                return Ok(value);
            }
        }
    }

    async fn notification(&mut self) -> Result<Value, String> {
        loop {
            if let Some(event) = self.queued.pop_front() {
                return Ok(event);
            }
            let response = self.next_message().await?;
            if response.get("method").is_some() {
                return Ok(response);
            }
        }
    }
}

fn cursor_override(value: &str) -> Option<&str> {
    let value = value.trim();
    let stem = Path::new(value).file_stem()?.to_str()?;
    (!stem.eq_ignore_ascii_case("cursor") && !value.eq_ignore_ascii_case("cursor-agent"))
        .then_some(value)
}

pub(super) fn cursor_binary(env: &Environment, configured: Option<&str>) -> Option<PathBuf> {
    let configured = configured.and_then(cursor_override);
    resolve_selected(env, "cursor-agent", configured).or_else(|| {
        if configured.is_some() {
            return None;
        }
        let directory = PathBuf::from(env.get("LOCALAPPDATA")?).join("cursor-agent");
        ["cursor-agent.exe", "cursor-agent.cmd"]
            .map(|name| directory.join(name))
            .into_iter()
            .find(|path| path.is_file())
    })
}

fn cursor_shim_launch(binary: &Path) -> Option<(PathBuf, PathBuf)> {
    static SHIM: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)"([^"\r\n]*node\.exe)"\s+"([^"\r\n]*index\.js)""#).unwrap()
    });
    static DIR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("(?i)%~dp0").unwrap());
    let suffix = binary.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(suffix.as_str(), "cmd" | "bat") {
        return None;
    }
    let install = binary.parent()?;
    let pair = |node: PathBuf, script: PathBuf| {
        (node.is_file() && script.is_file()).then_some((node, script))
    };
    let mut text = String::new();
    if std::fs::File::open(binary)
        .and_then(|file| file.take(64 * 1024).read_to_string(&mut text))
        .is_ok()
        && let Some(line) = SHIM.captures(&text)
    {
        let absolute_dir = format!("{}{}", install.display(), std::path::MAIN_SEPARATOR);
        let expand = |segment: &str| {
            let name = DIR.replace_all(segment, |_: &regex::Captures<'_>| absolute_dir.as_str());
            install.join(name.as_ref())
        };
        if let Some(found) = pair(expand(&line[1]), expand(&line[2])) {
            return Some(found);
        }
    }
    std::fs::read_dir(install.join("versions"))
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let directory = entry.path();
            let pair = pair(directory.join("node.exe"), directory.join("index.js"))?;
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
            Some(((modified, entry.file_name()), pair))
        })
        .max_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, pair)| pair)
}

async fn run_cursor(
    binary: &Path,
    args: &[&str],
    env: &Environment,
    timeout: Duration,
) -> Result<super::Output, String> {
    if let Some((node, script)) = cursor_shim_launch(binary) {
        let script = script.to_str().ok_or("Cursor Agent CLI entry path is invalid")?;
        let arguments: Vec<_> = std::iter::once(script).chain(args.iter().copied()).collect();
        return run(&node, &arguments, env, timeout).await;
    }
    run(binary, args, env, timeout).await
}

pub(super) async fn cursor_login_status(env: &Environment, binary: &Path) -> (bool, Option<String>) {
    let env = env.for_catalog(None, "cursor");
    let Ok(output) =
        run_cursor(binary, &["status", "--format", "json"], &env, Duration::from_secs(8)).await
    else {
        return (false, None);
    };
    let raw = output.stdout.trim_start_matches('\u{feff}').trim();
    let parsed: Option<Value> = serde_json::from_str(raw).ok().or_else(|| {
        let candidate = raw.get(raw.find('{')?..=raw.rfind('}')?)?;
        serde_json::from_str(candidate).ok()
    });
    let Some(parsed) = parsed.filter(|value: &Value| {
        value["isAuthenticated"] == true || value["status"] == "authenticated"
    }) else {
        return (false, None);
    };
    (true, parsed["userInfo"]["email"].as_str().map(str::to_owned))
}

async fn cursor_catalog(env: &Environment, binary: &Path) -> Result<Value, String> {
    let output = run_cursor(binary, &["models"], env, Duration::from_secs(15)).await?;
    if output.exit_code != Some(0) {
        return Err("Cursor Agent CLI could not list models".into());
    }
    if output.stdout.len() > 1024 * 1024 {
        return Err("Cursor Agent CLI model catalog is too large".into());
    }
    Ok(parse_cursor_models(&output.stdout))
}

fn parse_cursor_models(stdout: &str) -> Value {
    static ROW: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^([a-zA-Z0-9][a-zA-Z0-9._-]*)\s+-\s+(.+)$").unwrap()
    });
    static CURRENT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\s*\(\s*current(?:\s*,\s*default)?\s*\)\s*").unwrap()
    });
    static SPACING: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\s{2,}").unwrap());
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut current = None;
    for line in stdout.lines() {
        let Some(row) = ROW.captures(line.trim()) else {
            continue;
        };
        let id = row.get(1).unwrap().as_str();
        if !seen.insert(id) {
            continue;
        }
        let name = row.get(2).unwrap().as_str().trim();
        if CURRENT.is_match(name) {
            current = Some(id);
        }
        let name = CURRENT.replace_all(name, " ");
        let name = SPACING.replace_all(&name, " ");
        let name = name.trim();
        models.push(json!({ "id": id, "name": if name.is_empty() { id } else { name } }));
    }
    let current = current.or_else(|| seen.contains("auto").then_some("auto"));
    json!({"ok":true,"currentModelId":current,"models":models})
}

async fn acp_catalog(
    env: &Environment,
    backend: &str,
    binary: &Path,
    version: &str,
) -> Result<Value, String> {
    let args: &[&str] = if backend == "grok" {
        &["--no-auto-update", "agent", "stdio"]
    } else {
        &["acp", "--stdio"]
    };
    let result = timeout(Duration::from_secs(10), async {
        let mut rpc = Connection::spawn(binary, None, args, env, true)?;
        let initialized = rpc.request("initialize", json!({"protocolVersion":1,"clientInfo":{"name":"netcatty","version":version},
            "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}})).await?;
        let catalog = if backend == "grok" {
            [&initialized["_meta"]["modelState"],&initialized["modelState"],&initialized["agentCapabilities"]["_meta"]["modelState"]]
                .into_iter().find(|state| state.is_object()).cloned().unwrap_or_default()
        } else {
            let cwd = env.home().ok_or("Could not determine the Agent CLI working directory")?;
            rpc.request("session/new", json!({"cwd":cwd,"mcpServers":[]})).await?["models"].clone()
        };
        Ok::<_, String>(normalize_acp_catalog(catalog))
    }).await;
    if let Ok(Ok(catalog)) = result
        && catalog["models"]
            .as_array()
            .is_some_and(|models| !models.is_empty())
    {
        return Ok(catalog);
    }
    let args: &[&str] = if backend == "grok" {
        &["--no-auto-update", "models"]
    } else {
        &["models"]
    };
    let output = run(binary, args, env, Duration::from_secs(10)).await?;
    if output.exit_code != Some(0) {
        return Err("Agent CLI could not list models".into());
    }
    if backend == "grok" {
        return Ok(grok_cli_catalog(&output.stdout));
    }
    let mut seen = HashSet::new();
    let models: Vec<_> = output
        .stdout
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (id, name) = line.split_once('\t').unwrap_or((line, line));
            let id = id.trim();
            if id.is_empty() || id.chars().any(char::is_whitespace) || !seen.insert(id) {
                return None;
            }
            Some(json!({"id":id,"name":name.trim()}))
        })
        .take(2048)
        .collect();
    let current = models.first().and_then(|row| row["id"].as_str());
    Ok(json!({"ok":true,"currentModelId":current,"models":models}))
}

fn grok_cli_catalog(stdout: &str) -> Value {
    static BULLET: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[*•‣-]+\s*([a-zA-Z0-9][a-zA-Z0-9._-]*)\s*(.*)$").unwrap()
    });
    static DEFAULT: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\s*\(\s*default\s*\)\s*").unwrap());
    static HEADER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)^Default model:\s*(\S+)").unwrap());
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut current = None;
    let mut header = None;
    for line in stdout.lines().map(str::trim) {
        if let Some(row) = HEADER.captures(line) {
            header = row.get(1).map(|part| part.as_str());
            continue;
        }
        let Some(row) = BULLET.captures(line) else {
            continue;
        };
        let id = row.get(1).unwrap().as_str();
        if !seen.insert(id) {
            continue;
        }
        let tail = row.get(2).unwrap().as_str();
        if DEFAULT.is_match(tail) {
            current = Some(id);
        }
        let text = DEFAULT.replace_all(tail, " ");
        let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
        models.push(json!({"id":id,"name":if name.is_empty() { id } else { &name }}));
        if models.len() >= 2048 {
            break;
        }
    }
    if current.is_none()
        && let Some(id) = header
    {
        current = Some(id);
        if !seen.contains(id) {
            models.insert(0, json!({"id":id,"name":id}));
        }
    }
    json!({"ok":true,"currentModelId":current,"models":models})
}

fn normalize_acp_catalog(catalog: Value) -> Value {
    let current = catalog["currentModelId"]
        .as_str()
        .or_else(|| catalog["current_model_id"].as_str());
    let mut seen = HashSet::new();
    let models: Vec<_> = catalog["availableModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry["modelId"]
                .as_str()
                .or_else(|| entry["id"].as_str())?
                .trim();
            if id.is_empty() || !seen.insert(id) {
                return None;
            }
            let name = entry["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            let mut row = json!({"id":id,"name":name});
            if let Some(description) = entry["description"].as_str() {
                row["description"] = json!(description);
            }
            let meta = entry.get("_meta").unwrap_or(&entry["meta"]);
            if meta["supportsReasoningEffort"] == true || meta["supports_reasoning_effort"] == true
            {
                let mut levels = Vec::new();
                let mut default = None;
                for choice in meta["reasoningEfforts"]
                    .as_array()
                    .or_else(|| meta["reasoning_efforts"].as_array())
                    .into_iter()
                    .flatten()
                {
                    if let Some(level) = choice["value"]
                        .as_str()
                        .or_else(|| choice["id"].as_str())
                        .filter(|level| matches!(*level, "low" | "medium" | "high" | "xhigh"))
                    {
                        if choice["default"] == true {
                            default = Some(level);
                        }
                        if !levels.contains(&level) {
                            levels.push(level);
                        }
                    }
                }
                if levels.is_empty() {
                    levels.extend(["low", "medium", "high", "xhigh"]);
                }
                let default = meta["reasoningEffort"]
                    .as_str()
                    .or_else(|| meta["reasoning_effort"].as_str())
                    .filter(|level| levels.contains(level))
                    .or(default)
                    .or_else(|| levels.contains(&"high").then_some("high"))
                    .unwrap_or(levels[0]);
                row["thinkingLevels"] = json!(levels);
                row["defaultThinkingLevel"] = json!(default);
            }
            Some(row)
        })
        .take(2048)
        .collect();
    let expanded = current.map(|id| {
        models
            .iter()
            .find(|row| row["id"] == id)
            .and_then(|row| row["defaultThinkingLevel"].as_str())
            .map_or_else(|| id.to_owned(), |effort| format!("{id}/{effort}"))
    });
    json!({"ok":true,"currentModelId":expanded,"models":models})
}

fn error(value: impl std::fmt::Display) -> String {
    value.to_string()
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    fn resolves_the_windows_cursor_installer_shim() {
        let install = tempfile::tempdir().unwrap();
        let version = install.path().join("versions").join("安装 1");
        std::fs::create_dir_all(&version).unwrap();
        let node = version.join("node.exe");
        let entry = version.join("index.js");
        std::fs::write(&node, []).unwrap();
        std::fs::write(&entry, []).unwrap();
        let shim = install.path().join("cursor-agent.cmd");
        std::fs::write(
            &shim,
            "\"%~dp0versions\\安装 1\\node.exe\" \"%~dp0versions\\安装 1\\index.js\" %*",
        )
        .unwrap();
        assert_eq!(cursor_shim_launch(&shim), Some((node.clone(), entry.clone())));
        std::fs::write(&shim, "@echo off").unwrap();
        assert_eq!(cursor_shim_launch(&shim), Some((node, entry)));
    }
}
