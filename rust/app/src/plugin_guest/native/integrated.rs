//! One headless adapter per viewer or local host. TD owns command lines,
//! session windows and storage.
use super::*;
use crate::native_bridge::Child;
use tauri::EventTarget;
use tokio::sync::mpsc;
type Sender = mpsc::Sender<Value>;
mod settings;
pub(crate) mod consent;

// Windows associates firewall decisions with the full program path. Keep a
// stable, per-plugin path for the listener only. Every launch still extracts
// a newly verified package into an empty, exclusively created directory.
const HOST_RUNTIME: &str = "host-runtime";
const HOST_EXE: &str = "TD-Host.exe";

fn runtime_directory(data: &std::path::Path, host: bool) -> Result<tempfile::TempDir, String> {
    let mut builder = tempfile::Builder::new();
    if !host {
        return builder
            .prefix("td-")
            .tempdir_in(data)
            .map_err(|e| e.to_string());
    }
    builder.prefix(HOST_RUNTIME).rand_bytes(0);
    match builder.tempdir_in(data) {
        Ok(dir) => return Ok(dir),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(err) => return Err(err.to_string()),
    }
    // A crash may leave a partial extraction. Never reuse its binaries or
    // recurse into an unknown folder. A running process locks its executable.
    use std::os::windows::fs::MetadataExt;
    let stale = data.join(HOST_RUNTIME);
    let msg = "无法安全清理被控端的旧运行目录，请检查目录内容与访问权限。";
    let meta = fs::symlink_metadata(&stale).map_err(|_| msg)?;
    const REPARSE_POINT: u32 = 0x400;
    if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(msg.into());
    }
    let mut previous = Vec::new();
    let mut has_cache = false;
    for entry in fs::read_dir(&stale).map_err(|_| msg)? {
        let entry = entry.map_err(|_| msg)?;
        let meta = entry.metadata().map_err(|_| msg)?;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(msg.into());
        }
        // GPU drivers can create their own subdirectories in the working
        // directory. Never traverse or load them, even after a crash.
        if meta.is_dir() {
            has_cache = true;
            continue;
        }
        if !meta.is_file() || !matches!(
            entry.file_name().to_str(),
            Some(HOST_EXE | "broker.exe" | "broker.ed25519" | "previous.ed25519")
        ) {
            return Err(msg.into());
        }
        previous.push(entry.path());
    }
    previous.sort_by_key(|path| !path.ends_with(HOST_EXE));
    for path in previous {
        fs::remove_file(path).map_err(|_| "旧版被控端或其文件仍在使用中，请关闭后刷新。")?;
    }
    if has_cache {
        // Preserve the whole remainder under the same plugin data root.
        // Nothing from this directory enters the fresh executable directory.
        let saved = data.join(format!("host-runtime-old-{}", Uuid::new_v4()));
        fs::rename(&stale, saved).map_err(|_| msg)?;
    } else {
        fs::remove_dir(&stale).map_err(|_| msg)?;
    }
    builder.tempdir_in(data).map_err(|_| msg.into())
}

pub(super) struct HostControl {
    pub(super) label: String,
    pub(super) tx: Sender,
    recovery: RestartGate,
    settings: Arc<Mutex<settings::Settings>>,
    consent: consent::Slot,
}

impl HostControl {
    pub(super) fn sharing(&self) -> bool {
        self.settings.try_lock().map_or(true, |settings| settings.sharing())
    }
}

// All changes happen under native.state, including the enqueue of the command.
// A resume receipt must refer to this pause, not a previous command still in
// the adapter pipe. Pausing a one-time listener cannot opt it into recovery.
enum RestartGate {
    Off,
    Armed,
    Paused(Option<String>),
}

impl RestartGate {
    fn from_binding(restore: bool) -> Self {
        if restore { Self::Armed } else { Self::Off }
    }

    fn command(&mut self, command: &mut Value) {
        match command["type"].as_str() {
            Some("stopSharing" | "standby" | "revoke" | "restrict" | "deviceAccess" | "accessPolicy" | "disconnect") => *self = Self::Off,
            Some("pause") => {
                command.as_object_mut().unwrap().remove("resumeTicket");
                if command["paused"] == true && !matches!(self, Self::Off) {
                    *self = Self::Paused(None);
                } else if command["paused"] == false && let Self::Paused(expected) = self {
                    let ticket = Uuid::new_v4().to_string();
                    command["resumeTicket"] = json!(ticket);
                    *expected = Some(ticket);
                }
            }
            _ => {}
        }
    }

