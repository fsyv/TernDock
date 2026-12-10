use std::future::Future;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngExt;
use regex::Regex;
use serde_json::Value;
use tokio::{io::AsyncReadExt, process::Command, sync::mpsc, time::timeout};

use super::Environment;

pub(super) struct Options<'a> {
    pub(super) prefix: &'static str,
    pub(super) user: &'static str,
    pub(super) config: &'a str,
    pub(super) startup: Duration,
    pub(super) reports_password: bool,
    pub(super) conversation: bool,
}

pub(super) struct Server {
    client: reqwest::Client,
    port: u16,
    user: &'static str,
    password: String,
}

impl Server {
    pub(super) async fn get(
        &self,
        path: &str,
        accept: &str,
    ) -> Result<reqwest::Response, reqwest::Error> {
        self.send(reqwest::Method::GET, path, accept, None, None)
            .await?
            .error_for_status()
    }

    pub(super) async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        accept: &str,
        directory: Option<&Path>,
        body: Option<&Value>,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut url = url::Url::parse(&format!("http://127.0.0.1:{}/", self.port))
            .expect("valid CLI loopback URL");
        url.set_path(path);
        if let Some(directory) = directory {
            url.query_pairs_mut()
                .append_pair("directory", &directory.to_string_lossy());
        }
        let mut request = self
            .client
            .request(method, url)
            .basic_auth(self.user, Some(&self.password))
            .header(reqwest::header::ACCEPT, accept);
        if let Some(body) = body {
            request = request.json(body);
        }
        request.send().await
    }
}

pub(super) async fn read_json(mut response: reqwest::Response) -> Result<Value, String> {
    let mut contents = Vec::new();
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(|_| "Could not read the AI CLI response")?
    {
        if contents.len().saturating_add(bytes.len()) > 4 * 1024 * 1024 {
            return Err("AI CLI response is too large".into());
        }
        contents.extend_from_slice(&bytes);
    }
    if contents.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&contents).map_err(|_| "The AI CLI returned invalid JSON".into())
}

pub(super) async fn with_server<T, F>(
    env: &Environment,
    binary: &Path,
    options: Options<'_>,
    run: impl FnOnce(Server) -> F,
) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "Could not reserve a loopback port for the model catalog")?;
    let port = listener
        .local_addr()
        .map_err(|_| "Could not read the model catalog loopback address")?
        .port();
    let password = URL_SAFE_NO_PAD.encode(rand::rng().random::<[u8; 32]>());
    let mut command = Command::new(binary);
    command
        .args(["serve", "--hostname=127.0.0.1", &format!("--port={port}")])
        .env_clear()
        .envs(env.values())
        .env(format!("{}_CONFIG_CONTENT", options.prefix), options.config)
        .env(format!("{}_SERVER_USERNAME", options.prefix), options.user)
        .env(format!("{}_SERVER_PASSWORD", options.prefix), &password)
        .env_remove(format!("{}_PERMISSION", options.prefix))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000);
    if options.conversation {
        command
            .env(format!("{}_DISABLE_PROJECT_CONFIG", options.prefix), "true")
            .env(
                format!("{}_DISABLE_DEFAULT_PLUGINS", options.prefix),
                "true",
            );
    }
    drop(listener);
    let mut process = command
        .spawn()
        .map_err(|_| "Could not launch the model catalog CLI")?;
    let handle = process
        .raw_handle()
        .ok_or("The model catalog CLI closed during launch")?;
    let _job = netcatty_windows_webview::processes::ProcessJob::attach(handle as isize)
        .map_err(|_| "Could not manage the model catalog CLI process")?;
    let stdout = process
        .stdout
        .take()
        .ok_or("Could not read model catalog CLI output")?;
    let stderr = process
        .stderr
        .take()
        .ok_or("Could not read model catalog CLI output")?;
    let (sender, receiver) = mpsc::channel(8);
    let logs = async {
        tokio::join!(
            monitor(stdout, port, sender.clone(), options.reports_password),
            monitor(stderr, port, sender, options.reports_password)
        )
    };
    let catalog = async {
        let password = timeout(options.startup, ready(receiver, options.reports_password))
            .await
            .map_err(|_| "The model catalog CLI did not become ready")??
            .unwrap_or(password);
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "Could not initialize the model catalog client")?;
        run(Server {
            client,
            port,
            user: options.user,
            password,
        })
        .await
    };
    tokio::select! {
        result = catalog => result,
        _ = logs => Err("The AI CLI stopped during the request".into()),
    }
}

enum Notice {
    Listening,
    Password(String),
}

async fn ready(
    mut receiver: mpsc::Receiver<Notice>,
    reports_password: bool,
) -> Result<Option<String>, String> {
    let mut password = None;
    while let Some(notice) = receiver.recv().await {
        match notice {
            Notice::Password(value) => password = Some(value),
            Notice::Listening => {
                if reports_password && password.is_none() {
                    let wait = async {
                        while let Some(notice) = receiver.recv().await {
                            if let Notice::Password(value) = notice {
                                return Some(value);
                            }
                        }
                        None
                    };
                    password = timeout(Duration::from_millis(400), wait)
                        .await
                        .ok()
                        .flatten();
                }
                return Ok(password);
            }
        }
    }
    Err("The model catalog CLI stopped before it was ready".into())
}

async fn monitor(
    mut stream: impl tokio::io::AsyncRead + Unpin,
    port: u16,
    notices: mpsc::Sender<Notice>,
    reports_password: bool,
) {
    let mut buffer = [0; 4096];
    let mut line = Vec::new();
    while let Ok(size) = stream.read(&mut buffer).await {
        if size == 0 {
            return;
        }
        for byte in &buffer[..size] {
            if *byte != b'\n' {
                if line.len() < 8192 {
                    line.push(*byte)
                }
                continue;
            }
            let decoded = String::from_utf8_lossy(&line);
            let line_text = without_color(&decoded);
            let value = line_text.trim();
            if valid_banner(value, port) {
                let _ = notices.try_send(Notice::Listening);
            } else if reports_password
                && let Some(password) = value
                    .strip_prefix("server password")
                    .and_then(|tail| tail.trim_start_matches(':').split_whitespace().next())
            {
                let _ = notices.try_send(Notice::Password(password.to_owned()));
            }
            line.clear();
        }
    }
}

fn valid_banner(line: &str, port: u16) -> bool {
    line.split_once("server listening on ")
        .and_then(|(_, value)| value.split_whitespace().next())
        .and_then(|address| url::Url::parse(address.trim_end_matches([')', ',', '.', ';'])).ok())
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

pub(super) fn without_color(value: &str) -> std::borrow::Cow<'_, str> {
    static ANSI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").expect("ANSI escape sequence"));
    ANSI.replace_all(value, "")
}
