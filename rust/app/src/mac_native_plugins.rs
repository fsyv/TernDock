//! macOS supports signed API 2 viewers and hosts. The package format,
//! immutable archive store and child transport are shared with Windows.
//! Host management is separate from outbound viewer connections.
#[cfg(target_os = "macos")]
pub(crate) mod host;
#[cfg(target_os = "macos")]
#[path = "plugin_guest/native/integrated/settings.rs"]
mod host_settings;
use crate::{
    app_lock::AppLock,
    native_bridge::Child,
    plugins::{
        package,
        store::{ExpectedPackage, InstallOptions, InstalledPlugin, PackageStore},
    },
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

// Use the same discovery protocol, activation checks and on-link restrictions
// as the Windows viewer, without bringing in the Windows plugin guest.
#[cfg(target_os = "macos")]
#[path = "plugin_guest/native/lan.rs"]
pub(crate) mod lan;

type Endpoint = (Ipv4Addr, u16);

fn endpoint(address: &str, port: u16) -> Result<Endpoint, String> {
    if port == 0 {
        return Err("请输入 1 到 65535 之间的有效端口。".into());
    }
    Ok((crate::native_bridge::desktop_address(address)?, port))
}

fn viewer(manifest: &Value) -> bool {
    let native = &manifest["main"]["native"];
    native["kind"] == "desktop"
        && native["api"] == 2
        && native["platform"] == format!("macos-{}", std::env::consts::ARCH)
}

fn host_plugin(manifest: &Value) -> bool {
    let entry = &manifest["main"]["native"];
    manifest["id"] == "terndock.host"
        && entry["kind"] == "host"
        && entry["api"] == 2
        && entry["platform"] == format!("macos-{}", std::env::consts::ARCH)
}

fn supported(manifest: &Value) -> bool {
    (viewer(manifest) && manifest["id"] != "terndock.host") || host_plugin(manifest)
}

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Probe,
    Connect(Endpoint),
    Manage,
}

impl Operation {
    fn allowed(self, manifest: &Value, enabled: bool) -> bool {
        match self {
            Self::Probe => supported(manifest),
            Self::Connect(_) => enabled && supported(manifest) && viewer(manifest),
            Self::Manage => enabled && host_plugin(manifest),
        }
    }
}

// Each desktop package targets the running TD process architecture. Reject
// mismatched payloads before replacing a working plugin or stopping sessions.
fn check_executable(bytes: &[u8]) -> Result<(), String> {
    let cpu: u32 = match std::env::consts::ARCH {
        "aarch64" => 0x0100_000c,
        "x86_64" => 0x0100_0007,
        _ => return Err("此 Mac 不支持该桌面扩展".into()),
    };
    if bytes.len() < 32
        || bytes[..4] != 0xfeed_facfu32.to_le_bytes() // MH_MAGIC_64
        || bytes[4..8] != cpu.to_le_bytes()
        || bytes[12..16] != 2u32.to_le_bytes()
    // MH_EXECUTE
    {
        return Err("桌面扩展与此版本的 TernDock 架构不匹配".into());
    }
    Ok(())
}

// The package's Ed25519 signature identifies its publisher. macOS separately
// verifies the code signature on the executable, including local ad-hoc builds.
#[cfg(target_os = "macos")]
async fn check_signature(path: &Path) -> Result<(), String> {
    let result = timeout(
        Duration::from_secs(5),
        Command::new("/usr/bin/codesign")
            .env_clear()
            .args(["--verify", "--strict"])
            .arg(path)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "检查桌面扩展代码签名超时")?
    .map_err(|e| format!("无法核验桌面扩展代码签名：{e}"))?;
    if !result.status.success() {
        return Err("macOS 无法验证此桌面扩展的代码签名，请重新安装扩展".into());
    }
    Ok(())
}

fn field<'a>(request: &'a Value, key: &str) -> Result<&'a str, String> {
    request[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("Missing {key}"))
}