    fn acknowledge(&mut self, event: &Value, persisted: bool) {
        if let Self::Paused(Some(ticket)) = self
            && event["paused"] == false && event["resumeTicket"].as_str() == Some(ticket.as_str())
        {
            *self = Self::from_binding(persisted);
        }
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    ticket: Uuid,
    attempts: u8,
    last: Option<std::time::Instant>,
}

impl Recovery {
    fn schedule(&mut self) -> Option<(Uuid, Duration)> {
        if self.last.is_some_and(|at| at.elapsed() > Duration::from_secs(120)) {
            self.attempts = 0;
        }
        let seconds = *[1, 2, 5, 10, 30].get(self.attempts as usize)?;
        self.attempts += 1;
        self.ticket = Uuid::new_v4();
        self.last = Some(std::time::Instant::now());
        Some((self.ticket, Duration::from_secs(seconds)))
    }
}

/// Restore only the signed, enabled package's own opted-in binding. An
/// explicit stop, lock, version change, or shutdown invalidates its ticket.
pub(super) fn retry_listener(app: AppHandle, plugins: &Plugins, id: &str) {
    if !plugins.desktop_restore_enabled(id) { return; }
    let plan = plugins.native.state.lock().unwrap().retries.entry(id.to_owned())
        .or_default().schedule();
    let Some((ticket, delay)) = plan else { return };
    let id = id.to_owned();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        let Some(plugins) = app.try_state::<Plugins>() else { return };
        let _mutation = plugins.mutation.lock().await;
        {
            let state = plugins.native.state.lock().unwrap();
            if state.retries.get(&id).is_none_or(|r| r.ticket != ticket)
                || state.hosts.get(&id).is_some_and(|h| !h.tx.is_closed()) { return; }
        }
        let ready = plugins.started.load(std::sync::atomic::Ordering::Acquire)
            && plugins.renderer_attached.load(std::sync::atomic::Ordering::Acquire);
        let background = id == super::TD_HOST
            && plugins.host_background.load(std::sync::atomic::Ordering::Acquire);
        if !(ready || background)
            || !plugins.desktop_restore_enabled(&id)
            || app.state::<AppLock>().require_unlocked().is_err()
            || !plugins.store.get(&id).ok().flatten().is_some_and(|p| {
                p.enabled && p.manifest["main"]["native"]["kind"] == "host"
            }) { return; }
        if manage(app.clone(), &plugins, id.clone(), json!({"type":"status"})).await.is_err() {
            retry_listener(app.clone(), &plugins, &id);
        }
    });
}

/// Only an explicit Settings command followed by an acknowledged listener
/// can opt into login startup. Status replay and plugin events cannot do so.
#[derive(Default)]
struct LoginRequest {
    pending: bool,
    restoring: bool,
}

impl LoginRequest {
    fn command(&mut self, msg: &mut Value) {
        let requested = msg.as_object_mut().and_then(|obj| obj.remove("startAtLogin"));
        match msg["type"].as_str().unwrap_or_default() {
            "listen" => {
                self.pending = msg["restore"] == true && requested == Some(Value::Bool(true));
            }
            "stopSharing" | "standby" => self.pending = false,
            _ => {}
        }
    }

    fn acknowledge(&mut self, event: &Value, bound: bool) -> Option<bool> {
        if event["type"] == "error" { self.pending = false; }
        if event["type"] != "state" { return None; }
        let was_restoring = self.restoring;
        self.restoring = event["restore"] == true;
        if self.pending && event["listening"] == true {
            self.pending = false;
            if bound && self.restoring && event["standby"] == "available"
                && event["standbyOwned"] == true {
                return Some(true);
            }
        }
        // Only an acknowledged stop removes the entry. Cancelling the
        // Windows service prompt may restore the previous listener.
        (was_restoring && !self.restoring && !bound).then_some(false)
    }
}

// The initial state can arrive after both "listen" and "settingsClosed".
// An idle snapshot from before that command must not terminate the process.
#[derive(Default)]
struct HostLifetime {
    closed: bool,
    initial: bool,
    pending_listen: bool,
    listening: bool,
}

impl HostLifetime {
    fn command(&mut self, kind: &str) {
        self.closed = kind == "settingsClosed";
        self.pending_listen |= kind == "listen";
    }

    fn snapshot(&mut self, event: &Value) {
        self.listening = event["listening"] == true || event["restorePending"] == true;
        if self.initial || self.listening {
            self.pending_listen = false;
        }
        self.initial = true;
    }

    fn should_exit(&self) -> bool {
        self.closed && self.initial && !self.pending_listen && !self.listening
    }
}

pub(crate) async fn open(
    app: &AppHandle,
    id: &str,
    address: &str,
    port: u16,
) -> Result<Child, String> {
    let plugins = app.try_state::<Plugins>().ok_or("桌面扩展不可用")?;
    let _mutation = plugins.mutation.lock().await;
    plugins.launch_desktop(app, id, Some((address, port))).await
}

fn valid_restriction(last_state: Option<&Value>, request: &Value) -> bool {
    let Some(state) = last_state else { return false };
    let Some(peer) = request["peerId"].as_str().filter(|s| !s.is_empty()) else { return false };
    let confirm = request["requireConfirmation"] == true;
    if request.get("requireConfirmation").is_some() && !confirm { return false; }
    let next = &request["permissions"];
    state["devices"].as_array().is_some_and(|devices| devices.iter().any(|device| {
        let saved = &device["permissions"];
        device["peer_id"] == peer
            && crate::native_bridge::within_grant(next, saved)
            && if confirm { device["access"] == "unattended" }
               else { !crate::native_bridge::within_grant(saved, next) }
    }))
}

