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

#[derive(Default, Clone)]
pub(super) struct Native {
    state: Arc<Mutex<State>>,
}
#[derive(Default)]
struct State {
    processes: HashMap<Uuid, NativeProcess>,
    errors: HashMap<String, String>,
}

struct NativeProcess {
    owner: String,
    token: CancellationToken,
    pid: u32,
    endpoint: Option<(String, u16)>,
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
    value
        .trim()
        .parse::<Ipv4Addr>()
        .ok()
        .filter(|ip| ip.is_private() || ip.is_loopback() || ip.is_link_local())
        .map(|ip| ip.to_string())
        .ok_or_else(|| "请输入局域网 IPv4 地址，例如 192.168.1.10".into())
}
impl Native {
    pub fn stop(&self, id: Option<&str>) {
        let mut state = self.state.lock().unwrap();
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
        let _ = timeout(Duration::from_secs(3), async {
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
    pub(super) fn clear_native(&self, id: &str) -> Result<(), String> {
        let dir = self.native_path(id);
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn native_path(&self, id: &str) -> PathBuf {
        self.data.join("desktop").join(id)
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
            .ok_or("扩展尚未安装")?;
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
            return Ok(self.installed(restored));
        }
        if op == "stop" {
            self.native.stop_and_wait(id).await;
            return Ok(self.installed(plugin));
        }
        if op == "enable" {
            if req["archiveSha256"] != plugin.archive_sha256 {
                return Err("扩展已更新，请重新检查权限".into());
            }
            self.run_native(app, &plugin, "probe", req).await?;
            app.state::<AppLock>().require_unlocked()?;
            return Ok(self.installed(self.store.set_enabled(id, true)?));
        }
        if !plugin.enabled || !matches!(op, "connect" | "installer" | "probe") {
            return Err("请先在扩展管理中启用此扩展".into());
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
        let path = self.native_path(&id);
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
        let params = json!({"api":1,"operation":if op=="connect" {"connect"} else {"probe"},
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
        for asset in [name, "turbojpeg.dll"] {
            if asset != name && (installer || !package.inspection.file_hashes.contains_key(asset)) {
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
        let mut child = {
            let mut state = self.native.state.lock().unwrap();
            app.state::<AppLock>().require_unlocked()?;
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
            child
        };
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
                if reply["jsonrpc"] != "2.0" || reply["id"] != 1 || reply.get("error").is_some() {
                    return Err("扩展握手失败".to_string());
                }
                validate("NativeDesktopReady", &reply["result"])?;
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
            "8.8.8.8",
            "224.0.0.1",
        ] {
            assert!(address(bad).is_err());
        }
    }
}
