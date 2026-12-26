use super::{Streams, field, native, Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use std::sync::Mutex;

static PENDING: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn receive(app: &AppHandle, args: &[String]) {
    let Some(key) = args.get(1).and_then(|s| s.strip_prefix("--td-application="))
        .filter(|k| k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit())) else {return};
    *PENDING.lock().unwrap() = Some(key.to_owned());
    let _ = app.emit_to("main", "terndock:app-launch", ());
}

pub(super) fn take() -> Value {
    json!(PENDING.lock().unwrap().take())
}

pub(super) async fn create(window: &WebviewWindow, input: &Value) -> Result<Value, String> {
    let state = window.state::<Streams>();
    let session = state.sessions.lock().unwrap().get(field(input,"sessionId")?).cloned().ok_or("连接已结束")?;
    let name = {
        let view=session.view.lock().unwrap();
        if (window.label()!=view.owner && window.label()!=session.root) || view.input["nativePluginId"]!="terndock.remote"
            || !input["peer"].is_string() || view.adapter_grant.as_ref().is_none_or(|g|g["peerId"]!=input["peer"]) {
            return Err("请重新核对设备".into());
        }
        let item = native::surfaces::openable(&view,field(input,"id")?)
            .filter(|s|s["kind"]=="app" && s["title"]==input["title"]).ok_or("请重新核对应用")?;
        let title=field(item,"title")?;
        title.chars().filter(|c|c.is_alphanumeric() || " -_().".contains(*c)).take(56).collect::<String>()
    };
    let key=field(input,"key")?.to_owned();
    let desktop=window.app_handle().path().desktop_dir().map_err(super::error)?;
    tauri::async_runtime::spawn_blocking(move || {
        for copy in 1..=99 {
            let suffix=if copy==1 { String::new() } else { format!(" ({copy})") };
            let path=desktop.join(format!("{} · TernDock{suffix}.lnk",name.trim()));
            match netcatty_windows_webview::application_link::save(&path,&key) {
                Ok(())=>return Ok(Value::Null),
                Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
                Err(e)=>return Err(super::error(e)),
            }
        }
        Err("桌面同名快捷方式过多".into())
    }).await.map_err(super::error)?
}
