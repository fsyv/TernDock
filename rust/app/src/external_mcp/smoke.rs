//! Opt-in macOS debug probe. Only the separate smoke bundle can enter here.
use std::{sync::Once, time::Duration};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow, WebviewWindowBuilder, Wry};
use tokio::{io::AsyncReadExt, sync::Notify, time::timeout};

use super::{discovery_path, external_mcp};

// Automated runs must not inherit accounts, sessions or settings from an
// interactive test previously performed in the same debug bundle.
pub(crate) fn isolate_webview<'a>(
    app: &AppHandle,
    builder: WebviewWindowBuilder<'a, Wry, AppHandle>,
) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    if app.config().identifier != "app.terndock.smoke" {
        return builder;
    }
    match std::env::var("TERNDOCK_MACOS_SMOKE").as_deref() {
        Ok("1") => builder.incognito(true),
        Ok("mcp") => builder
            .incognito(true)
            .initialization_script(option_env!("TERNDOCK_MACOS_OBSERVER_INIT").unwrap_or_default()),
        _ => builder,
    }
}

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
    if initial["permissionMode"] != "observer" {
        return Err("renderer did not initialize the observer policy");
    }
    let config = invoke(
        "configure",
        json!({
            "mode":"temporary", "httpEnabled":false, "httpAllowCustomBind":false,
            "redaction":{"enabled":true,"redactPrivateIps":true,"cidrs":[],"patterns":[]}
        }),
    )
    .await;
    if config["permissionMode"] != "observer" || config["ok"] != true {
        return Err("observer configuration");
    }
    let started = invoke("enabled", json!({"enabled":true})).await;
    if started["enabled"] != true
        || started["http"]["listening"] != false
        || started["permissionMode"] != "observer"
    {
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
    check_minimized_input_clock(window).await?;
    eprintln!("TERNDOCK_MACOS_MCP_READY");
    // The parent probes both real stdio launchers, then sends one byte.
    match tokio::io::stdin().read_u8().await {
        Ok(b'1') => Ok(()),
        _ => Err("client probes"),
    }
}

// Exercise the real release bridge in the isolated, minimized debug window.
// No input, connection, or clipboard contents are needed. Avoid polling the
// renderer during the sample: doing so can wake an otherwise idle WebView.
async fn check_minimized_input_clock(window: &WebviewWindow) -> Result<(), &'static str> {
    window
        .eval(
            r#"void (async () => {
                const start = performance.now();
                for (let i = 0; i < 256; ++i) await window.netcatty.remoteDesktop.delayInput(5);
                window.__tdSmokePacingMs = Math.round(performance.now() - start);
            })().catch(() => { window.__tdSmokePacingMs = -1; })"#,
        )
        .map_err(|_| "start input timing")?;
    tokio::time::sleep(Duration::from_secs(6)).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    window
        .eval_with_callback("window.__tdSmokePacingMs ?? 0", move |value| {
            let _ = tx.try_send(value);
        })
        .map_err(|_| "read input timing")?;
    let raw = rx.recv().await.ok_or("missing input timing")?;
    let ms = serde_json::from_str::<u64>(&raw).map_err(|_| "invalid input timing")?;
    if !(1_200..=6_000).contains(&ms) || !window.is_minimized().map_err(|_| "window state")? {
        return Err("minimized input timing");
    }
    eprintln!("Minimized input clock: 256 native delays in {ms}ms");
    Ok(())
}
