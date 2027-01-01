//! Only the settings window may start sharing. Never route host control
//! through the viewer endpoint, plugin renderer, or a session window.
use super::*;
use tokio::sync::mpsc;

#[derive(Clone)]
pub(super) struct ManagerHandle {
    tx: mpsc::Sender<Value>,
    settings: Arc<Mutex<host_settings::Settings>>,
}

fn validate(command: &Value) -> Result<(), String> {
    let transfer = command["type"] == "transfer";
    if command.to_string().len() > if transfer { 384 * 1024 } else { 4096 } {
        return Err("共享请求过长".into());
    }
    match field(command, "type")? {
        "status" | "requestInputAccess" | "stopSharing" | "disconnect" | "deny" => (),
        "listen"
            if command["restore"] == false
                && command.get("startAtLogin").is_none()
                && command.get("virtualScreen").is_none_or(Value::is_boolean)
                && command.get("shareWindows").is_none_or(Value::is_boolean)
                && command.get("displayId").is_none_or(|id| {
                    command["virtualScreen"] != true
                        && id.as_str().is_some_and(|token| token.len() == 36)
                })
                && !(command["virtualScreen"] == true && command["shareWindows"] == true)
                && command
                    .get("allowTrustedDevices")
                    .is_none_or(Value::is_boolean) =>
        {
            let port = command["port"]
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(0);
            endpoint(field(command, "address")?, port)?;
            if let Some(targets) = command.get("automaticAddresses") {
                let ips = targets.as_array().ok_or("共享网络列表无效")?;
                let mut seen = std::collections::HashSet::new();
                if ips.first() != Some(&command["address"])
                    || ips.len() > 32
                    || !command["networkGeneration"]
                        .as_str()
                        .is_some_and(|token| token.len() == 36)
                {
                    return Err("共享网络列表无效".into());
                }
                for ip in ips {
                    let (ip, _) = endpoint(ip.as_str().ok_or("共享地址无效")?, port)?;
                    if !ip.is_private() || !seen.insert(ip) {
                        return Err("共享地址无效".into());
                    }
                }
            }
        }
        "pause" if command["paused"].is_boolean() => (),
        "transfer" if command["action"].is_string() => (),
        "discovery" if command["enabled"].is_boolean() => (),
        "revoke" if command["peerId"].is_string() => (),
        "approve"
            if matches!(
                command["mode"].as_str(),
                Some("once" | "remember" | "unattended")
            ) && crate::native_bridge::valid_grant(&command["permissions"]) =>
        {
            ()
        }
        "restrict"
            if command["peerId"].is_string()
                && crate::native_bridge::valid_grant(&command["permissions"]) =>
        {
            ()
        }
        _ => return Err("当前 Mac 共享不支持此操作".into()),
    }
    Ok(())
}

// A swapped or older plugin must not silently ignore an explicit choice.
fn matches_display(command: &Value, snapshot: Option<&Value>) -> bool {
    let Some(snapshot) = snapshot else {
        return false;
    };
    if snapshot["listening"] != false {
        return false;
    }
    if command["virtualScreen"] == true {
        return command.get("displayId").is_none();
    }
    match (snapshot.get("displays"), command.get("displayId")) {
        (None, None) => true, // Main-only plugin.
        (Some(Value::Array(displays)), Some(id)) => {
            id.is_string() && displays.iter().any(|screen| screen["id"] == *id)
        }
        _ => false,
    }
}

fn matches_offer(command: &Value, offer: Option<&Value>) -> bool {
    offer.is_some_and(|request| {
        request["type"] == "approval"
            && request["peerId"].is_string()
            && request["peerId"] == command["peerId"]
            && request["code"].is_string()
            && request["code"] == command["code"]
            && (command["mode"] != "unattended"
                || (request["unattendedAvailable"] == true && request["known"] == false))
            && crate::native_bridge::within_grant(&command["permissions"], &request["permissions"])
    })
}