fn validate_open(params: &Value) -> Result<(), String> {
    static OPEN: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    let validator = OPEN
        .get_or_init(|| {
            let mut schema = package::contract_schema()?;
            schema["$ref"] = json!("#/$defs/NativeDesktopOpen");
            jsonschema::draft202012::options()
                .offline()
                .should_validate_formats(true)
                .build(&schema)
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)?;
    if validator.is_valid(params) {
        Ok(())
    } else {
        Err("桌面扩展参数不正确".into())
    }
}

struct Running {
    id: String,
    operation: Operation,
    cancel: CancellationToken,
}
type Processes = Arc<Mutex<HashMap<Uuid, Running>>>;

// Register before launch so locking the app also cancels an in-flight
// handshake. Failure and cancellation drop the same registration.
struct Registration {
    processes: Processes,
    key: Uuid,
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(process) = self.processes.lock().unwrap().remove(&self.key) {
            process.cancel.cancel();
        }
    }
}

pub(crate) struct MacNativePlugins {
    store: PackageStore,
    data: PathBuf,
    mutation: tokio::sync::Mutex<()>,
    processes: Processes,
    #[cfg(target_os = "macos")]
    manager: Mutex<Option<host::ManagerHandle>>,
}

impl MacNativePlugins {
    pub(crate) fn load(app: &AppHandle) -> Result<Self, String> {
        let root = app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("plugins");
        Ok(Self {
            store: PackageStore::open(
                root.clone(),
                app.package_info().version.to_string(),
                vec!["desktop.native".into()],
            )?,
            data: root.join("guest-data").join("desktop"),
            mutation: Default::default(),
            processes: Default::default(),
            #[cfg(target_os = "macos")]
            manager: Default::default(),
        })
    }

    fn cancel(&self, id: Option<&str>) {
        for entry in self.processes.lock().unwrap().values() {
            if id.is_none_or(|id| entry.id == id) {
                entry.cancel.cancel();
            }
        }
    }

