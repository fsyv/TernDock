use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::time::{Instant, sleep, timeout};

pub(crate) const ARGUMENT: &str = "--netcatty-ssh-proxy";
pub(super) const PIPE_PREFIX: &str = r"\\.\pipe\netcatty-ssh-bridge-";
pub(super) const FRAME_LIMIT: usize = 4096;
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize, Serialize)]
pub(super) struct Discovery {
    pub(super) endpoint: String,
    pub(super) token: String,
    pub(super) pid: u32,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Request {
    pub(super) token: String,
    pub(super) host: String,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Reply {
    pub(super) ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

pub(super) fn valid_bridge_host(host: &str) -> bool {
    static BRIDGE_HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.netcatty$")
            .expect("Netcatty bridge hostname pattern")
    });
    BRIDGE_HOST.is_match(host)
}

async fn connect_pipe(endpoint: &str) -> io::Result<NamedPipeClient> {
    if !endpoint.strip_prefix(PIPE_PREFIX).is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 80
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    }) {
        return Err(io::Error::other("Invalid Netcatty SSH bridge endpoint"));
    }
    let start = Instant::now();
    loop {
        match ClientOptions::new().open(endpoint) {
            Err(error)
                if error.raw_os_error() == Some(231) && start.elapsed() < HANDSHAKE_TIMEOUT =>
            {
                // ERROR_PIPE_BUSY while the listener accepts a preceding client.
                sleep(Duration::from_millis(20)).await;
            }
            result => return result,
        }
    }
}

async fn run(host: &str, discovery_path: &Path) -> io::Result<()> {
    let host = host.trim().to_ascii_lowercase();
    if !valid_bridge_host(&host) {
        return Err(io::Error::other("Invalid Netcatty bridge host"));
    }
    let mut discovery = Vec::new();
    tokio::fs::File::open(discovery_path)
        .await?
        .take(8193)
        .read_to_end(&mut discovery)
        .await?;
    if discovery.len() > 8192 {
        return Err(io::Error::other(
            "Netcatty SSH bridge discovery file is too large",
        ));
    }
    let discovery: Discovery = serde_json::from_slice(&discovery)?;
    if discovery.token.len() != 64 || !discovery.token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(io::Error::other(
            "Netcatty SSH bridge discovery file is incomplete",
        ));
    }
    let mut pipe = BufReader::new(connect_pipe(&discovery.endpoint).await?);
    let mut request = serde_json::to_vec(&Request {
        token: discovery.token,
        host,
    })?;
    request.push(b'\n');
    let reply = timeout(HANDSHAKE_TIMEOUT, async {
        pipe.get_mut().write_all(&request).await?;
        read_frame::<Reply>(&mut pipe).await
    })
    .await??;
    if !reply.ok {
        return Err(io::Error::other(reply.error.unwrap_or_else(|| {
            "Netcatty SSH bridge rejected connection".into()
        })));
    }

    let (mut reading_pipe, mut writing_pipe) = tokio::io::split(pipe);
    let upload = async {
        tokio::io::copy(&mut tokio::io::stdin(), &mut writing_pipe)
            .await
            .map(|_| ())
    };
    let download = async {
        let mut output = tokio::io::stdout();
        let mut bytes = [0; 8192];
        loop {
            let count = reading_pipe.read(&mut bytes).await?;
            if count == 0 {
                return Ok(());
            }
            output.write_all(&bytes[..count]).await?;
            output.flush().await?;
        }
    };
    let result = tokio::select! { result = upload => result, result = download => result };
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

pub(super) async fn read_frame<T: serde::de::DeserializeOwned>(
    reader: impl tokio::io::AsyncBufRead + Unpin,
) -> io::Result<T> {
    let mut frame = Vec::new();
    reader
        .take((FRAME_LIMIT + 1) as u64)
        .read_until(b'\n', &mut frame)
        .await?;
    if frame.last() != Some(&b'\n') || frame.len() > FRAME_LIMIT {
        return Err(io::Error::other("Invalid Netcatty SSH bridge handshake"));
    }
    Ok(serde_json::from_slice(&frame)?)
}

fn run_helper(host: &OsStr, path: &Path) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(run(&host.to_string_lossy(), path));
    // The SSH client's stdin may still be in a blocking read when the pipe closes.
    runtime.shutdown_background();
    result
}

pub(crate) fn bootstrap() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()?.as_os_str() != OsStr::new(ARGUMENT) {
        return None;
    }
    let outcome = match (args.next(), args.next(), args.next()) {
        (Some(host), Some(path), None) => run_helper(&host, Path::new(&path)),
        _ => Err(io::Error::other(
            "Expected a Netcatty bridge host and discovery file",
        )),
    };
    Some(match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("[netcatty-ssh-proxy] {error}");
            1
        }
    })
}
