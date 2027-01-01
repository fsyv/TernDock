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

fn layout_fields(value: &Value) -> Result<(u32, u8, bool), String> {
    let revision = value["revision"].as_u64().and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n != 0).ok_or(INVALID)?;
    let available = value["available"].as_u64().filter(|n| *n <= 16).ok_or(INVALID)? as u8;
    let curtain = value["curtain"].as_bool().ok_or(INVALID)?;
    Ok((revision, available, curtain))
}

// The Host reports the actual layout even when a change fails. Keep that state
// for newly opened windows, without replaying a past operation's error.
pub(super) fn layout_snapshot(event: &Value) -> Value {
    let mut snapshot = event.clone();
    if let Some(fields) = snapshot.as_object_mut() { fields.remove("error"); }
    snapshot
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
    let (revision, available, _) = layout_fields(snapshot)?;
    if input["revision"].as_u64() != Some(u64::from(revision)) { return Err(INVALID.into()); }
    cmd["revision"] = json!(revision);
    let old = snapshot["screens"].as_array().ok_or(INVALID)?;
    let next = screens(input, false)?;
    if next.is_empty() || old.iter().any(|s| s["virtual"] != true
        && !next.iter().any(|n| n["id"] == s["id"])) {
        return Err("不能删除物理屏幕或最后一块屏幕".into());
    }
    if next.iter().filter(|s| s["id"].as_str().unwrap().starts_with("new:")).count() > usize::from(available) {
        return Err("虚拟屏数量超过主机可用连接器数，请刷新屏幕列表".into());
    }
    for row in &next {
        let private = row["private"] == true;
        if private && grant["extra"]["privacy"] != true { return Err(DENIED.into()); }
        if row["id"].as_str().unwrap().starts_with("new:") { continue; }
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
        Some("displayLayout") => {
            let (revision, available, curtain) = layout_fields(&raw)?;
            if raw.get("error").is_some_and(|v| !transfer::safe_text(v, 2048)) { return Err(INVALID.into()); }
            json!({"type":"displayLayout", "screens":screens(&raw,true)?, "revision":revision,
                "available":available, "curtain":curtain})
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
        "nativePower" if view.input["nativeSurfaceId"].is_null() && grant["input"] == true
            && grant["extra"]["power"] == true => {
            match input["action"].as_str() {
                Some("cancel") if view.adapter_power.as_ref().is_some_and(|p|
                    p["requestId"] == input["requestId"] && p["state"] == "pending") =>
                    Ok(json!({"type":"power","action":"cancel","requestId":input["requestId"]})),
                Some("sleep"|"restart"|"shutdown") if view.adapter_power.is_none()
                    && view.input["config"]["viewOnly"] == false
                    && view.adapter_surfaces.as_ref().and_then(|s| s["capabilities"].as_array())
                        .is_some_and(|caps| caps.iter().any(|c| c == "power")) =>
                    Ok(json!({"type":"power","action":input["action"]})),
                _ => Err(DENIED.into()),
            }
        }
        "nativeTransfer" => view.adapter_transfers.authorize(grant, false, input),
        "nativeDisplayLayout" if view.input["config"]["viewOnly"] == true &&
            !(input["action"]=="read" || input["action"]=="curtain" && input["enabled"]==false) => Err(DENIED.into()),
        "nativeDisplayLayout" => layout(grant,view.adapter_layout.as_ref(),input),
        "nativeMicrophone" if input["enabled"].is_boolean()
            && (input["enabled"] == false || (grant["extra"]["microphone"] == true
                && (!cfg!(target_os = "macos") || view.input["config"]["viewOnly"] == false))) => {
            Ok(json!({"type":"microphone","enabled":input["enabled"]}))
        }
        _ => Err(DENIED.into()),
    }
}

fn recheck(view: &View, connection: uuid::Uuid, owner: &str, action: &str, input: &Value) -> Result<(), String> {
    if connection != view.connection_id { return Err("连接已变化，请重新操作".into()); }
    prepare(view, owner, action, input).map(|_| ())
}

pub(in crate::sunshine) async fn dispatch(
    session: &Session, window: &WebviewWindow, action: &str, input: &Value,
) -> Result<(),String> {
    // A failed chunk after Cmd+Tab must still release its local staging slot.
    // The owner, transfer grant and connection checks below apply as usual.
    let cleanup = (action == "nativeTransfer" && input["action"] == "dropCancel")
        || (action == "nativeMicrophone" && input["enabled"] == false);
    if !cleanup && !window.is_focused().unwrap_or(false) && !activity::foreground(session) {
        return Err("请先激活当前连接窗口".into());
    }
    let (connection, mut cmd, selection) = {
        let view = session.view.lock().unwrap();
        let selection = view.adapter_link.as_ref().map(|link|
            (link.drops.clone(),transfer::destination(view.input["address"].as_str().unwrap_or_default(), view.input.get("label"))));
        (view.connection_id, prepare(&view,window.label(),action,input)?,selection)
    };
    #[cfg(target_os = "macos")]
    if action == "nativeMicrophone" && input["enabled"] == true {
        if !activity::foreground(session) { return Err("请先激活当前连接窗口".into()); }
        crate::sunshine::macos::microphone::authorize()?;
    }
    if action == "nativeTransfer" {
        let (drops, peer) = selection.as_ref().ok_or(DENIED)?;
        let Some(selected) = drops.select(window.clone(), connection, cmd, input, peer).await? else {
            // dropBegin stages locally and has no outgoing adapter command.
            // Its dialog can outlive pause, resize, window handoff or app lock.
            if input["action"] == "dropBegin" {
                let valid = window.state::<AppLock>().require_unlocked().and_then(|_| {
                    recheck(&session.view.lock().unwrap(), connection, window.label(), action, input)
                });
                if let Err(error) = valid {
                    drops.discard_confirmation(connection, window.label(), input);
                    return Err(error);
                }
            }
            return Ok(());
        };
        cmd = selected;
    }
    let queued = window.state::<AppLock>().require_unlocked().and_then(|_| {
        let view = session.view.lock().unwrap();
        recheck(&view, connection, window.label(), action, input)?;
        cmd["connection"] = json!(connection.to_string());
        session.send(cmd)
    });
    if queued.is_err() && action == "nativeTransfer" && input["action"] == "dropCommit"
        && let Some((drops, _)) = selection {
        drops.discard_unsent(connection, window.label(), input);
    }
    queued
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
        let address = view.input["address"].as_str().ok_or(DENIED)?;
        address.parse::<std::net::IpAddr>().map_err(|_| DENIED)?;
        (view.owner.clone(),view.connection_id,transfer::destination(address, view.input.get("label")),
         prepare(&view,&view.owner,"nativeTransfer",&json!({"action":"send"}))?)
    };
    let window=session.app.get_webview_window(&owner).ok_or(DENIED)?;
    let name=std::path::Path::new(list[0].as_str().unwrap()).file_name()
        .and_then(|s|s.to_str()).filter(|s|transfer::safe_text(&json!(s),1024)).ok_or(DENIED)?;
    let selection = if list.len() > 1 { format!("「{name}」等 {} 项", list.len()) } else { format!("「{name}」") };
    let text=format!("将{selection}发送到{peer}？\n对方确认后开始传输。");
    if !tauri::async_runtime::spawn_blocking(move ||window.dialog().message(text)
        .title("发送文件").parent(&window)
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
        Some("power") => "nativePower",
        Some("microphone") => "nativeMicrophone",
        _ => return false,
    };
    cmd["connection"] == view.connection_id.to_string()
        && prepare(view,&view.owner,action,cmd).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_microphone_needs_live_grant_and_never_blocks_mute_on_revocation() {
        let mut view = View {
            owner: "main".into(), ready: true, connection_id: uuid::Uuid::new_v4(),
            input: json!({"config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"extra":{"microphone":true}}})),
            ..Default::default()
        };
        let check = |v: &View, owner: &str, enabled| {
            prepare(v, owner, "nativeMicrophone", &json!({"enabled":enabled}))
        };
        assert!(check(&view, "main", true).is_ok());
        assert!(check(&view, "other", true).is_err());
        view.input["config"]["viewOnly"] = json!(true);
        assert!(check(&view, "main", true).is_err());
        assert!(check(&view, "main", false).is_ok());
        view.input["config"]["viewOnly"] = json!(false);
        view.adapter_grant.as_mut().unwrap()["permissions"]["extra"]["microphone"] = json!(false);
        assert!(check(&view, "main", true).is_err());
        assert!(check(&view, "main", false).is_ok());
    }

    #[test]
    fn drop_begin_rechecks_the_view_after_the_native_dialog() {
        let mut view = View {
            owner: "main".into(), ready: true, connection_id: uuid::Uuid::new_v4(),
            adapter_grant: Some(json!({"permissions":{"extra":{"files":{"toHost":true}}}})),
            ..Default::default()
        };
        let request = json!({"action":"dropBegin"});
        let check = |view: &View, id| recheck(view, id, "main", "nativeTransfer", &request);
        let previous = view.connection_id;
        assert!(check(&view, previous).is_ok());
        view.renew_connection();
        assert!(check(&view, previous).is_err());
        let current = view.connection_id;
        assert!(check(&view, current).is_ok());
        view.adapter_pause = Some(json!({"paused":true}));
        assert!(check(&view, current).is_err());
        view.adapter_pause = None;
        view.ready = false;
        assert!(check(&view, current).is_err());
        view.ready = true;
        view.owner = "popup".into();
        assert!(check(&view, current).is_err());
        view.owner = "main".into();
        view.adapter_grant = None;
        assert!(check(&view, current).is_err());
    }

    #[test]
    fn drop_cancel_still_requires_the_owner_and_live_file_grant() {
        let mut view = View {
            owner: "main".into(), ready: true,
            adapter_grant: Some(json!({"permissions":{"extra":{"files":{"toHost":true}}}})),
            ..Default::default()
        };
        let request = json!({"action":"dropCancel"});
        let cancel = |view: &View, owner: &str| prepare(view, owner, "nativeTransfer", &request);
        assert!(cancel(&view, "main").is_ok());
        assert!(cancel(&view, "popup").is_err());
        view.adapter_pause = Some(json!({"paused":true}));
        assert!(cancel(&view, "main").is_err());
        view.adapter_pause = None;
        view.adapter_grant = Some(json!({"permissions":{"extra":{"files":{"toViewer":true}}}}));
        assert!(cancel(&view, "main").is_err());
    }

    #[test]
    fn power_requires_an_active_owner_and_is_never_an_arbitrary_command() {
        let mut view = View {
            owner: "main".into(), ready: true, input: json!({"config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"input":true,"extra":{"power":true}}})),
            adapter_surfaces: Some(json!({"capabilities":["power"]})), ..Default::default()
        };
        let request = json!({"action":"restart","force":true,"args":"untrusted"});
        let run = |v: &View| prepare(v, "main", "nativePower", &request);
        let mut cmd = run(&view).unwrap();
        assert_eq!(cmd, json!({"type":"power","action":"restart"}));
        assert!(!current(&view, &cmd));
        cmd["connection"] = json!(view.connection_id.to_string());
        assert!(current(&view, &cmd));
        assert!(prepare(&view, "other", "nativePower", &request).is_err());
        view.input["nativeSurfaceId"] = json!("window:x");
        assert!(run(&view).is_err());
        view.input["nativeSurfaceId"] = Value::Null;
        view.adapter_pause = Some(json!({"paused":true}));
        assert!(!current(&view, &cmd));
        view.adapter_pause = None;
        view.input["config"]["viewOnly"] = json!(true);
        assert!(run(&view).is_err());
        view.adapter_power = Some(json!({"state":"pending","requestId":7}));
        let cancel = |n: u32| prepare(&view, "main", "nativePower", &json!({"action":"cancel","requestId":n}));
        assert!(cancel(6).is_err());
        assert!(cancel(7).is_ok());
        view.adapter_power = None;
        view.input["config"]["viewOnly"] = json!(false);
        view.adapter_grant.as_mut().unwrap()["permissions"]["extra"] = json!({});
        assert!(run(&view).is_err());
    }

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
            assert!(event(json!({"type":"displayLayout","screens":[],"curtain":invalid,"revision":1,"available":0})).is_err());
        }
    }

    #[test]
    fn layout_events_require_complete_bounded_metadata_and_do_not_replay_errors() {
        let raw = json!({"type":"displayLayout","screens":[],"curtain":false,
            "revision":u32::MAX,"available":16});
        assert_eq!(event(raw.clone()).unwrap(),raw);
        for key in ["revision", "available", "curtain"] {
            let mut partial = raw.clone();
            partial.as_object_mut().unwrap().remove(key);
            assert!(event(partial).is_err());
        }
        for (key, bad) in [
            ("revision",json!(0)), ("revision",json!(4294967296_u64)), ("revision",json!("1")),
            ("available",json!(-1)), ("available",json!(17)), ("available",json!(true)),
            ("error",json!("invalid\nmessage")),
        ] {
            let mut invalid = raw.clone();
            invalid[key] = bad;
            assert!(event(invalid).is_err());
        }
        let mut failed = raw.clone();
        failed["error"] = json!("布局已变化");
        let reported = event(failed.clone()).unwrap();
        assert_eq!(reported,failed);
        assert_eq!(layout_snapshot(&reported),raw);
    }

    #[test]
    fn layout_edits_require_live_revision_and_enough_free_connectors() {
        let grant = json!({"extra":{"virtualDisplays":true}});
        let mut current = json!({"screens":[],"curtain":false,"revision":3,"available":2});
        let screen = |id: &str, x: i32| json!({"id":id,"width":1280,"height":720,
            "x":x,"y":0,"rotation":0,"dpi":100,"fps":60,"private":false});
        let mut request = json!({"action":"apply","screens":[screen("new:1",0),screen("new:2",1280)]});
        assert!(layout(&grant,Some(&current),&request).is_err());
        request["revision"] = json!(2);
        assert!(layout(&grant,Some(&current),&request).is_err());
        request["revision"] = json!(3);
        assert_eq!(layout(&grant,Some(&current),&request).unwrap()["revision"],3);
        assert!(layout(&grant,None,&request).is_err());
        for capacity in [json!(1),json!(0),Value::Null] {
            current["available"] = capacity;
            assert!(layout(&grant,Some(&current),&request).is_err());
        }
    }

    #[test]
    fn physical_outputs_cannot_be_deleted_or_changed_by_view_only_grants() {
        let mut screen = json!({"id":"display:1","width":1280,"height":720,"x":0,"y":0,
            "rotation":0,"dpi":100,"fps":60,"virtual":false,"private":false,"primary":true});
        let old = json!({"screens":[screen],"available":0,"revision":3,"curtain":false});
        let grant = json!({"extra":{"virtualDisplays":true}});
        let request = |s: Value| json!({"action":"apply","revision":3,"screens":[s]});
        assert!(layout(&grant,Some(&old),&request(screen.clone())).is_ok());
        screen["x"] = json!(1280);
        assert!(layout(&grant,Some(&old),&request(screen.clone())).is_err());
        screen["id"] = json!("new:1");
        assert!(layout(&grant,Some(&old),&request(screen)).is_err());
        assert!(layout(&grant,None,&json!({"action":"read"})).is_ok());
    }
}
