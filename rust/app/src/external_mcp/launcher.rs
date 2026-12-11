use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    time::Duration,
};

use serde::Deserialize;
use serde_json::Value;

use super::{server::PATH, write_file};

const MAX_MESSAGE: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct Discovery {
    host: String,
    port: u16,
    token: String,
}

pub(super) fn write_command(
    command: &Path,
    executable: &Path,
    discovery: &Path,
) -> Result<(), String> {
    let exe = executable
        .to_str()
        .ok_or("Invalid Netcatty executable path")?
        .replace('%', "%%");
    let path = discovery
        .to_str()
        .ok_or("Invalid MCP discovery path")?
        .replace('%', "%%");
    if [&exe, &path]
        .iter()
        .any(|path| path.contains(['\r', '\n', '"']))
    {
        return Err("Invalid path for the Windows MCP launcher".into());
    }
    let script = format!(
        "@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"{exe}\" --external-mcp-stdio \"{path}\"\r\n"
    );
    write_file(command, script.as_bytes())
}

pub(crate) fn bootstrap() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--external-mcp-stdio")) {
        return None;
    }
    let Some(path) = args.next() else {
        eprintln!("Netcatty MCP requires a discovery file.");
        return Some(1);
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())
        .and_then(|runtime| runtime.block_on(run(Path::new(&path))));
    if let Err(error) = result {
        eprintln!("Netcatty MCP: {error}");
        return Some(1);
    }
    Some(0)
}

async fn run(path: &Path) -> Result<(), String> {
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
    let url = format!("http://127.0.0.1:{}{PATH}", discovery.port);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(145))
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
        let mut response = client
            .post(&url)
            .bearer_auth(&discovery.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(line.clone())
            .send()
            .await
            .map_err(|_| "Could not connect to Netcatty MCP.")?;
        if response.status() == reqwest::StatusCode::ACCEPTED {
            continue;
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
        serde_json::to_writer(&mut output, &message).map_err(|_| "Could not write MCP output.")?;
        output
            .write_all(b"\n")
            .and_then(|()| output.flush())
            .map_err(|_| "Could not write MCP output.")?;
    }
    Ok(())
}