async fn serve(
    app: AppHandle,
    id: String,
    mut child: Child,
    mut rx: mpsc::Receiver<Value>,
    settings: Arc<Mutex<host_settings::Settings>>,
) {
    let emit = |event: &Value| {
        if let Some(window) = app.get_webview_window("settings") {
            let _ = window.emit("td-native-host", json!({"pluginId":id,"event":event}));
        }
    };
    let mut snapshot = None;
    let mut pending: Option<Value> = None;
    let mut requested_at = std::time::Instant::now();
    let mut menu_open = None;
    let mut sharing = None;
    loop {
        tokio::select! {
            biased;
            _ = child.cancel.cancelled() => break,
            packet = child.packets.recv() => {
                let Some(event) = packet.and_then(|p| p.value().ok()) else { break };
                if app.state::<AppLock>().require_unlocked().is_err() { break; }
                if event["type"] == "openSettings" {
                    // Only the local menu item requests focus. Unsolicited LAN
                    // requests must not steal the keyboard from another app.
                    if app.get_webview_window("settings").is_some() {
                        emit(&event);
                    }
                    // Also handle a just-created webview whose listener is not ready yet.
                    menu_open = Some(std::time::Instant::now());
                    let handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::settings_window(handle, true).await;
                    });
                    continue;
                }
                if event["type"] == "transfer" && !settings.lock().unwrap().sharing() {
                    continue;
                }
                let Ok(event) = settings.lock().unwrap().receive(&child,event) else { break };
                match event["type"].as_str() {
                    Some("state") => {
                        snapshot = Some(event.clone());
                        if event["connected"] != true { sharing = None; pending = None; }
                    }
                    Some("approval") if child.allows(&event["permissions"]) => {
                        requested_at = std::time::Instant::now();
                        pending = Some(event.clone());
                        // A single informational bounce keeps a background
                        // approval discoverable, without stealing focus.
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
                        }
                    }
                    Some("sharing") if child.allows(&event["permissions"]) => {
                        pending = None;
                        sharing = Some(event.clone());
                    }
                    Some("pause") => {
                        if let Some(s) = &mut sharing { s["paused"] = event["paused"].clone(); }
                    }
                    Some("transfer") => (),
                    Some("discovery") if child.supports("discovery") => {
                        if let Some(s) = &mut snapshot {
                            s["discovery"] = event["enabled"].clone();
                            s["discoveryId"] = event["discoveryId"].clone();
                        }
                    }
                    Some("error") => pending = None,
                    _ => break,
                }
                emit(&event);
            }
            msg = rx.recv() => {
                let Some(mut msg) = msg else {break};
                if app.state::<AppLock>().require_unlocked().is_err() { break; }
                if msg["type"] == "listen" && ["automaticAddresses", "networkGeneration"].iter().any(|&key|
                    msg.get(key) != snapshot.as_ref().and_then(|s| s.get(key))) {
                    emit(&json!({"type":"error","message":"网络已变化，请刷新后重新开启共享。"}));
                    continue;
                }
                if msg["type"] == "listen" && !matches_display(&msg, snapshot.as_ref()) {
                    emit(&json!({"type":"error","message":"屏幕列表已变化，请刷新后重新选择。"}));
                    continue;
                }
                if msg["type"] == "status" && menu_open.take().is_some_and(|t| t.elapsed().as_secs() < 10) {
                    emit(&json!({"type":"openSettings"}));
                }
                if msg["type"] == "status" && (pending.is_some() || sharing.is_some()) {
                    if let Some(offer) = &mut pending {
                        offer["remainingMs"] = json!(88_000_u64.saturating_sub(requested_at.elapsed().as_millis() as u64));
                    }
                    for e in [&snapshot,&pending,&sharing].into_iter().flatten() { emit(e); }
                    for e in settings.lock().unwrap().transfer_replay() {
                        if e["type"]!="sharing" { emit(&e); }
                    }
                    continue;
                }
                if msg["type"] == "transfer" {
                    if !settings.lock().unwrap().current(&msg) {
                        emit(&json!({"type":"error","message":"共享已变化，请重新选择要传输的文件。"}));
                        continue;
                    }
                    msg.as_object_mut().unwrap().remove("context");
                }
                if matches!(msg["type"].as_str(),Some("stopSharing"|"disconnect"|"revoke"|"restrict")) {
                    settings.lock().unwrap().reset();
                }
                if msg["type"] == "approve" && (!child.allows(&msg["permissions"])
                    || !matches_offer(&msg,pending.as_ref())) {
                    emit(&json!({"type":"error","message":"连接请求已变化，请重新核对设备和验证码。"}));
                    continue;
                }
                if matches!(msg["type"].as_str(),Some("approve"|"deny"|"stopSharing")) { pending = None; }
                if child.send(&msg).await.is_err() { break; }
            }
        }
    }
    // Retire this peer before the UI can refresh and publish a replacement.
    settings.lock().unwrap().reset();
    if !child.cancel.is_cancelled() {
        emit(
            &json!({"type":"error","code":"hostExited","message":"Mac 共享进程已退出。请点击「刷新状态」后重新开启共享。"}),
        );
    }
    rx.close();
    child.close_host().await;
}

