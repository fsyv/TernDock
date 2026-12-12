use std::{
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};

use super::server::{PATH, rpc_error};
mod desktop;

const MAX_MESSAGE: usize = 4 * 1024 * 1024;
pub(super) const DISCOVERY_ENV: &str = "NETCATTY_EXTERNAL_MCP_DISCOVERY_FILE";
pub(super) const STDIO_ENV: &str = "NETCATTY_EXTERNAL_MCP_STDIO";

#[derive(Deserialize)]
struct Discovery {
    host: String,
    port: u16,
    token: String,
}

pub(super) fn environment(discovery: &Path) -> Value {
    json!({(DISCOVERY_ENV):discovery,(STDIO_ENV):"1"})
}

pub(crate) fn bootstrap() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    let arg = args.next();
    let desktop_only = arg.as_deref() == Some(OsStr::new("--desktop-mcp-stdio"));
    let explicit = desktop_only || arg.as_deref() == Some(OsStr::new("--external-mcp-stdio"));
    let path = if explicit {
        args.next()
    } else if std::env::var_os(STDIO_ENV).as_deref() == Some(OsStr::new("1")) {
        std::env::var_os(DISCOVERY_ENV)
    } else {
        return None;
    };
    let Some(path) = path else {
        eprintln!("TernDock MCP requires a discovery file.");
        return Some(1);
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())
        .and_then(|runtime| runtime.block_on(run(Path::new(&path), desktop_only)));
    if let Err(error) = result {
        eprintln!("TernDock MCP: {error}");
        return Some(1);
    }
    Some(0)
}

fn discover(path: &Path) -> Result<Discovery, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(65537).read_to_end(&mut bytes))
        .map_err(|_| "Enable External MCP and keep the application open.")?;
    if bytes.len() > 65536 {
        return Err("Invalid MCP discovery file.".into());
    }
    let discovery: Discovery =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid MCP discovery file.")?;
    if discovery.host != "127.0.0.1"
        || discovery.port == 0
        || discovery.token.len() != 64
        || !discovery.token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Invalid MCP discovery endpoint.".into());
    }
    Ok(discovery)
}
async fn run(path: &Path, desktop_only: bool) -> Result<(), String> {
    let mut desktop = desktop_only.then(desktop::Desktop::default);
    let fixed = (!desktop_only).then(|| discover(path)).transpose()?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(230))
        .build()
        .map_err(|_| "Could not start MCP transport.")?;
    let mut input = BufReader::new(io::stdin().lock());
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = (&mut input)
            .take((MAX_MESSAGE + 1) as u64)
            .read_until(b'\n', &mut line)
            .map_err(|_| "Could not read MCP input.")?;
        if size == 0 {
            break;
        }
        if size > MAX_MESSAGE {
            return Err("MCP input exceeds the message size limit.".into());
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let message = if let Some(desktop) = &mut desktop {
            let request = match serde_json::from_slice::<Value>(&line) {
                Ok(message) => message,
                Err(_) => Value::Null,
            };
            if request.is_object() && request.get("id").is_none() {
                continue;
            }
            let id = request["id"].clone();
            match desktop.dispatch(path, &client, request).await {
                Ok(message) => message,
                Err(error) => rpc_error(id, -32000, &error),
            }
        } else if let Some(endpoint) = &fixed {
            let Some(message) = forward(&client, endpoint, line.clone()).await? else {
                continue;
            };
            message
        } else {
            return Err("Invalid MCP launch mode.".into());
        };
        serde_json::to_writer(&mut output, &message).map_err(|_| "Could not write MCP output.")?;
        output
            .write_all(b"\n")
            .and_then(|()| output.flush())
            .map_err(|_| "Could not write MCP output.")?;
    }
    Ok(())
}

async fn forward(
    client: &reqwest::Client,
    discovery: &Discovery,
    line: Vec<u8>,
) -> Result<Option<Value>, String> {
    let url = format!("http://127.0.0.1:{}{PATH}", discovery.port);
    let mut response = client
        .post(&url)
        .bearer_auth(&discovery.token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(line)
        .send()
        .await
        .map_err(|_| "Could not connect to TernDock MCP.")?;
    if response.status() == reqwest::StatusCode::ACCEPTED {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!(
            "MCP request returned HTTP {}.",
            response.status().as_u16()
        ));
    }
    let mut reply = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read MCP response.")?
    {
        if reply.len() + chunk.len() > MAX_MESSAGE {
            return Err("MCP response exceeds the message size limit.".into());
        }
        reply.extend_from_slice(&chunk);
    }
    let message: Value = serde_json::from_slice(&reply).map_err(|_| "Invalid MCP response.")?;
    Ok(Some(message))
}
