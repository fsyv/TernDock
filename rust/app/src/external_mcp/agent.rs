use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, LazyLock},
};

use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tauri::{Manager, WebviewWindow};
use tokio_util::sync::CancellationToken;

use super::{
    catalog::Tool,
    mint_token,
    server::{Endpoint, Listener},
    write_file,
};
use crate::ai_capabilities::ScopedReads;

pub(super) static CATALOG: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../dist/rust-host/native-agent-mcp-catalog.json"
    ))
    .expect("valid generated scoped Agent MCP tool catalog")
});

pub(crate) const SERVER_NAME: &str = "netcatty-remote-hosts";

pub(crate) struct AgentMcp {
    _listener: Listener,
    _directory: tempfile::TempDir,
    cancel: CancellationToken,
    executable: PathBuf,
    discovery: PathBuf,
}

impl AgentMcp {
    pub(crate) async fn start(window: &WebviewWindow, chat: &str) -> Result<Self, String> {
        let reads = ScopedReads::bind(window, chat)?;
        let cancel = CancellationToken::new();
        let token = mint_token()?;
        let tools = Arc::new(Tools {
            reads,
            token,
            cancel: cancel.clone(),
        });
        let state = window
            .path()
            .app_local_data_dir()
            .map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&state).map_err(|error| error.to_string())?;
        let directory = tempfile::Builder::new()
            .prefix("agent-mcp-")
            .tempdir_in(state)
            .map_err(|error| error.to_string())?;
        let listener = Listener::bind(
            window.app_handle().clone(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Endpoint::Agent(tools.clone()),
        )
        .await?;
        let discovery = directory.path().join("discovery.json");
        let endpoint =
            json!({"host":"127.0.0.1","port":listener.address().port(),"token":tools.token});
        write_file(&discovery, endpoint.to_string().as_bytes())?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        Ok(Self {
            _listener: listener,
            _directory: directory,
            cancel,
            executable,
            discovery,
        })
    }

    pub(crate) fn stdio(&self) -> Value {
        json!({"command":self.executable,"args":["--external-mcp-stdio",self.discovery],"env":{}})
    }

    pub(crate) fn has_tool(name: &str) -> bool {
        CATALOG.iter().any(|tool| tool.info["name"] == name)
    }

    pub(crate) fn has_qualified_tool(name: &str) -> bool {
        name.strip_prefix("mcp__netcatty-remote-hosts__").is_some_and(Self::has_tool)
    }

    pub(crate) fn tool_names() -> impl Iterator<Item = &'static str> {
        CATALOG.iter().filter_map(|tool| tool.info["name"].as_str())
    }

    pub(crate) fn local_command(&self) -> Value {
        json!([self.executable, "--external-mcp-stdio", self.discovery])
    }
}

impl Drop for AgentMcp {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) struct Tools {
    reads: ScopedReads,
    token: String,
    cancel: CancellationToken,
}

impl Tools {
    pub(super) fn authorized(&self, token: &str) -> bool {
        bool::from(token.as_bytes().ct_eq(self.token.as_bytes()))
            && !self.cancel.is_cancelled()
            && self.reads.verify().is_ok()
    }

    pub(super) async fn call(&self, tool: &Tool, arguments: &Value) -> Result<Value, String> {
        let method = tool.global_rpc.as_deref().ok_or("Unknown scoped tool")?;
        let arguments = tool.parameters(arguments)?;
        self.reads.call(method, arguments).await
    }
}