fn standby_removed(event: &Value) -> Result<bool, String> {
    if event["type"] != "state" || event["listening"] != false || event["connected"] != false
        || event["restore"] != false || event["restorePending"] == true
    {
        return Err("未能确认共享已停止，保留扩展与配对记录。".into());
    }
    match event["standby"].as_str() {
        Some("notInstalled") => Ok(true),
        Some("available" | "waitingForLogin" | "starting" | "stopped") => Ok(false),
        _ => Err("无法读取待命服务状态，保留扩展与配对记录。".into()),
    }
}

async fn standby_snapshot(app: &AppHandle, child: &mut Child) -> Result<bool, String> {
    loop {
        let packet = tokio::select! {
            biased;
            _ = child.cancel.cancelled() => return Err("被控端操作已取消".into()),
            packet = child.packets.recv() => packet.ok_or("被控端意外退出，未确认服务状态")?,
        };
        app.state::<AppLock>().require_unlocked()?;
        let event = packet.value()?;
        match event["type"].as_str() {
            Some("state") => return standby_removed(&event),
            Some("discovery" | "applications" | "micOutput") => continue,
            Some("error") => return Err(event["message"].as_str()
                .unwrap_or("待命服务移除失败").chars().take(500).collect()),
            _ => return Err("被控端状态已变化，请在设置中检查待命服务。".into()),
        }
    }
}

impl Plugins {
    // Called only under the package mutation lock after a local settings
    // confirmation bound to the enabled, signed package's exact digest.
    // Use the Host's existing UAC path and verify the resulting SCM state
    // before any private data or the package itself may be removed.
    pub(in crate::plugin_guest) async fn remove_standby_service(
        &self, app: &AppHandle, id: &str,
    ) -> Result<(), String> {
        if self.desktop_restore_enabled(id) {
            return Err("自动待命尚未停止，请先关闭共享。".into());
        }
        let mut child = self.launch_desktop(app, id, None).await?;
        let result = timeout(Duration::from_secs(120), async {
            if !child.supports("standby") { return Err("被控端不支持管理待命服务".into()); }
            if standby_snapshot(app, &mut child).await? { return Ok(()); }
            child.send(&json!({"type":"standby","enabled":false})).await?;
            if !standby_snapshot(app, &mut child).await? {
                return Err("服务仍在系统中，已保留扩展与配对记录。请刷新状态后重试。".into());
            }
            Ok(())
        }).await.unwrap_or_else(|_| Err("等待服务状态超时，已保留扩展。".to_owned()));
        child.close_host().await;
        drop(child);
        self.native.stop_and_wait(id).await;
        self.ensure_native_stopped(id)?;
        result
    }

