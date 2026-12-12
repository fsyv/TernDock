//! Opt-in macOS debug probe. Only the separate smoke bundle can enter here.
use std::{sync::Once, time::Duration};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::{io::AsyncReadExt, sync::Notify, time::timeout};

use super::{discovery_path, external_mcp};

// Wait for React's startup reconciliation before changing native settings.
// A notification sent before the main window becomes visible is retained.
pub(super) static DISABLED: Notify = Notify::const_new();

pub(crate) fn start(window: WebviewWindow) {
    static START: Once = Once::new();
    START.call_once(|| {
        tauri::async_runtime::spawn(async move {
            let result = timeout(Duration::from_secs(45), probe(&window)).await;
            let stopped =
                external_mcp(window.clone(), "enabled".into(), json!({"enabled":false})).await;
            let removed = discovery_path(window.app_handle()).is_ok_and(|p| !p.exists());
            let passed = matches!(result, Ok(Ok(()))) && stopped["enabled"] == false && removed;
            if passed {
                eprintln!("TERNDOCK_MACOS_MCP_STOPPED");
            } else {
                eprintln!("TernDock MCP smoke failed: {result:?}");
            }
            window.app_handle().exit(if passed { 0 } else { 1 });
        });
    });
}

async fn probe(window: &WebviewWindow) -> Result<(), &'static str> {
    DISABLED.notified().await;
    let invoke =
        |operation: &str, input: Value| external_mcp(window.clone(), operation.into(), input);
    let initial = invoke("status", Value::Null).await;
    if initial["enabled"] != false || !initial["redaction"].is_object() {
        return Err("startup reconciliation");
    }
    let policy = invoke("permissionMode", json!({"mode":"observer"})).await;
    let config = invoke(
        "configure",
        json!({
            "mode":"temporary", "httpEnabled":false, "httpAllowCustomBind":false,
            "redaction":{"enabled":true,"redactPrivateIps":true,"cidrs":[],"patterns":[]}
        }),
    )
    .await;
    if policy["permissionMode"] != "observer" || config["ok"] != true {
        return Err("observer configuration");
    }
    let started = invoke("enabled", json!({"enabled":true})).await;
    if started["enabled"] != true || started["http"]["listening"] != false {
        return Err("loopback startup");
    }
    let path = discovery_path(window.app_handle()).map_err(|_| "discovery path")?;
    let original = std::fs::read(&path).map_err(|_| "discovery file")?;
    for mode in ["persistent", "temporary"] {
        let changed = invoke("configure", json!({"mode":mode})).await;
        if changed["mode"] != mode
            || changed["enabled"] != true
            || changed["port"] != started["port"]
            || std::fs::read(&path).map_err(|_| "discovery update")? != original
        {
            return Err("activation transition");
        }
    }
    window.minimize().map_err(|_| "minimize")?;
    while !window.is_minimized().map_err(|_| "window state")? {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("TERNDOCK_MACOS_MCP_READY");
    // The parent probes both real stdio launchers, then sends one byte.
    match tokio::io::stdin().read_u8().await {
        Ok(b'1') => Ok(()),
        _ => Err("client probes"),
    }
}
