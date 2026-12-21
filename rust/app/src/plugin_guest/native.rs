//! First-party desktop extensions. The renderer can only request a signed,
//! installed entry. It never supplies a program path, arguments or process env.
use super::{
    AppHandle, AppLock, Emitter, InstalledPlugin, Manager, Plugins, Value, extensions::validate,
    field, json,
};
use std::{
    collections::HashMap,
    fs,
    net::Ipv4Addr,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
pub(crate) mod integrated;
pub(crate) mod lan;
use integrated::HostControl;
pub(crate) use integrated::open;

#[derive(Default, Clone)]
pub(super) struct Native {
    state: Arc<Mutex<State>>,
}
#[derive(Default)]
struct State {
    hosts: HashMap<String, HostControl>,
    processes: HashMap<Uuid, NativeProcess>,
    errors: HashMap<String, String>,
    retries: HashMap<String, integrated::Recovery>,
}

struct NativeProcess {
    owner: String,
    token: CancellationToken,
    pid: u32,
    endpoint: Option<(String, u16)>,
}

pub(super) fn replacing_host(old: &InstalledPlugin, next: &InstalledPlugin) -> bool {
    old.id == next.id && [old, next].iter().all(|p| {
        let entry = &p.manifest["main"]["native"];
        entry["api"] == 2 && entry["kind"] == "host" && entry["platform"] == "windows-x86_64"
    })
}

fn offers_standby(entry: &Value) -> bool {
    entry["api"] == 2 && entry["kind"] == "host" && entry["platform"] == "windows-x86_64"
        && entry["capabilities"].as_array().is_some_and(|items| items.iter().any(|c| c == "standby"))
}

pub(super) fn verify_standby_removal(
    plugin: Option<&InstalledPlugin>, label: &str, expected: &Value,
) -> Result<(), String> {
    if label != "settings" || !plugin.is_some_and(|p| {
        p.enabled && p.id == "terndock.host" && offers_standby(&p.manifest["main"]["native"])
            && expected.as_str().is_some_and(|digest| !digest.is_empty() && digest == p.archive_sha256)
    }) {
        return Err("被控端状态或版本已变化，请重新打开设置并确认卸载选项。".into());
    }
    Ok(())
}

fn desktop_data_path(base: &std::path::Path, id: &str) -> Result<PathBuf, String> {
    use std::os::windows::fs::MetadataExt;
    if !crate::plugins::valid_plugin_id(id) {
        return Err("无效的桌面扩展标识".into());
    }
    let desktop = base.join("desktop");
    let dir = desktop.join(id);
    for parent in [&desktop, &dir] {
        match fs::symlink_metadata(parent) {
            Ok(meta) if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 =>
                return Err("桌面扩展目录不是本机普通目录，未访问其中的数据。".into()),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => (),
        }
    }
    Ok(dir)
}

impl State {
    fn existing(&self, owner: &str, endpoint: &Option<(String, u16)>) -> Option<u32> {
        let endpoint = endpoint.as_ref()?;
        self.processes
            .values()
            .find(|process| {
                process.owner == owner
                    && !process.token.is_cancelled()
                    && process.endpoint.as_ref() == Some(endpoint)
            })
            .map(|process| process.pid)
    }
}

fn address(value: &str) -> Result<String, String> {
    crate::native_bridge::desktop_address(value).map(|ip| ip.to_string())
}
impl Native {
    pub(super) fn close_settings(&self, label: &str, reason: super::OwnerExit) {
        for host in self
            .state
            .lock()
            .unwrap()
            .hosts
            .values()
            .filter(|h| h.label == label)
        {
            let _ = host.tx.try_send(json!({
                "type":"settingsClosed",
                "loading":matches!(reason, super::OwnerExit::PageLoad),
            }));
        }
    }
    pub fn stop(&self, id: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        state.retries.retain(|owner, _| id.is_some_and(|key| key != owner));
        state
            .hosts
            .retain(|owner, _| id.is_some_and(|key| key != owner));
        for process in state.processes.values() {
            if id.is_none_or(|id| process.owner == id) {
                process.token.cancel();
            }
        }
        if let Some(id) = id {
            state.errors.remove(id);
        }
    }
    pub async fn stop_and_wait(&self, id: &str) {
        self.stop(Some(id));
        // On Windows the executable and DLL stay locked until the child is
        // reaped. Do not race uninstall, a data reset or a version switch.
        let _ = timeout(Duration::from_secs(5), async {
            while self
                .state
                .lock()
                .unwrap()
                .processes
                .values()
                .any(|process| process.owner == id)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
    }
    pub fn status(&self, id: &str) -> Value {
        let state = self.state.lock().unwrap();
        let running = state
            .processes
            .values()
            .any(|p| p.owner == id && !p.token.is_cancelled());
        json!({"kind":"native","status":if running {"running"}else{"stopped"},"lastError":state.errors.get(id),"quarantinedAt":null})
    }
}
impl Plugins {
    fn desktop_restore_enabled(&self, id: &str) -> bool {
        let Ok(path) = self.native_path(id) else { return false };
        matches!(path.join("desktop-standby.disabled").try_exists(), Ok(false))
            && path.join("desktop-standby.json").is_file()
    }
    pub(super) async fn restore_desktops(&self, app: &AppHandle, plugins: &[InstalledPlugin]) {
        for plugin in plugins {
            let entry = &plugin.manifest["main"]["native"];
            if plugin.enabled
                && entry["api"] == 2
                && entry["kind"] == "host"
                && self.desktop_restore_enabled(&plugin.id)
                && let Err(error) = integrated::manage(
                    app.clone(),
                    self,
                    plugin.id.clone(),
                    json!({"type":"status"}),
                )
                .await
            {
                integrated::retry_listener(app.clone(), self, &plugin.id);
                let _ = app.emit(
                    "netcatty:plugins:status-error",
                    json!({"pluginId":plugin.id,"error":error}),
                );
            }
        }
    }
    pub(super) fn clear_desktop_standby(&self, id: &str) -> Result<(), String> {
        let dir = self.native_path(id)?;
        for name in ["desktop-standby.json", "local-discovery.json"] {
            let path = dir.join(name);
            let Err(e) = fs::remove_file(path) else { continue };
            if e.kind() == std::io::ErrorKind::NotFound { continue; }
            let marker = dir.join("desktop-standby.disabled");
            if let Err(block) = fs::File::create_new(marker).and_then(|f| f.sync_all())
                && block.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(format!("未能取消自动待命配置，请检查目录权限。{e} / {block}"));
            }
        }
        Ok(())
    }
    pub(super) fn ensure_native_stopped(&self, id: &str) -> Result<(), String> {
        if self.native.state.lock().unwrap().processes.values().any(|p| p.owner == id) {
            return Err("扩展进程仍在释放资源，未删除数据。请稍后重试。".into());
        }
        Ok(())
    }
    pub(super) fn clear_native(&self, id: &str) -> Result<(), String> {
        self.ensure_native_stopped(id)?;
        let dir = self.native_path(id)?;
        if dir.try_exists().map_err(|e| e.to_string())? {
            fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn native_path(&self, id: &str) -> Result<PathBuf, String> {
        desktop_data_path(&self.data, id)
    }
    pub(super) async fn native_action(
        &self,
        app: &AppHandle,
        req: &Value,
        label: &str,
    ) -> Result<Value, String> {
        if !matches!(label, "settings" | "main") {
            return Err("Unauthorized window".into());
        }
        let id = field(req, "pluginId")?;
        let plugin = self
            .store
            .get(id)?
            .filter(|p| p.manifest["main"]["native"].is_object())
            .ok_or("此主机需要的桌面扩展尚未安装。请前往「设置 → 插件 → 桌面扩展」导入签名包。")?;
        let op = field(req, "action")?;
        if op == "rollback" {
            let previous = field(req, "version")?;
            if !self.store.older_versions(id)?.iter().any(|v| v == previous) {
                return Err("该版本不可用".into());
            }
            let restored =
                self.store
                    .restore_active_version(id, &plugin.active_version, previous)?;
            self.native.stop_and_wait(id).await;
            if !replacing_host(&plugin, &restored) { self.clear_desktop_standby(id)?; }
            return Ok(self.installed(restored));
        }
        if op == "stop" {
            self.native.stop_and_wait(id).await;
            self.clear_desktop_standby(id)?;
            return Ok(self.installed(plugin));
        }
        if op == "enable" {
            if req["archiveSha256"] != plugin.archive_sha256 {
                return Err("扩展已更新，请重新检查权限".into());
            }
            if let Err(error) = self.run_native(app, &plugin, "probe", req).await {
                app.state::<AppLock>().require_unlocked()?;
                return Err(self.store.failed_native_enable(&plugin, error));
            }
            app.state::<AppLock>().require_unlocked()?;
            let enabled = self.store.set_enabled(id, true)?;
            self.restore_desktops(app, std::slice::from_ref(&enabled)).await;
            return Ok(self.installed(enabled));
        }
        if !plugin.enabled {
            return Err("此桌面扩展已停用。请前往「设置 → 插件 → 桌面扩展」重新启用。".into());
        }
        if !matches!(op, "connect" | "installer" | "probe") {
            return Err("此桌面扩展不支持该操作".into());
        }
        if plugin.manifest["main"]["native"]["api"] == 2 && op != "probe" {
            return Err("请从会话标签或扩展设置打开此功能".into());
        }
        self.run_native(app, &plugin, op, req).await?;
        Ok(self.installed(plugin))
    }
    async fn run_native(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        op: &str,
        req: &Value,
    ) -> Result<(), String> {
        let entry = &plugin.manifest["main"]["native"];
        let id = plugin.id.clone();
        let installer = op == "installer";
        if installer && entry["hostInstaller"] != true {
            return Err("此扩展没有被控端安装包".into());
        }
        let path = self.native_path(&id)?;
        let port = match req.get("port") {
            None | Some(Value::Null) => entry["defaultPort"].as_u64().ok_or("缺少端口")?,
            Some(v) => v
                .as_u64()
                .filter(|p| (1..=65535).contains(p))
                .ok_or("端口范围为 1–65535")?,
        };
        let target = if op == "connect" {
            address(field(req, "address")?)?
        } else {
            String::new()
        };
        let endpoint = (op == "connect").then(|| (target.clone(), port as u16));
        // The request handler serializes mutations. A second click, even through
        // another surface, should reveal the existing session, not start a second handshake.
        let existing = self.native.state.lock().unwrap().existing(&id, &endpoint);
        if let Some(_pid) = existing {
            #[cfg(windows)]
            netcatty_windows_webview::processes::focus_child_window(_pid);
            return Ok(());
        }
        let params = json!({"api":entry["api"],"operation":if op=="connect" {"connect"} else {"probe"},
            "address":target,
            "dataDir":path,"port":port,"capabilities":entry["capabilities"]});
        validate("NativeDesktopOpen", &params)?;
        let package = self.store.open_active(&id)?;
        if package.inspection.archive_sha256 != plugin.archive_sha256 {
            return Err("扩展已更新".into());
        }
        fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        let dir = tempfile::Builder::new()
            .prefix("td-")
            .tempdir_in(&path)
            .map_err(|e| e.to_string())?;
        let name = if installer {
            "host-setup.exe"
        } else {
            "client.exe"
        };
        let assets: &[&str] = if op == "probe" && offers_standby(entry) {
            &["client.exe", "broker.exe", "broker.ed25519"]
        } else if installer {
            &["host-setup.exe"]
        } else {
            &["client.exe", "turbojpeg.dll"]
        };
        for &asset in assets {
            if asset == "turbojpeg.dll" && !package.inspection.file_hashes.contains_key(asset) {
                continue;
            }
            fs::write(
                dir.path().join(asset),
                package.read_file(asset, 50 * 1024 * 1024)?,
            )
            .map_err(|e| e.to_string())?;
        }
        let mut command = Command::new(dir.path().join(name));
        command
            .current_dir(dir.path())
            .env_clear()
            .kill_on_drop(true)
            .stderr(Stdio::null());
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
            if let Some(v) = std::env::var_os(k) {
                command.env(k, v);
            }
        }
        if installer {
            command.stdin(Stdio::null()).stdout(Stdio::null());
        } else {
            command.stdin(Stdio::piped()).stdout(Stdio::piped());
        }
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let key = Uuid::new_v4();
        let token = CancellationToken::new();
        let mut child = app.state::<AppLock>().with_unlocked(|| {
            let mut state = self.native.state.lock().unwrap();
            if state
                .processes
                .values()
                .filter(|p| p.owner == id && !p.token.is_cancelled())
                .count()
                >= 8
            {
                return Err("请先关闭未使用的扩展窗口".into());
            }
            let child = command.spawn().map_err(|e| format!("无法启动扩展 · {e}"))?;
            let pid = child.id().ok_or("扩展进程已退出")?;
            state.processes.insert(
                key,
                NativeProcess {
                    owner: id.clone(),
                    token: token.clone(),
                    pid,
                    endpoint,
                },
            );
            state.errors.remove(&id);
            Ok(child)
        })?;
        if !installer {
            let handshake = async {
                let request =
                    json!({"jsonrpc":"2.0","id":1,"method":"native.open","params":params})
                        .to_string();
                let wire = format!("Content-Length: {}\r\n\r\n{}", request.len(), request);
                child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(wire.as_bytes())
                    .await
                    .map_err(|e| e.to_string())?;
                let out = child.stdout.as_mut().unwrap();
                let mut header = Vec::new();
                while header.len() < 64 && !header.ends_with(b"\r\n\r\n") {
                    header.push(out.read_u8().await.map_err(|e| e.to_string())?)
                }
                let len = std::str::from_utf8(&header)
                    .ok()
                    .and_then(|h| h.strip_prefix("Content-Length: "))
                    .and_then(|v| v.strip_suffix("\r\n\r\n"))
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|v| *v <= 4096)
                    .ok_or("扩展响应格式错误")?;
                let mut bytes = vec![0; len];
                out.read_exact(&mut bytes)
                    .await
                    .map_err(|e| e.to_string())?;
                let reply: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                if op == "probe" && offers_standby(entry) && reply["error"]["code"] == -32011 {
                    return Err("待命服务文件无法读取或发布者签名不匹配，请重新导入完整的 TD Host 扩展包。".into());
                }
                if reply["jsonrpc"] != "2.0" || reply["id"] != 1 || reply.get("error").is_some() {
                    return Err("扩展握手失败".to_string());
                }
                validate("NativeDesktopReady", &reply["result"])?;
                if reply["result"]["api"] != params["api"] {
                    return Err("扩展接口版本不匹配".into());
                }
                if op == "probe" && !child.wait().await.map_err(|e| e.to_string())?.success() {
                    return Err("扩展自检未通过".to_string());
                }
                Ok(())
            };
            let result = tokio::select! {
                _=token.cancelled()=>Err("扩展已停止".to_string()),
                r=timeout(Duration::from_secs(10),handshake)=>r.unwrap_or_else(|_|Err("扩展启动超时".into()))
            };
            if result.is_err() || op == "probe" {
                if result.is_err() {
                    let _ = child.kill().await;
                }
                let mut state = self.native.state.lock().unwrap();
                state.processes.remove(&key);
                if let Err(e) = &result {
                    state.errors.insert(id, e.clone());
                }
                return result;
            }
        }
        let app = app.clone();
        let native = self.native.clone();
        tauri::async_runtime::spawn(async move {
            // The open pipe is the client's lifetime lease. Child::wait()
            // closes stdin on its first poll unless ownership is taken here.
            let lease = child.stdin.take();
            let failed = tokio::select! {
                _=token.cancelled()=>{
                    drop(lease);
                    if timeout(Duration::from_secs(1),child.wait()).await.is_err(){
                        let _=child.kill().await;
                    }
                    false
                },
                r=child.wait()=>!r.is_ok_and(|s|s.success()) && !token.is_cancelled()
            };
            drop(child);
            drop(dir);
            {
                let mut state = native.state.lock().unwrap();
                state.processes.remove(&key);
                if failed {
                    state
                        .errors
                        .insert(id, "扩展意外退出，请重试或切换版本".into());
                }
            }
            let _ = app.emit("netcatty:plugins:contributions-changed", json!({}));
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_cleanup_cannot_target_a_parent_directory_or_a_file() {
        let data = tempfile::tempdir().unwrap();
        for bad in [r"..\terndock.host", "terndock.host/", "..", "host", "A:b.c"] {
            assert!(desktop_data_path(data.path(), bad).is_err());
        }
        let path = desktop_data_path(data.path(), "terndock.host").unwrap();
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, b"keep").unwrap();
        assert!(desktop_data_path(data.path(), "terndock.host").is_err());
        assert_eq!(fs::read(path).unwrap(), b"keep");
    }
    #[test]
    fn removal_must_match_the_package_reviewed_in_local_settings() {
        let mut plugin = InstalledPlugin {
            id: "terndock.host".into(), source: Default::default(), enabled: true,
            active_version: "1".into(), installed_at: 0, updated_at: 0,
            manifest: json!({"main":{"native":{"api":2,"kind":"host",
                "platform":"windows-x86_64","capabilities":["standby"]}}}),
            archive_sha256: "b".repeat(64), package_relative_path: String::new(), runtime: Default::default(),
        };
        let digest = json!(plugin.archive_sha256);
        assert!(verify_standby_removal(Some(&plugin), "settings", &digest).is_ok());
        assert!(verify_standby_removal(Some(&plugin), "main", &digest).is_err());
        assert!(verify_standby_removal(Some(&plugin), "settings", &json!("old")).is_err());
        plugin.enabled = false;
        assert!(verify_standby_removal(Some(&plugin), "settings", &digest).is_err());
        plugin.enabled = true;
        plugin.manifest["main"]["native"]["capabilities"] = json!([]);
        assert!(verify_standby_removal(Some(&plugin), "settings", &digest).is_err());
    }
    #[test]
    fn duplicate_launch_reuses_only_the_same_live_endpoint() {
        let mut state = State::default();
        let token = CancellationToken::new();
        let endpoint = Some(("192.168.1.10".to_string(), 1234));
        state.processes.insert(
            Uuid::new_v4(),
            NativeProcess {
                owner: "test.viewer".into(),
                pid: 42,
                endpoint: endpoint.clone(),
                token: token.clone(),
            },
        );
        assert_eq!(state.existing("test.viewer", &endpoint), Some(42));
        assert_eq!(state.existing("test.viewer", &None), None);
        assert_eq!(
            state.existing("test.viewer", &Some(("192.168.1.10".into(), 1200))),
            None
        );
        assert_eq!(state.existing("other.viewer", &endpoint), None);
        token.cancel();
        assert_eq!(state.existing("test.viewer", &endpoint), None);
    }
    #[test]
    fn strict_address() {
        for valid in ["127.0.0.1", "192.168.2.42", "172.16.5.6", "10.1.1.1"] {
            assert!(address(valid).is_ok());
        }
        for bad in [
            "::",
            "0.0.0.0",
            "host.local",
            "192.168.0.1 --script",
            "169.254.12.34",
            "8.8.8.8",
            "224.0.0.1",
        ] {
            assert!(address(bad).is_err());
        }
    }
}