    async fn launch_desktop(
        &self,
        app: &AppHandle,
        id: &str,
        endpoint: Option<(&str, u16)>,
    ) -> Result<Child, String> {
        app.state::<AppLock>().require_unlocked()?;
        let installed = self
            .store
            .get(id)?
            .filter(|p| p.enabled)
            .ok_or("扩展未启用，请检查设置")?;
        let entry = &installed.manifest["main"]["native"];
        let host = endpoint.is_none();
        let kind = if host { "host" } else { "desktop" };
        if entry["api"] != 2 || entry["kind"] != kind || entry["platform"] != "windows-x86_64" {
            return Err("此扩展不提供请求的功能".into());
        }
        let endpoint = match endpoint {
            Some((ip, port)) if port != 0 => Some((address(ip)?, port)),
            Some(_) => return Err("请输入正确的端口".into()),
            None => None,
        };
        {
            let state = self.native.state.lock().unwrap();
            if state.connected(id, &endpoint) {
                return Err("此桌面已有活动连接".into());
            }
            if state.processes.len() >= 8 {
                return Err("请先关闭未使用的扩展会话".into());
            }
        }
        let pack = self.store.open_active(id)?;
        if pack.inspection.archive_sha256 != installed.archive_sha256 {
            return Err("请重新检查扩展版本".into());
        }
        let data = self.native_path(id)?;
        if host {
            // A closing adapter holds the path through its cleanup callback.
            // Never replace an extraction while its old cleanup is pending.
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let in_use = self
                        .native
                        .state
                        .lock()
                        .unwrap()
                        .processes
                        .values()
                        .any(|p| p.owner == id && p.endpoint.is_none());
                    if !in_use {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .map_err(|_| "被控端仍在退出，请稍后重试")?;
        }
        fs::create_dir_all(&data).map_err(|e| e.to_string())?;
        let dir = runtime_directory(&data, host)?;
        let executable = if host { HOST_EXE } else { "client.exe" };
        let names: &[&str] = if host {
            &["client.exe", "broker.exe", "broker.ed25519"]
        } else {
            &["client.exe"]
        };
        for &name in names {
            use std::io::Write;
            let contents = pack.read_file(name, 50 * 1024 * 1024)?;
            let file = if name == "client.exe" {
                executable
            } else {
                name
            };
            fs::File::create_new(dir.path().join(file))
                .and_then(|mut f| f.write_all(&contents))
                .map_err(|e| e.to_string())?;
        }
        if host {
            use std::io::Write;
            let receipts=self.store.previous_broker_signatures(id);
            if !receipts.is_empty(){
                fs::File::create_new(dir.path().join("previous.ed25519"))
                    .and_then(|mut f|f.write_all(&receipts)).map_err(|e|e.to_string())?;
            }
        }
        let mut command = Command::new(dir.path().join(executable));
        command
            .current_dir(dir.path())
            .env_clear()
            .creation_flags(0x08000000);
        for k in [
            "SYSTEMROOT",
            "WINDIR",
            "TEMP",
            "TMP",
            "LOCALAPPDATA",
            "APPDATA",
            "USERPROFILE",
            "PROGRAMFILES",
            "COMPUTERNAME",
            "SystemDrive",
        ] {
            if let Some(value) = std::env::var_os(k) {
                command.env(k, value);
            }
        }
        let params = json!({"api":2,"operation":if host{"manage"}else{"connect"},
            "address":endpoint.as_ref().map_or("",|a|a.0.as_str()),"port":endpoint.as_ref().map_or_else(||entry["defaultPort"].as_u64().unwrap_or_default(),|a|a.1 as u64),
            "dataDir":data,"capabilities":entry["capabilities"]});
        validate("NativeDesktopOpen", &params)?;
        let token = CancellationToken::new();
        let mut child = Child::launch(command, params, dir, token.clone()).await?;
        let key = Uuid::new_v4();
        let native = self.native.clone();
        app.state::<AppLock>().with_unlocked(|| {
            let mut state = native.state.lock().unwrap();
            state.processes.insert(
                key,
                NativeProcess {
                    owner: id.to_owned(),
                    endpoint,
                    token,
                },
            );
            Ok(())
        })?;
        let owner = id.to_owned();
        child.cleanup = Some(Box::new(move || {
            let mut state = native.state.lock().unwrap();
            state.processes.remove(&key);
            if host && state.hosts.get(&owner).is_some_and(|c| c.tx.is_closed()) {
                state.hosts.remove(&owner);
            }
        }));
        Ok(child)
    }
}

#[tauri::command]
pub(crate) async fn native_host(
    window: tauri::WebviewWindow,
    plugin_id: String,
    command: Value,
) -> Result<(), String> {
    if window.label() != "settings" {
        return Err("请从设置管理被控端".into());
    }
    let action = field(&command, "type")?;
    if !matches!(
        action,
        "status"
            | "listen"
            | "stopSharing"
            | "standby"
            | "restrict"
            | "accessPolicy"
            | "deviceAccess"
            | "discovery"
            | "transfer"
            | "applications"
            | "power"
            | "micOutput"
            | "disconnect"
            | "pause"
            | "approve"
            | "deny"
            | "revoke"
    ) || command.to_string().len() > (if action == "transfer" { 384 * 1024 } else { 4096 })
    {
        return Err("未知的共享操作".into());
    }
    if matches!(action, "accessPolicy" | "deviceAccess") {
        if plugin_id != "terndock.host" || command["revision"].as_u64().is_none() {
            return Err("请从 TD Host 设置管理设备权限".into());
        }
        if action == "accessPolicy" && (!command["remember"].is_boolean()
            || !command["enabled"].is_boolean()
            || (command["enabled"] == true && command["password"].as_str().is_none_or(|s| s.len() > 128))
            || (command["enabled"] == false && !command["password"].is_null())) {
            return Err("请检查访问密码设置".into());
        }
        if action == "deviceAccess" && (!matches!(command["access"].as_str(), Some("confirm_each_time" | "unattended"))
            || !command["peerId"].is_string()) {
            return Err("无效的设备权限".into());
        }
    }
    if matches!(action, "approve" | "restrict" | "accessPolicy" | "deviceAccess") {
        validate("NativeDesktopGrant", &command["permissions"])?;
    }
    if matches!(action, "discovery" | "standby") && !command["enabled"].is_boolean()
        || action == "pause" && !command["paused"].is_boolean() {
        return Err("无效的开关状态".into());
    }
    let app = window.app_handle().clone();
    let plugins = app.try_state::<Plugins>().ok_or("扩展不可用")?;
    if matches!(action, "transfer" | "applications" | "micOutput" | "power") {
        return settings::dispatch(&plugins, &window, &plugin_id, &command).await;
    }
    // The settings view subscribes before requesting status. Startup and
    // recovery also request status but have no renderer to receive an offer.
    let command = if action == "status" { json!({"type":"status","settingsReady":true}) } else { command };
    let _mutation = plugins.mutation.lock().await;
    manage(app.clone(), &plugins, plugin_id, command).await
}
pub(super) async fn manage(
    app: AppHandle,
    plugins: &Plugins,
    plugin_id: String,
    command: Value,
) -> Result<(), String> {
    let action = field(&command, "type")?;
    app.state::<AppLock>().require_unlocked()?;
    {
        let mut state = plugins.native.state.lock().unwrap();
        let cancel_recovery = matches!(action, "stopSharing" | "standby" | "revoke" | "restrict" | "deviceAccess" | "accessPolicy");
        if cancel_recovery { state.retries.remove(&plugin_id); }
        if let Some(host) = state.hosts.get_mut(&plugin_id).filter(|h| !h.tx.is_closed()) {
            let permit = host.tx.try_reserve().map_err(|_| "共享设置正忙，请稍后重试".to_owned())?;
            let mut command = command;
            host.recovery.command(&mut command);
            permit.send(command);
            return Ok(());
        }
    }
    if action == "stopSharing" {
        if !plugins.store.get(&plugin_id)?.is_some_and(|p| p.manifest["main"]["native"]["kind"] == "host") {
            return Err("未找到被控端扩展".into());
        }
        return plugins.clear_desktop_standby(&app, &plugin_id);
    }
    if !matches!(action, "status" | "listen" | "standby") {
        return Err("当前没有可管理的共享".into());
    }
    let mut settings_ready = action == "status" && command["settingsReady"] == true;
    let mut child = plugins.launch_desktop(&app, &plugin_id, None).await?;
    let label = "settings".to_owned();
    let (tx, mut rx) = mpsc::channel(16);
    let settings = Arc::new(Mutex::new(settings::Settings::new()));
    let consent = consent::Slot::default();
    plugins.native.state.lock().unwrap().hosts.insert(
        plugin_id.clone(),
        HostControl {
            label: label.clone(),
            tx: tx.clone(),
            settings: settings.clone(),
            consent: consent.clone(),
            recovery: RestartGate::from_binding(plugins.desktop_restore_enabled(&plugin_id)),
        },
    );
    if action != "status" {
        tx.try_send(command).map_err(|e| e.to_string())?;
    }
    tauri::async_runtime::spawn(async move {
        let send = |event: Value| {
            app.emit_to(
                EventTarget::webview_window(&label),
                "td-native-host",
                json!({"pluginId":plugin_id,"event":event}),
            )
        };
        let cancel = child.cancel.clone();
        let mut lifetime = HostLifetime::default();
        let mut login = LoginRequest::default();
        let mut approving = false;
        let mut prompt: Option<consent::Prompt> = None;
        let mut last_state: Option<Value> = None;
        let mut unexpected_eof = false;
        loop {
            tokio::select! {
                biased;
                _=cancel.cancelled()=>break,
                response=async { (&mut prompt.as_mut().unwrap().response).await }, if prompt.is_some()=>{
                    prompt.take();
                    if app.state::<AppLock>().require_unlocked().is_err(){break}
                    let decision = response.ok().filter(|msg| msg["type"]=="approve"
                        && child.allows(&msg["permissions"])).unwrap_or_else(||json!({"type":"deny"}));
                    if child.send(&decision).await.is_err(){unexpected_eof=true;break}
                }
                command=rx.recv()=>{
                    let Some(mut msg)=command else{break};
                    if msg["type"]=="reviewReady" {
                        // Recheck in the same queue as withdrawals and settingsClosed.
                        // A newly created window subscribes first, then gets this offer
                        // from status replay instead of relying on an early event.
                        if settings_ready && app.state::<AppLock>().require_unlocked().is_ok()
                            && let Some(id)=msg["reviewId"].as_str()
                            && let Some(offer)=settings.lock().unwrap().pending_review(id) {
                            let _=send(offer);
                        }
                        continue
                    }
                    lifetime.command(msg["type"].as_str().unwrap_or_default());
                    if msg["type"]=="settingsClosed"{
                        settings.lock().unwrap().settings_closed(settings_ready, msg["loading"] == true);
                        settings_ready=false;
                        if approving{
                            approving=false;
                            if child.send(&json!({"type":"deny"})).await.is_err(){break}
                        }
                        if lifetime.should_exit(){return}
                        continue
                    }
                    if matches!(msg["type"].as_str(),Some("transfer" | "applications" | "micOutput" | "power")) {
                        if !settings.lock().unwrap().current(&msg) {
                            let _=send(json!({"type":"error","message":"设备或共享状态已变化，请重新操作"}));
                            continue;
                        }
                        msg.as_object_mut().unwrap().remove("context");
                    }
                    if matches!(msg["type"].as_str(),Some("stopSharing"|"disconnect"|"standby")) {
                        prompt.take();
                        approving=false;
                        settings.lock().unwrap().reset();
                    }
                    if msg["type"]=="discovery" && !child.supports("discovery") {
                        let _=send(json!({"type":"error","message":"当前扩展不支持设备发现"}));
                        continue
                    }
                    if matches!(msg["type"].as_str(),Some("deviceAccess" | "accessPolicy")) &&
                        (plugin_id != "terndock.host" || approving || prompt.is_some() || settings.lock().unwrap().sharing()
                        || !child.allows(&msg["permissions"]) || !msg["revision"].is_u64()
                        || last_state.as_ref().is_none_or(|state|state["accessPolicy"]["revision"] != msg["revision"])) {
                        let _=send(json!({"type":"error","message":"请在连接结束后刷新设备列表再修改权限。"}));
                        continue
                    }
                    if msg["type"]=="restrict" && (!child.allows(&msg["permissions"])
                        || !valid_restriction(last_state.as_ref(), &msg)) {
                        let _=send(json!({"type":"error","message":"权限或设备已变化，请刷新后重新选择。"}));
                        continue
                    }
                    if msg["type"]=="approve"||msg["type"]=="deny"{
                        if !approving{continue}
                        approving=false;
                        if msg["type"]=="approve" && !child.allows(&msg["permissions"]){break}
                    }
                    if msg["type"]=="status" && msg["settingsReady"]==true {
                        settings_ready=true;
                        msg=json!({"type":"status"});
                    }
                    // The handshake ignores status while the standalone
                    // confirmation is open. Never send the code to two views.
                    if msg["type"]=="status" && prompt.is_some() {
                        if let Some(state)=last_state.as_ref(){let _=send(state.clone());}
                        continue
                    }
                    // A live session replies to status with a sharing event only.
                    // Rehydrate its listener and device list, never a stale idle state.
                    if msg["type"]=="status" && let Some(state)=last_state.as_ref()
                        && state["connected"]==true {let _=send(state.clone());}
                    if msg["type"]=="status" {
                        let cached=settings.lock().unwrap().replay();
                        for event in cached {let _=send(event);}
                    }
                    if app.state::<AppLock>().require_unlocked().is_err(){break}
                    if plugin_id == super::TD_HOST { login.command(&mut msg); }
                    if child.send(&msg).await.is_err(){unexpected_eof=true;break}
                }
                packet=child.packets.recv()=>{
                    let Some(packet)=packet else{unexpected_eof=true;break};
                    let Ok(event)=packet.value()else{break};
                    if !matches!(event["type"].as_str(),Some("state"|"error"|"approval"|"sharing"|"pause"|"discovery"|"transfer"|"applications"|"micOutput"|"power")) ||
                       app.state::<AppLock>().require_unlocked().is_err(){break}
                    if event["type"]=="discovery"
                        && (!event["enabled"].is_boolean() || event["enabled"]==true && !child.supports("discovery")){break}
                    if matches!(event["type"].as_str(),Some("approval"|"sharing")) &&
                        !child.allows(&event["permissions"]){break}
                    // A progress notification may already be in the pipe
                    // when the user disconnects. Do not resurrect the offer
                    // or terminate the still-authorized listener.
                    if event["type"]=="power" && !settings.lock().unwrap().sharing() { continue; }
                    if event["type"]=="transfer" {
                        let current = settings.lock().unwrap();
                        if !current.sharing() || event["reviewRequested"] == true && !current.can_review(&event) {continue}
                    }
                    let Ok(mut event)=settings.lock().unwrap().receive(&child,event) else{break};
                    if plugin_id == super::TD_HOST && matches!(event["type"].as_str(), Some("state" | "error")) {
                        let bound = app.try_state::<Plugins>().is_some_and(|p| p.desktop_restore_enabled(&plugin_id));
                        if cancel.is_cancelled() { break; }
                        let update = login.acknowledge(&event, bound);
                        if event["type"] == "state" {
                            let identifier = &app.config().identifier;
                            let registered = crate::auto_launch::host_launch(identifier, update);
                            if let Err(ref error) = registered {
                                eprintln!("TD Host login preference unavailable: {error}");
                            }
                            event["startAtLogin"] = json!(registered.unwrap_or(false));
                        }
                    }
                    if event["type"]=="transfer" && event["reviewId"].is_string() {
                        // Restore the window before selecting a tab. Otherwise WebView
                        // focus restoration can reactivate the old sidebar selection.
                        let handle=app.clone();
                        let wake=tx.clone();
                        tauri::async_runtime::spawn(async move {
                            if crate::settings_window(handle,true).await.is_ok() {
                                let _=wake.send(json!({"type":"reviewReady","reviewId":event["reviewId"]})).await;
                            }
                        });
                        continue
                    }
                    if matches!(event["type"].as_str(),Some("state"|"error"|"sharing")) {
                        prompt.take();
                    }
                    if event["type"]=="state"{
                        lifetime.snapshot(&event);
                        if let Some(plugins)=app.try_state::<Plugins>() {
                            let mut state=plugins.native.state.lock().unwrap();
                            if let Some(host)=state.hosts.get_mut(&plugin_id).filter(|h| h.tx.same_channel(&tx)){
                                host.recovery=RestartGate::from_binding(lifetime.listening && event["restore"]==true);
                            }
                            state.errors.remove(&plugin_id);
                        }
                        approving=false;
                        last_state=Some(event.clone());
                        if lifetime.should_exit(){return}
                    } else if let Some(state)=last_state.as_mut(){
                        if event["type"]=="sharing"{
                            state["connected"]=json!(true);
                            state["paused"]=json!(event["paused"]==true);
                            if event["devices"].is_array(){state["devices"]=event["devices"].clone();}
                            if event["audit"].is_array(){state["audit"]=event["audit"].clone();}
                        } else if event["type"]=="pause"{
                            state["paused"]=event["paused"].clone();
                            if event["paused"]==false && event["resumeTicket"].is_string()
                                && let Some(plugins)=app.try_state::<Plugins>() {
                                let persisted=state["restore"]==true && state["listening"]==true && state["connected"]==true
                                    && plugins.desktop_restore_enabled(&plugin_id);
                                let mut native=plugins.native.state.lock().unwrap();
                                if let Some(host)=native.hosts.get_mut(&plugin_id).filter(|h| h.tx.same_channel(&tx)) {
                                    host.recovery.acknowledge(&event,persisted);
                                }
                            }
                        }
                    }
                    if let Some(payload)=event.as_object_mut() { payload.remove("resumeTicket"); }
                    if event["type"]=="approval"{
                        let window=app.get_webview_window(&label).filter(|w|settings_ready && consent::can_review_in_settings(w));
                        let Some(window)=window else{
                            prompt.take();
                            prompt=consent.open(&app,&event);
                            if prompt.is_none() && child.send(&json!({"type":"deny"})).await.is_err(){break}
                            continue
                        };
                        approving=true;
                        let _=window.request_user_attention(Some(tauri::UserAttentionType::Informational));
                    }
                    if app.get_webview_window(&label).is_some() {
                        let resumed = event["type"] == "pause" && event["paused"] == false;
                        let _ = send(event);
                        // Settings may have reopened while replay was suppressed by the pause.
                        if resumed {
                            let cached = settings.lock().unwrap().transfer_replay();
                            for receipt in cached { let _ = send(receipt); }
                        }
                    }
                }
            }
        }
        drop(prompt);
        if cancel.is_cancelled() {
            child.close_host().await;
        } else {
            let reason = "共享进程已结束，请在共享设置中确认当前状态";
            let _ = send(json!({"type":"error","message":reason}));
            if let Some(plugins)=app.try_state::<Plugins>() {
                let _mutation=tokio::select!{
                    _=cancel.cancelled()=>return,
                    lock=plugins.mutation.lock()=>lock
                };
                if cancel.is_cancelled() { return; }
                let opted_in = {
                    let mut state=plugins.native.state.lock().unwrap();
                    let Some(host)=state.hosts.get(&plugin_id).filter(|h|h.tx.same_channel(&tx)) else{return};
                    let enabled=matches!(host.recovery,RestartGate::Armed);
                    state.errors.insert(plugin_id.clone(),reason.into());
                    enabled
                };
                if opted_in && unexpected_eof && !approving {
                    retry_listener(app.clone(),&plugins,&plugin_id);
                }
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_login_requires_an_explicit_request_and_an_owned_binding() {
        let mut login = LoginRequest::default();
        let ready = json!({"type":"state","listening":true,"restore":true,"standby":"available","standbyOwned":true});
        assert_eq!(login.acknowledge(&ready, true), None);
        let mut request = json!({"type":"listen","restore":true,"startAtLogin":true});
        login.command(&mut request);
        assert!(request.get("startAtLogin").is_none());
        assert_eq!(login.acknowledge(&json!({"type":"state","listening":false}), true), None);
        assert_eq!(login.acknowledge(&ready, true), Some(true));
        assert_eq!(login.acknowledge(&ready, true), None);
        for fail in [json!({"type":"error"}),json!({"type":"state","listening":true,"restore":true,"standby":"available","standbyOwned":false})] {
            login.command(&mut json!({"type":"listen","restore":true,"startAtLogin":true}));
            assert_eq!(login.acknowledge(&fail, true), None);
            assert_eq!(login.acknowledge(&ready, true), None);
        }
        for mut cancel in [json!({"type":"stopSharing"}),json!({"type":"standby","enabled":false}),json!({"type":"listen","restore":false})] {
            login.command(&mut json!({"type":"listen","restore":true,"startAtLogin":true}));
            login.command(&mut cancel);
            assert_eq!(login.acknowledge(&ready, true), None);
        }
        let idle = json!({"type":"state","listening":false,"restore":false});
        assert_eq!(login.acknowledge(&idle, false), Some(false));
        assert_eq!(login.acknowledge(&idle, false), None);
    }

    fn resume(gate: &mut RestartGate) -> Value {
        let mut cmd = json!({"type":"pause","paused":false,"resumeTicket":"untrusted"});
        gate.command(&mut cmd);
        assert_ne!(cmd["resumeTicket"], "untrusted");
        cmd
    }

    #[test]
    fn only_the_latest_resume_of_an_opted_in_listener_can_restart_it() {
        let mut gate = RestartGate::from_binding(true);
        let mut pause = json!({"type":"pause","paused":true});
        gate.command(&mut pause);
        assert!(!matches!(gate, RestartGate::Armed));
        let earlier = resume(&mut gate);
        gate.command(&mut pause);
        let latest = resume(&mut gate);
        assert_ne!(earlier["resumeTicket"], latest["resumeTicket"]);
        gate.acknowledge(&earlier, true);
        gate.acknowledge(&json!({"type":"pause","paused":false}), true);
        assert!(!matches!(gate, RestartGate::Armed));
        gate.acknowledge(&latest, true);
        assert!(matches!(gate, RestartGate::Armed));

        gate.command(&mut pause);
        let receipt = resume(&mut gate);
        gate.acknowledge(&receipt, false);
        assert!(matches!(gate, RestartGate::Off));
        gate.acknowledge(&receipt, true);
        assert!(matches!(gate, RestartGate::Off));

        let mut once = RestartGate::from_binding(false);
        once.command(&mut pause);
        let receipt = resume(&mut once);
        assert!(receipt["resumeTicket"].is_null());
        once.acknowledge(&receipt, true);
        assert!(matches!(once, RestartGate::Off));
    }

    #[test]
    fn a_late_resume_never_overrides_stop_or_revocation() {
        for action in ["stopSharing", "disconnect", "standby", "restrict", "revoke"] {
            let mut gate = RestartGate::from_binding(true);
            gate.command(&mut json!({"type":"pause","paused":true}));
            let receipt = resume(&mut gate);
            gate.command(&mut json!({"type":action}));
            gate.acknowledge(&receipt, true);
            assert!(matches!(gate, RestartGate::Off), "{action}");
        }
    }

    #[test]
    fn no_removal_on_unknown_or_active_service_state() {
        let mut state = json!({"type":"state","listening":false,"connected":false,"restore":false,"standby":"available"});
        assert_eq!(standby_removed(&state), Ok(false));
        state["standby"] = json!(null);
        assert!(standby_removed(&state).is_err());
        state["standby"] = json!("notInstalled");
        assert_eq!(standby_removed(&state), Ok(true));
        for flag in ["listening", "connected", "restore", "restorePending"] {
            state[flag] = true.into();
            assert!(standby_removed(&state).is_err());
            state[flag] = false.into();
        }
    }

    #[test]
    fn unchanged_access_cannot_disconnect_a_desktop_and_restrictions_cannot_add_rights() {
        let view = json!({"input":false,"sound":false,"assistant":false,"gamepad":false});
        let mut state = json!({"devices":[{"peer_id":"test","permissions":view,"access":"confirm_each_time"}]});
        let mut command = json!({"type":"restrict","peerId":"test","permissions":view});
        assert!(!valid_restriction(Some(&state), &command));
        state["devices"][0]["permissions"]["sound"] = true.into();
        assert!(valid_restriction(Some(&state), &command));
        command["requireConfirmation"] = true.into();
        assert!(!valid_restriction(Some(&state), &command));
        state["devices"][0]["access"] = "unattended".into();
        state["devices"][0]["permissions"] = view.clone();
        assert!(valid_restriction(Some(&state), &command));
        command["permissions"]["input"] = true.into();
        assert!(!valid_restriction(Some(&state), &command));
        command["permissions"] = view;
        command["peerId"] = json!("other");
        assert!(!valid_restriction(Some(&state), &command));
    }

    #[test]
    fn retries_stop_after_repeated_failures_and_invalidate_old_tickets() {
        let mut recovery = Recovery::default();
        let first = recovery.schedule().unwrap();
        for _ in 0..4 {
            let later = recovery.schedule().unwrap();
            assert_ne!(first.0, later.0);
            assert!(first.1 < later.1);
        }
        assert!(recovery.schedule().is_none());
    }

    #[test]
    fn closing_settings_during_startup_waits_for_the_actual_listener_result() {
        let mut life = HostLifetime::default();
        life.command("listen");
        life.command("settingsClosed");
        assert!(!life.should_exit());
        life.snapshot(&json!({"listening":false}));
        assert!(!life.should_exit());
        life.snapshot(&json!({"listening":true}));
        assert!(!life.should_exit());
        life.snapshot(&json!({"listening":false}));
        assert!(life.should_exit());
        life.command("status");
        assert!(!life.should_exit());
        life.command("listen");
        life.command("settingsClosed");
        life.snapshot(&json!({"listening":false}));
        assert!(life.should_exit());

        let mut restoring = HostLifetime::default();
        restoring.command("settingsClosed");
        restoring.snapshot(&json!({"listening":false, "restorePending":true}));
        assert!(!restoring.should_exit());
        restoring.snapshot(&json!({"listening":false}));
        assert!(restoring.should_exit());
    }

    #[test]
    fn restarting_host_preserves_driver_cache_outside_the_fresh_runtime() {
        let data = tempfile::tempdir().unwrap();
        let runtime = runtime_directory(data.path(), true).unwrap().keep();
        let cache = std::path::Path::new("NVIDIA Corporation").join("cache");
        fs::create_dir_all(runtime.join(&cache)).unwrap();
        fs::write(runtime.join(&cache).join("untouched"), b"saved").unwrap();
        fs::write(runtime.join(HOST_EXE), b"old").unwrap();
        let fresh = runtime_directory(data.path(), true).unwrap();
        assert_eq!(fresh.path(), runtime);
        assert_eq!(fs::read_dir(&runtime).unwrap().count(), 0);
        let archived = fs::read_dir(data.path()).unwrap()
            .map(|item| item.unwrap().path()).find(|path| *path != runtime).unwrap();
        assert!(!archived.join(HOST_EXE).exists());
        assert_eq!(fs::read(archived.join(cache).join("untouched")).unwrap(), b"saved");
    }

    #[test]
    fn listeners_keep_the_program_path_but_never_trust_cached_bytes() {
        let data = tempfile::tempdir().unwrap();
        let first = runtime_directory(data.path(), true).unwrap();
        let runtime = first.keep(); // Simulate termination without a destructor.
        fs::write(runtime.join(HOST_EXE), b"partial").unwrap();
        let second = runtime_directory(data.path(), true).unwrap();
        assert_eq!(second.path(), runtime);
        assert!(!runtime.join(HOST_EXE).exists());
        let desktop = runtime_directory(data.path(), false).unwrap();
        assert_ne!(desktop.path(), runtime);
        let leftover = second.keep();
        fs::write(leftover.join("unexpected"), b"user data").unwrap();
        assert!(runtime_directory(data.path(), true).is_err());
        assert_eq!(fs::read(leftover.join("unexpected")).unwrap(), b"user data");
    }
}
