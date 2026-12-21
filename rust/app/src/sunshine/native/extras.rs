//! Connection services are selected from a live, owning window; native
//! dialogs must not keep a stale authorization alive while the user decides.
use super::{AppLock, Manager, Session, Value, activity, json};
use super::super::View;
use crate::native_bridge::transfer;
use std::collections::HashSet;
use tauri::WebviewWindow;

const INVALID: &str = "显示布局已变化或不可用，请刷新后重试";
const DENIED: &str = "此操作需要当前共享设备授权";

fn screen_id(id: &Value, new: bool) -> bool {
    id.as_str().and_then(|s| s.split_once(':')).is_some_and(|(kind,token)| {
        (kind == "display" || (new && kind == "new"))
            && (1..=96).contains(&token.len())
            && token.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    })
}

fn screens(input: &Value, response: bool) -> Result<Vec<Value>, String> {
    let list = input["screens"].as_array().filter(|a| a.len() <= 16).ok_or(INVALID)?;
    let mut seen = HashSet::new();
    let mut items = Vec::with_capacity(list.len());
    for item in list {
        if !screen_id(&item["id"], !response) || !seen.insert(item["id"].as_str().unwrap())
            || !item["private"].is_boolean()
            || !matches!(item["rotation"].as_i64(), Some(0 | 90 | 180 | 270))
            || !matches!(item["dpi"].as_i64(), Some(100..=500))
            || !matches!(item["fps"].as_i64(), Some(1..=1000))
            || ["x","y"].iter().any(|k| !matches!(item[*k].as_i64(), Some(-65535..=65535)))
            || ["width","height"].iter().any(|k| !matches!(item[*k].as_i64(), Some(1..=65535)))
            || response && (!item["primary"].is_boolean() || !item["virtual"].is_boolean()
                || item["private"] == true && item["virtual"] != true)
        {
            return Err(INVALID.into());
        }
        let mut clean = item.clone();
        clean.as_object_mut().unwrap().retain(|k,_| matches!(k.as_str(),
            "id" | "width" | "height" | "x" | "y" | "rotation" | "dpi" | "fps" | "private")
            || response && matches!(k.as_str(), "primary" | "virtual"));
        items.push(clean);
    }
    Ok(items)
}

fn layout(grant: &Value, snapshot: Option<&Value>, input: &Value) -> Result<Value, String> {
    let mut cmd = json!({"type":"displayLayout","action":input["action"]});
    if input["action"] == "read" { return Ok(cmd); }
    if input["action"] == "curtain" && input["enabled"].is_boolean() {
        if grant["input"] != true || grant["extra"]["curtain"] != true { return Err(DENIED.into()); }
        cmd["enabled"] = input["enabled"].clone();
        return Ok(cmd);
    }
    if grant["extra"]["virtualDisplays"] != true { return Err(DENIED.into()); }
    if input["action"] == "restore" { return Ok(cmd); }
    if input["action"] != "apply" { return Err(INVALID.into()); }
    let snapshot = snapshot.ok_or(INVALID)?;
    if snapshot["revision"] != input["revision"] { return Err(INVALID.into()); }
    if !snapshot["revision"].is_null() { cmd["revision"] = snapshot["revision"].clone(); }
    let old = snapshot["screens"].as_array().ok_or(INVALID)?;
    let next = screens(input, false)?;
    if next.is_empty() || old.iter().any(|s| s["virtual"] != true
        && !next.iter().any(|n| n["id"] == s["id"])) {
        return Err("不能删除物理屏幕或最后一块屏幕".into());
    }
    let available = snapshot["available"].as_u64().unwrap_or(u64::from(snapshot["canCreate"] == true));
    if next.iter().filter(|s| s["id"].as_str().unwrap().starts_with("new:")).count() as u64 > available {
        return Err("虚拟屏数量超过主机可用连接器数，请刷新屏幕列表".into());
    }
    for row in &next {
        let private = row["private"] == true;
        if private && grant["extra"]["privacy"] != true { return Err(DENIED.into()); }
        if row["id"].as_str().unwrap().starts_with("new:") {
            if snapshot["canCreate"] != true { return Err(INVALID.into()); }
            continue;
        }
        let current = old.iter().find(|s| s["id"] == row["id"]).ok_or(INVALID)?;
        if current["virtual"] != true {
            if private { return Err(INVALID.into()); }
            if grant["input"] != true && row.as_object().unwrap().iter().any(|(k,v)| v != &current[k]) {
                return Err(DENIED.into());
            }
        }
    }
    cmd["screens"] = Value::Array(next);
    Ok(cmd)
}