    async fn stop(&self, id: &str) -> Result<(), String> {
        self.cancel(Some(id));
        timeout(Duration::from_secs(5), async {
            while self.processes.lock().unwrap().values().any(|p| p.id == id) {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| "桌面扩展仍在停止，请稍后重试".into())
    }

    fn installed(&self, id: &str) -> Result<InstalledPlugin, String> {
        self.store
            .get(id)?
            .filter(|p| supported(&p.manifest))
            .ok_or_else(|| "此桌面扩展尚未安装".into())
    }

    fn detail(&self, mut plugin: InstalledPlugin) -> Result<Value, String> {
        plugin.runtime.kind = Some("native".into());
        if self
            .processes
            .lock()
            .unwrap()
            .values()
            .any(|p| p.id == plugin.id && !p.cancel.is_cancelled())
        {
            plugin.runtime.status = "running".into();
        }
        let mut value = json!(plugin);
        value["capabilityHistory"] = self.store.capability_history(&plugin.id)?;
        value["otherVersions"] = json!(self.store.older_versions(&plugin.id)?);
        Ok(value)
    }

    fn register(
        &self,
        id: &str,
        operation: Operation,
    ) -> Result<(Registration, CancellationToken), String> {
        let mut processes = self.processes.lock().unwrap();
        if processes.len() >= 8 {
            return Err("请先关闭未使用的扩展会话".into());
        }
        if processes
            .values()
            .any(|p| p.id == id && p.operation == operation)
        {
            return Err("此桌面已有活动连接".into());
        }
        let key = Uuid::new_v4();
        let cancel = CancellationToken::new();
        processes.insert(
            key,
            Running {
                id: id.to_owned(),
                operation,
                cancel: cancel.clone(),
            },
        );
        Ok((
            Registration {
                processes: self.processes.clone(),
                key,
            },
            cancel,
        ))
    }

    fn profile(&self, id: &str) -> Result<PathBuf, String> {
        if Path::new(id).file_name().and_then(|s| s.to_str()) != Some(id) {
            return Err("无效的扩展标识".into());
        }
        let profile = self.data.join(id);
        for path in [
            self.data.parent().unwrap(),
            self.data.as_path(),
            profile.as_path(),
        ] {
            match fs::symlink_metadata(path) {
                Ok(m) if m.is_dir() => (),
                Ok(_) => return Err("扩展数据目录无效".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(profile)
    }

    async fn prepare_client(
        &self,
        plugin: &InstalledPlugin,
        data: &Path,
    ) -> Result<(Command, tempfile::TempDir), String> {
        let package = self.store.open_active(&plugin.id)?;
        if package.inspection.archive_sha256 != plugin.archive_sha256 {
            return Err("扩展已更新，请重新检查权限".into());
        }
        fs::create_dir_all(data).map_err(|e| e.to_string())?;
        let dir = tempfile::Builder::new()
            .prefix("td-")
            .tempdir_in(data)
            .map_err(|e| e.to_string())?;
        let path = dir.path().join("client");
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o700);
        }
        {
            let client = package.read_file("client", 50 * 1024 * 1024)?;
            check_executable(&client)?;
            options
                .open(&path)
                .and_then(|mut file| file.write_all(&client))
                .map_err(|e| e.to_string())?;
        }
        drop(package);
        #[cfg(target_os = "macos")]
        check_signature(&path).await?;
        let mut command = Command::new(path);
        command.current_dir(dir.path()).env_clear();
        for name in ["HOME", "USER", "TMPDIR", "LANG", "LC_ALL"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        Ok((command, dir))
    }

    async fn launch(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        operation: Operation,
    ) -> Result<Child, String> {
        app.state::<AppLock>().require_unlocked()?;
        if !operation.allowed(&plugin.manifest, plugin.enabled) {
            return Err("请先在设置中启用此桌面扩展".into());
        }
        let target = match operation {
            Operation::Connect(addr) => Some(addr),
            _ => None,
        };
        let (registration, cancel) = self.register(&plugin.id, operation)?;
        let entry = &plugin.manifest["main"]["native"];
        let data = self.profile(&plugin.id)?;
        let params = match target {
            Some((ip, port)) => {
                json!({"api":2,"operation":"connect","address":ip.to_string(),"port":port,
                "dataDir":data,"capabilities":entry["capabilities"]})
            }
            None => json!({"api":2,"operation":if matches!(operation, Operation::Manage) {"manage"} else {"probe"},"address":"","port":entry["defaultPort"],
                "dataDir":data,"capabilities":entry["capabilities"]}),
        };
        validate_open(&params)?;
        let (command, dir) = self.prepare_client(plugin, &data).await?;
        app.state::<AppLock>().require_unlocked()?;
        let mut child = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("扩展已停止".into()),
            child = Child::launch(command,params,dir,cancel.clone()) => child?,
        };
        let notify = target.is_some().then(|| app.clone());
        child.cleanup = Some(Box::new(move || {
            drop(registration);
            if let Some(app) = notify {
                let _ = app.emit(
                    "netcatty:plugins:contributions-changed",
                    json!({"reason":"native"}),
                );
            }
        }));
        app.state::<AppLock>().require_unlocked()?;
        if target.is_some() {
            let _ = app.emit(
                "netcatty:plugins:contributions-changed",
                json!({"reason":"native"}),
            );
        }
        Ok(child)
    }

    async fn install(&self, app: &AppHandle, path: &Path, reviewed: Option<&Value>) -> Result<Value, String> {
        // Verify the exact signed preview before changing any active version.
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ncpkg"))
        {
            return Err("请选择 .ncpkg 扩展文件".into());
        }
        let package = self.store.preview_local(path)?;
        if !supported(&package.inspection.manifest) {
            return Err("请选择适用于此 Mac 的桌面扩展".into());
        }
        check_executable(&package.read_file("client", 50 * 1024 * 1024)?)?;
        let inspection = package.inspection;
        if let Some(expected) = reviewed
            && (expected["archiveSha256"] != inspection.archive_sha256 || expected["manifest"] != inspection.manifest)
        {
            return Err("Plugin package changed after preview; download and review it again".into());
        }
        self.store.supports(&inspection.manifest)?;
        let id = field(&inspection.manifest, "id")?;
        let unchanged = self
            .store
            .get(id)?
            .is_some_and(|old| old.archive_sha256 == inspection.archive_sha256);
        if !unchanged {
            self.stop(id).await?;
        }
        app.state::<AppLock>().require_unlocked()?;
        let plugin = self.store.install(
            path,
            InstallOptions {
                enable: Some(false),
                expected_package: Some(ExpectedPackage {
                    sha256: inspection.archive_sha256,
                    manifest: inspection.manifest,
                }),
                ..Default::default()
            },
        )?;
        self.detail(plugin)
    }

    async fn action(&self, app: &AppHandle, op: &str, req: &Value) -> Result<Value, String> {
        let _mutation = self.mutation.lock().await;
        app.state::<AppLock>().require_unlocked()?;
        if op == "install" {
            return self
                .install(app, Path::new(field(req, "archivePath")?), req.get("reviewed"))
                .await;
        }
        let id = field(req, "pluginId")?;
        let plugin = self.installed(id)?;
        let action = match op {
            "enabled" if req["enabled"] == false => "disable",
            "revoke" => "disable",
            "native" => field(req, "action")?,
            "uninstall" => {
                self.stop(id).await?;
                app.state::<AppLock>().require_unlocked()?;
                if req["clearNative"] == true {
                    let dir = self.profile(id)?;
                    if dir.try_exists().map_err(|e| e.to_string())? {
                        fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
                    }
                }
                return Ok(json!(self.store.uninstall(id)?));
            }
            _ => return Err("不支持此扩展操作".into()),
        };
        match action {
            "enable" | "probe" => {
                if action == "enable" && req["archiveSha256"] != plugin.archive_sha256 {
                    return Err("扩展已更新，请重新检查权限".into());
                }
                if action == "probe" && !plugin.enabled {
                    return Err("请先启用此扩展".into());
                }
                let probe = async {
                    self.launch(app, &plugin, Operation::Probe).await?.check_probe().await
                }.await;
                app.state::<AppLock>().require_unlocked()?;
                if let Err(error) = probe {
                    return Err(if action == "enable" {
                        self.store.failed_native_enable(&plugin, error)
                    } else { error });
                }
                if action == "enable" {
                    return self.detail(self.store.set_enabled(id, true)?);
                }
            }
            "disable" => {
                let disabled = self.store.set_enabled(id, false)?;
                self.stop(id).await?;
                return self.detail(disabled);
            }
            "removeVersions" => {
                app.state::<AppLock>().require_unlocked()?;
                let updated = self.store.remove_versions(
                    id, field(req, "archiveSha256")?,
                    req["versions"].as_array().ok_or("请选择旧版本")?,
                )?;
                return self.detail(updated);
            }
            "rollback" => {
                let previous = field(req, "version")?;
                self.store.check_native_rollback(id, field(req, "archiveSha256")?, previous)?;
                self.stop(id).await?;
                app.state::<AppLock>().require_unlocked()?;
                return self.detail(self.store.restore_active_version(
                    id,
                    &plugin.active_version,
                    previous,
                )?);
            }
            _ => return Err("请从会话标签打开桌面连接".into()),
        }
        self.detail(plugin)
    }
}

pub(crate) fn stop_all(app: &AppHandle) {
    if let Some(host) = app.try_state::<MacNativePlugins>() {
        host.cancel(None);
    }
}

pub(crate) async fn open(
    app: &AppHandle,
    plugin_id: &str,
    address: &str,
    port: u16,
) -> Result<Child, String> {
    let target = endpoint(address, port)?;
    let host = app
        .try_state::<MacNativePlugins>()
        .ok_or("桌面扩展不可用")?;
    let _mutation = host.mutation.lock().await;
    let plugin = host.installed(plugin_id)?;
    host.launch(app, &plugin, Operation::Connect(target)).await
}

#[cfg_attr(target_os = "macos", tauri::command)]
pub(crate) async fn plugins_request(
    window: WebviewWindow,
    op: String,
    request: Value,
) -> Result<Value, String> {
    let manager = matches!(window.label(), "main" | "settings");
    if !manager && !window.label().starts_with("session-window-") {
        return Err("Unauthorized window".into());
    }
    let app = window.app_handle();
    let host = app.try_state::<MacNativePlugins>();
    if op == "status" {
        return Ok(
            json!({"available":host.is_some(),"experimental":true,"nativeDesktopOnly":true}),
        );
    }
    let host = host.ok_or("桌面扩展不可用")?;
    app.state::<AppLock>().require_unlocked()?;
    match op.as_str() {
        "list" => Ok(Value::Array(
            host.store
                .list()?
                .into_iter()
                .filter(|p| supported(&p.manifest))
                .map(|p| host.detail(p))
                .collect::<Result<_, _>>()?,
        )),
        "sourceBinding" => Ok(json!(
            host.store.source_binding(field(&request, "pluginId")?)?
        )),
        "contributions" => {
            Ok(json!({"locale":request["locale"].as_str().unwrap_or("en"),"plugins":[]}))
        }
        "extensionProviders" | "terminalProviders" | "viewBadges" => Ok(json!([])),
        "previewLocal" if manager => {
            let package = host.store.preview_local(Path::new(field(&request, "archivePath")?))?;
            let inspection = &package.inspection;
            if !supported(&inspection.manifest) {
                return Err("请选择适用于此 Mac 的桌面扩展".into());
            }
            check_executable(&package.read_file("client", 50 * 1024 * 1024)?)?;
            host.store.supports(&inspection.manifest)?;
            Ok(json!({"manifest":inspection.manifest,"archiveSha256":inspection.archive_sha256}))
        }
        "install" | "enabled" | "revoke" | "uninstall" | "native" if manager => {
            let result = host.action(app, &op, &request).await?;
            let _ = app.emit(
                "netcatty:plugins:contributions-changed",
                json!({"reason":op}),
            );
            Ok(result)
        }
        _ => Err("此平台仅支持原生桌面扩展".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Explicit native integration test. Never use the live store or start a
    // listener. Probe only publisher-signed packages for the running CPU.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires candidate TAURI_CONFIG and TD_NATIVE_PACKAGES with signed Mac adapters"]
    async fn signed_mac_adapters_install_upgrade_and_probe() {
        let packages = PathBuf::from(std::env::var_os("TD_NATIVE_PACKAGES").unwrap());
        let root = tempfile::tempdir().unwrap();
        let version = crate::desktop_context().package_info().version.to_string();
        assert_ne!(version, "0.0.0");
        let plugins = MacNativePlugins {
            store: PackageStore::open(root.path().join("plugins"), version, vec!["desktop.native".into()]).unwrap(),
            data: root.path().join("guest-data").join("desktop"),
            mutation: Default::default(),
            processes: Default::default(),
            manager: Default::default(),
        };
        let store = &plugins.store;
        let previous = std::env::var_os("TD_PREVIOUS_NATIVE_PACKAGE").map(|path| {
            let old = store.install(Path::new(&path), InstallOptions::default()).unwrap();
            assert!(store.set_enabled(&old.id, true).unwrap().enabled);
            old
        });
        let mut upgraded = false;
        for kind in ["Remote", "Host"] {
            let arch = std::env::consts::ARCH;
            let file = packages.join(format!("TD-{kind}-macos-{arch}.ncpkg"));
            let preview = store.preview_local(&file).unwrap();
            assert!(supported(&preview.inspection.manifest));
            assert_eq!(host_plugin(&preview.inspection.manifest), kind == "Host");
            let plugin = store.install(&file, InstallOptions {
                enable: Some(false),
                ..Default::default()
            }).unwrap();
            assert_eq!(plugin.archive_sha256, preview.inspection.archive_sha256);
            assert!(!plugin.enabled);
            assert!(Operation::Probe.allowed(&plugin.manifest, plugin.enabled));
            let data = plugins.profile(&plugin.id).unwrap();
            let native = &plugin.manifest["main"]["native"];
            let params = json!({"api":2,"operation":"probe","address":"","port":native["defaultPort"],
                "dataDir":data,"capabilities":native["capabilities"]});
            validate_open(&params).unwrap();
            let (command, dir) = plugins.prepare_client(&plugin, &data).await.unwrap();
            let extracted = dir.path().to_owned();
            let mut child = Child::launch(command, params, dir, CancellationToken::new()).await.unwrap();
            // The same asynchronous cleanup also releases the registration at runtime.
            let (notify, cleaned) = tokio::sync::oneshot::channel();
            child.cleanup = Some(Box::new(move || { let _ = notify.send(()); }));
            child.check_probe().await.unwrap();
            timeout(Duration::from_secs(4), cleaned).await.unwrap().unwrap();
            assert!(!extracted.exists());
            assert!(store.set_enabled(&plugin.id, true).unwrap().enabled);
            // Reimporting the same archive from Settings preserves consent.
            let reimport = store.install(&file, InstallOptions {
                enable: Some(false),
                ..Default::default()
            }).unwrap();
            assert!(reimport.enabled);
            // A rejected update must leave the active version and consent intact.
            let other = if arch == "aarch64" { "x86_64" } else { "aarch64" };
            let wrong_cpu = packages.join(format!("TD-{kind}-macos-{other}.ncpkg"));
            if wrong_cpu.is_file() {
                let reason = store.preview_local(&wrong_cpu).unwrap_err();
                assert!(reason.contains(&format!("macos-{arch}")), "{reason}");
                assert!(store.install(&wrong_cpu, InstallOptions::default()).is_err());
            }
            let partial = root.path().join("incomplete.ncpkg");
            let archive = fs::read(&file).unwrap();
            fs::write(&partial, &archive[..archive.len() / 2]).unwrap();
            assert!(store.install(&partial, InstallOptions::default()).is_err());
            let retained = store.get(&plugin.id).unwrap().unwrap();
            assert!(retained.enabled);
            assert_eq!(retained.archive_sha256, plugin.archive_sha256);
            assert_eq!(store.open_active(&plugin.id).unwrap().inspection.archive_sha256,
                       plugin.archive_sha256);
            if let Some(old) = previous.as_ref().filter(|old| old.id == plugin.id) {
                assert_ne!(old.active_version, plugin.active_version);
                let restored = store.restore_active_version(&plugin.id, &plugin.active_version, &old.active_version).unwrap();
                assert!(!restored.enabled);
                assert_eq!(restored.archive_sha256, old.archive_sha256);
                assert!(plugins.prepare_client(&plugin, &data).await.is_err());
                let current = store.restore_active_version(&plugin.id, &old.active_version, &plugin.active_version).unwrap();
                assert!(!current.enabled);
                assert_eq!(current.archive_sha256, plugin.archive_sha256);
                upgraded = true;
            }
            assert!(!store.set_enabled(&plugin.id, false).unwrap().enabled);
            assert!(store.uninstall(&plugin.id).unwrap());
            assert!(store.get(&plugin.id).unwrap().is_none());
        }
        assert_eq!(previous.is_some(), upgraded);
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn mismatched_or_truncated_viewer_rejected_before_replacement() {
        let cpu = if cfg!(target_arch = "aarch64") { 12 } else { 7 };
        let mut header = [0u8; 32];
        header[..8].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe, cpu, 0, 0, 1]);
        header[12] = 2;
        assert!(check_executable(&header).is_ok());
        assert!(check_executable(&header[..31]).is_err());
        for offset in [0, 4, 12] {
            let mut bad = header;
            bad[offset] ^= 1;
            assert!(check_executable(&bad).is_err());
        }
    }

    #[test]
    fn only_matching_api_two_viewer_and_local_endpoints_are_accepted() {
        let mut manifest = json!({"main":{"native":{
            "kind":"desktop","api":2,"platform":format!("macos-{}",std::env::consts::ARCH)
        }}});
        assert!(viewer(&manifest));
        for (key, wrong) in [
            ("kind", json!("host")),
            ("api", json!(1)),
            ("platform", json!("windows-x86_64")),
        ] {
            let original = manifest["main"]["native"][key].take();
            manifest["main"]["native"][key] = wrong;
            assert!(!viewer(&manifest));
            manifest["main"]["native"][key] = original;
        }
        assert!(endpoint("192.168.0.2", 45970).is_ok());
        assert!(endpoint("127.0.0.1", 0).is_err());
        for addr in ["8.8.8.8", "example.com", "::1", "0.0.0.0", "169.254.12.34", "192.168.0.1 -x"] {
            assert!(endpoint(addr, 45970).is_err());
        }
    }

    #[test]
    fn host_cannot_connect_and_viewer_cannot_manage() {
        let mut m = json!({"id":"terndock.host","main":{"native":{
            "kind":"host","api":2,"platform":format!("macos-{}",std::env::consts::ARCH)
        }}});
        let connect = Operation::Connect((Ipv4Addr::LOCALHOST, 45970));
        assert!(Operation::Probe.allowed(&m, false));
        assert!(!Operation::Manage.allowed(&m, false));
        assert!(Operation::Manage.allowed(&m, true));
        assert!(!connect.allowed(&m, true));
        m["id"] = json!("other.host");
        assert!(!supported(&m));
        m["main"]["native"]["kind"] = json!("desktop");
        assert!(!Operation::Manage.allowed(&m, true));
        assert!(connect.allowed(&m, true));
        m["id"] = json!("terndock.host");
        assert!(!connect.allowed(&m, true));
    }

    #[test]
    fn child_parameters_follow_the_shared_contract() {
        let mut params = json!({"api":2,"operation":"probe","address":"","port":45970,
            "dataDir":"/example","capabilities":["lan","audio"]});
        validate_open(&params).unwrap();
        params["operation"] = json!("manage");
        params["capabilities"] = json!(["lan", "input"]);
        validate_open(&params).unwrap();
        params["capabilities"] = json!(["lan", "unexpected"]);
        assert!(validate_open(&params).is_err());
        params["capabilities"] = json!(["lan"]);
        params["command"] = json!("command");
        assert!(validate_open(&params).is_err());
    }

    #[test]
    fn disable_targets_only_registered_children_and_blocks_duplicate_launches() {
        let root = tempfile::tempdir().unwrap();
        let host = MacNativePlugins {
            store: PackageStore::open(
                root.path().to_path_buf(),
                "1.2.3".into(),
                vec!["desktop.native".into()],
            )
            .unwrap(),
            data: root.path().join("guest-data").join("desktop"),
            mutation: Default::default(),
            processes: Default::default(),
            #[cfg(target_os = "macos")]
            manager: Default::default(),
        };
        let target = Operation::Connect(endpoint("127.0.0.1", 45970).unwrap());
        {
            let _manager = host.register("host-a", Operation::Manage).unwrap();
            assert!(host.register("host-a", Operation::Manage).is_err());
            assert!(host.register("host-a", Operation::Probe).is_ok());
        }
        let (first, a) = host.register("viewer-a", target).unwrap();
        let (second, b) = host.register("viewer-b", target).unwrap();
        assert!(host.register("viewer-a", target).is_err());
        host.cancel(Some("viewer-a"));
        assert!(a.is_cancelled() && !b.is_cancelled());
        drop(first);
        assert!(host.register("viewer-a", target).is_ok());
        host.cancel(None);
        assert!(b.is_cancelled());
        drop(second);
        assert!(host.processes.lock().unwrap().is_empty());
        for id in ["..", ".", "../other", "", "/absolute", "viewer/data"] {
            assert!(host.profile(id).is_err());
        }
    }
}
