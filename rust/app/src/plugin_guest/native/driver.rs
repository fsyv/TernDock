use super::{AppLock, Manager, Plugins};
use netcatty_windows_webview::display_driver::{DisplayPackage, SIGNER};
use tauri::WebviewWindow;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

const HOST: &str = "terndock.host";
static PICKER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn available(window: &WebviewWindow) -> bool {
    if window.label() != "settings" || !window.is_visible().unwrap_or(false)
        || window.state::<AppLock>().require_unlocked().is_err() {
        return false;
    }
    let Some(plugins) = window.try_state::<Plugins>() else { return false };
    let active = plugins.store.get(HOST).ok().flatten().is_some_and(|p| {
        let entry = &p.manifest["main"]["native"];
        p.enabled && entry["api"] == 2 && entry["kind"] == "host"
            && entry["platform"] == "windows-x86_64"
            && entry["capabilities"].as_array().is_some_and(|caps| caps.iter().any(|c| c == "virtualDisplays"))
    });
    active && plugins.native.state.lock().is_ok_and(|state|
        state.hosts.get(HOST).is_some_and(|host| !host.tx.is_closed() && !host.sharing()))
}

/// The webview can only request a native file picker. Neither a remote
/// request nor a renderer can pass in a path, signer, command or arguments.
#[tauri::command]
pub(crate) async fn stage_display_driver(window: WebviewWindow, zh: bool) -> Result<&'static str, &'static str> {
    if !available(&window) || !window.is_focused().unwrap_or(false) { return Err("unavailable"); }
    let permit = PICKER.try_acquire().map_err(|_| "busy")?;
    tauri::async_runtime::spawn_blocking(move || {
        let _permit = permit;
        let Some(selected) = window.dialog().file().set_parent(&window)
            .set_title(if zh { "选择 RustDeskIddDriver 驱动文件" } else { "Choose the RustDeskIddDriver INF" })
            .add_filter("RustDeskIddDriver", &["inf"]).blocking_pick_file()
            else { return Ok("cancelled") };
        if !available(&window) { return Err("unavailable"); }
        let path = selected.into_path().map_err(|_| "path")?;
        let package = DisplayPackage::inspect(&path)?;
        let text = if zh {
            format!("将 RustDeskIddDriver 添加到这台电脑的 Windows 驱动程序存储？\n\n{}\n\n签名者  {SIGNER}\n\n需要管理员权限。不会立即创建屏幕或重启电脑。", path.display())
        } else {
            format!("Add RustDeskIddDriver to the Windows driver store on this PC?\n\n{}\n\nSigned by {SIGNER}\n\nAdministrator approval is required. This will not create a display or reboot Windows.", path.display())
        };
        let (title, confirm, cancel) = if zh { ("添加虚拟显示驱动", "添加驱动", "取消") }
            else { ("Add virtual display driver", "Add driver", "Cancel") };
        if !window.dialog().message(text).title(title).parent(&window)
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(confirm.into(), cancel.into()))
            .blocking_show() { return Ok("cancelled"); }
        if !available(&window) { return Err("unavailable"); }
        package.stage()
    }).await.map_err(|_| "system")?
}