pub(super) fn event(raw: Value) -> Result<Value, String> {
    let mut result = match raw["type"].as_str() {
        Some("transfer") => return transfer::event(raw),
        Some("displayLayout") if raw["canCreate"].is_boolean() => {
            let mut event = json!({"type":"displayLayout", "screens":screens(&raw,true)?, "canCreate":raw["canCreate"]});
            if let Some(value) = raw.get("available") {
                if !matches!(value.as_u64(),Some(0..=16)) || (value != 0) != (raw["canCreate"] == true) { return Err(INVALID.into()); }
                event["available"] = value.clone();
            }
            if let Some(value) = raw.get("curtain") {
                if !value.is_boolean() {return Err(INVALID.into());}
                event["curtain"] = value.clone();
            }
            if let Some(revision) = raw.get("revision") {
                if !matches!(revision.as_u64(),Some(1..=4_294_967_295)) { return Err(INVALID.into()); }
                event["revision"] = revision.clone();
            }
            event
        }
        Some("microphone") if raw["enabled"].is_boolean() => {
            json!({"type":"microphone","enabled":raw["enabled"]})
        }
        _ => return Err(INVALID.into()),
    };
    if transfer::safe_text(&raw["error"], 2048) { result["error"] = raw["error"].clone(); }
    Ok(result)
}

fn prepare(view: &View, owner: &str, action: &str, input: &Value) -> Result<Value, String> {
    let grant = &view.adapter_grant.as_ref().ok_or(DENIED)?["permissions"];
    if view.owner != owner || view.stopped || !view.ready
        || view.adapter_pause.as_ref().is_some_and(|p| p["paused"] == true) {
        return Err("请先恢复共享并切换至当前连接窗口".into());
    }
    match action {
        "nativeTransfer" => view.adapter_transfers.authorize(grant, false, input),
        "nativeDisplayLayout" if view.input["config"]["viewOnly"] == true &&
            !(input["action"]=="read" || input["action"]=="curtain" && input["enabled"]==false) => Err(DENIED.into()),
        "nativeDisplayLayout" => layout(grant,view.adapter_layout.as_ref(),input),
        "nativeMicrophone" if input["enabled"].is_boolean()
            && (input["enabled"] == false || grant["extra"]["microphone"] == true) => {
            Ok(json!({"type":"microphone","enabled":input["enabled"]}))
        }
        _ => Err(DENIED.into()),
    }
}

pub(in crate::sunshine) async fn dispatch(
    session: &Session, window: &WebviewWindow, action: &str, input: &Value,
) -> Result<(),String> {
    if !window.is_focused().unwrap_or(false) && !activity::foreground(session) {
        return Err("请先激活当前连接窗口".into());
    }
    let (connection, mut cmd, selection) = {
        let view = session.view.lock().unwrap();
        let selection = view.adapter_link.as_ref().map(|link|
            (link.drops.clone(),view.input["address"].as_str().unwrap_or_default().to_owned()));
        (view.connection_id, prepare(&view,window.label(),action,input)?,selection)
    };
    if action == "nativeTransfer" {
        let (drops, peer) = selection.ok_or(DENIED)?;
        let Some(selected) = drops.select(window.clone(), connection, cmd, input, &peer).await?
            else { return Ok(()) };
        cmd = selected;
    }
    window.state::<AppLock>().require_unlocked()?;
    let view = session.view.lock().unwrap();
    if connection != view.connection_id { return Err("连接已变化，请重新操作".into()); }
    prepare(&view,window.label(),action,input)?;
    cmd["connection"] = json!(connection.to_string());
    session.send(cmd)
}