#[tauri::command]
pub(crate) async fn native_host(
    window: WebviewWindow,
    plugin_id: String,
    command: Value,
) -> Result<(), String> {
    if window.label() != "settings" || plugin_id != "terndock.host" {
        return Err("请从设置管理被控端".into());
    }
    validate(&command)?;
    let app = window.app_handle();
    let plugins = app.state::<MacNativePlugins>();
    let _guard = plugins.mutation.lock().await;
    app.state::<AppLock>().require_unlocked()?;
    let plugin = plugins.installed(&plugin_id)?;
    if !plugin.enabled || !host_plugin(&plugin.manifest) {
        return Err("请先启用 TD Host".into());
    }
    let current = plugins.manager.lock().unwrap().clone();
    if command["type"] == "discovery"
        && !plugin.manifest["main"]["native"]["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|v| v == "discovery"))
    {
        return Err("请先启用支持设备发现的扩展".into());
    }
    let handle = match current.filter(|c| !c.tx.is_closed()) {
        Some(handle) => handle,
        None => {
            if command["type"] != "status" {
                return Err("请刷新共享状态再试".into());
            }
            let child = plugins.launch(app, &plugin, Operation::Manage).await?;
            let (tx, rx) = mpsc::channel(16);
            let settings = Arc::new(Mutex::new(host_settings::Settings::new()));
            let handle = ManagerHandle {
                tx,
                settings: settings.clone(),
            };
            *plugins.manager.lock().unwrap() = Some(handle.clone());
            tauri::async_runtime::spawn(serve(app.clone(), plugin_id, child, rx, settings));
            handle
        }
    };
    drop(_guard);
    if command["type"] == "transfer" {
        return host_settings::dispatch_checked(handle.settings, handle.tx, &window, &command)
            .await;
    }
    handle
        .tx
        .try_send(command)
        .map_err(|_| "共享进程正忙，请刷新后重试".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn macos_host_never_falls_back_after_a_screen_change() {
        let id = "22222222-2222-4222-8222-222222222222";
        let mut cmd = json!({"type":"listen","address":"192.168.1.1","port":45970,"restore":false,"displayId":id});
        let current = json!({"listening":false,"displays":[{"id":id}]});
        assert!(validate(&cmd).is_ok());
        assert!(matches_display(&cmd, Some(&current)));
        assert!(!matches_display(&cmd, None));
        assert!(!matches_display(&cmd, Some(&json!({"listening":false}))));
        assert!(!matches_display(
            &cmd,
            Some(&json!({"listening":false,"displays":[{"id":"new"}]}))
        ));
        cmd["virtualScreen"] = json!(true);
        assert!(validate(&cmd).is_err());
        cmd.as_object_mut().unwrap().remove("displayId");
        assert!(matches_display(&cmd, Some(&current)));
        cmd["virtualScreen"] = json!(false);
        assert!(!matches_display(&cmd, Some(&current)));
    }

    #[test]
    fn automatic_sharing_requires_distinct_local_interfaces_and_the_first_address() {
        let mut cmd = json!({"type":"listen","address":"192.168.1.1","port":45970,"restore":false});
        cmd["automaticAddresses"] = json!(["192.168.1.1", "192.168.2.2"]);
        assert!(validate(&cmd).is_err());
        cmd["networkGeneration"] = json!("11111111-1111-4111-8111-111111111111");
        assert!(validate(&cmd).is_ok());
        for bad in [
            json!([]),
            json!(["192.168.2.2"]),
            json!(["192.168.1.1", "192.168.1.1"]),
            json!(["192.168.1.1", "127.0.0.1"]),
            json!(["192.168.1.1", "0.0.0.0"]),
            json!(["192.168.1.1", "8.8.8.8"]),
            json!(null),
        ] {
            cmd["automaticAddresses"] = bad;
            assert!(validate(&cmd).is_err());
        }
    }

    #[test]
    fn only_reviewed_local_sharing_commands() {
        assert!(validate(
            &json!({"type":"listen","address":"192.168.1.1","port":45970,"restore":false})
        )
        .is_ok());
        for bad in [
            json!({"type":"listen","address":"0.0.0.0","port":45970,"restore":false}),
            json!({"type":"listen","address":"192.168.1.1","port":45970,"restore":true}),
            json!({"type":"listen","address":"192.168.1.1","port":45970,"restore":false,"virtualScreen":"true"}),
            json!({"type":"standby","enabled":true}),
            json!({"type":"approve","mode":"unattended"}),
        ] {
            assert!(validate(&bad).is_err());
        }
        let grant = json!({"input":false,"assistant":false,"sound":false,"gamepad":false});
        let offer = json!({"type":"approval","code":"123456","peerId":"peer","permissions":grant});
        let mut command = json!({"type":"approve","mode":"once","code":"123456","peerId":"peer","permissions":grant});
        assert!(matches_offer(&command, Some(&offer)));
        assert!(!matches_offer(&command, None));
        command["mode"] = json!("unattended");
        assert!(!matches_offer(&command, Some(&offer)));
        command["mode"] = json!("once");
        command["permissions"]["input"] = json!(true);
        assert!(!matches_offer(&command, Some(&offer)));
        command["permissions"] = grant;
        command["code"] = json!("654321");
        assert!(!matches_offer(&command, Some(&offer)));
    }
}