#[cfg(windows)]
pub(super) async fn confirm_drop(session:&Session,mut event:Value)->Result<(),String>{
    use tauri_plugin_dialog::{DialogExt,MessageDialogButtons};
    let paths=event["paths"].take();
    let list=paths.as_array().filter(|a|(1..=2048).contains(&a.len())).ok_or(DENIED)?;
    if !list.iter().all(|p|p.as_str().is_some_and(|s|std::path::Path::new(s).is_absolute())) {
        return Err(DENIED.into());
    }
    let (owner,connection,peer,mut cmd)={
        let view=session.view.lock().unwrap();
        if event["desktopGeneration"]!=view.desktop_generation {return Err(DENIED.into());}
        (view.owner.clone(),view.connection_id,view.input["address"].as_str().unwrap_or_default().to_string(),
         prepare(&view,&view.owner,"nativeTransfer",&json!({"action":"send"}))?)
    };
    let window=session.app.get_webview_window(&owner).ok_or(DENIED)?;
    let addr=peer.parse::<std::net::IpAddr>().map(|ip|ip.to_string()).map_err(|_|DENIED)?;
    let name=std::path::Path::new(list[0].as_str().unwrap()).file_name()
        .and_then(|s|s.to_str()).filter(|s|transfer::safe_text(&json!(s),1024)).ok_or(DENIED)?;
    let text=format!("将拖入的 {} 项发送至 {}？\n第一项为「{}」。对方需确认接收。",list.len(),addr,name);
    if !tauri::async_runtime::spawn_blocking(move ||window.dialog().message(text)
        .title("发送到远程桌面").parent(&window)
        .buttons(MessageDialogButtons::OkCancelCustom("发送".into(),"取消".into())).blocking_show()
    ).await.map_err(|_|DENIED)? { return Ok(()); }
    session.app.state::<AppLock>().require_unlocked()?;
    let view=session.view.lock().unwrap();
    if event["desktopGeneration"]!=view.desktop_generation || view.owner!=owner || view.connection_id!=connection {
        return Err("桌面已切换，文件未发送".into());
    }
    cmd["connection"]=json!(connection.to_string());
    if !current(&view,&cmd){return Err(DENIED.into());}
    cmd["paths"]=paths;
    session.send(cmd)
}

pub(super) fn current(view: &View, cmd: &Value) -> bool {
    let action = match cmd["type"].as_str() {
        Some("displayLayout") => "nativeDisplayLayout",
        Some("transfer") => "nativeTransfer",
        Some("microphone") => "nativeMicrophone",
        _ => return false,
    };
    cmd["connection"] == view.connection_id.to_string()
        && prepare(view,&view.owner,action,cmd).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_cover_is_not_implied_by_virtual_screen_privacy_or_input() {
        let request=json!({"action":"curtain","enabled":true});
        let mut grant=json!({"input":true,"extra":{"privacy":true,"virtualDisplays":true}});
        assert!(layout(&grant,None,&request).is_err());
        grant["extra"]["curtain"]=json!(true);
        assert_eq!(layout(&grant,None,&request).unwrap()["enabled"],true);
        grant["input"]=json!(false);
        assert!(layout(&grant,None,&request).is_err());
        for invalid in [json!(0),json!("true"),Value::Null] {
            assert!(event(json!({"type":"displayLayout","screens":[],"curtain":invalid,"canCreate":false})).is_err());
        }
    }
    #[test]
    fn physical_outputs_cannot_be_deleted_or_changed_by_view_only_grants() {
        let mut screen = json!({"id":"display:1","width":1280,"height":720,"x":0,"y":0,
            "rotation":0,"dpi":100,"fps":60,"virtual":false,"private":false,"primary":true});
        let old = json!({"screens":[screen],"canCreate":true});
        let grant = json!({"extra":{"virtualDisplays":true}});
        let request = |s: Value| json!({"action":"apply","screens":[s]});
        assert!(layout(&grant,Some(&old),&request(screen.clone())).is_ok());
        let mut revised = old.clone();
        revised["revision"] = json!(3);
        let mut stale = request(screen.clone());
        stale["revision"] = json!(2);
        assert!(layout(&grant,Some(&revised),&stale).is_err());
        stale["revision"] = json!(3);
        assert_eq!(layout(&grant,Some(&revised),&stale).unwrap()["revision"],3);
        screen["x"] = json!(1280);
        assert!(layout(&grant,Some(&old),&request(screen.clone())).is_err());
        screen["id"] = json!("new:1");
        assert!(layout(&grant,Some(&old),&request(screen)).is_err());
        assert!(layout(&grant,None,&json!({"action":"read"})).is_ok());
    }
}
