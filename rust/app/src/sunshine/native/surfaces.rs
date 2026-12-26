//! Surface metadata is a scoped inventory, never an arbitrary launch command.
use super::{Session, Value, error, field, hub::Link, json};
use super::super::View;
use std::{collections::{HashMap, HashSet}, sync::Arc};
use tauri::{Emitter, EventTarget};

fn bounded(value: &Value, bytes: usize) -> bool {
    value.as_str().is_some_and(|text| {
        !text.trim().is_empty()
            && text.len() <= bytes
            && !text.chars().any(|c| {
                c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
    })
}

pub(super) fn catalog(mut event: Value) -> Result<Value, String> {
    let bad = "扩展返回的画面列表无效";
    let obj = event.as_object_mut().ok_or(bad)?;
    obj.retain(|k, _| matches!(k.as_str(), "type" | "surfaces" | "capabilities"));
    if let Some(caps) = obj.get("capabilities") {
        let caps = caps.as_array().ok_or(bad)?;
        if caps.len() > 64 || !caps.iter().all(|v| {
            v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 64
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)))
        }) {
            return Err(bad.into());
        }
    }
    let items = obj.get_mut("surfaces").and_then(Value::as_array_mut).ok_or(bad)?;
    if items.len() > 2048 {
        return Err(bad.into());
    }
    let mut seen = HashSet::new();
    for item in items.iter_mut() {
        let launchable = item["kind"] == "app" && item["width"] == 0 && item["height"] == 0;
        if !bounded(&item["id"], 128) || !seen.insert(item["id"].as_str().unwrap().to_owned())
            || !bounded(&item["title"], 512)
            || !matches!(item["kind"].as_str(), Some("display" | "window" | "app"))
            || (!item["parentId"].is_null() && (!bounded(&item["parentId"], 128)
                || item["parentId"] == item["id"]))
            || (!launchable && ["width", "height"].iter().any(|k| {
                !item[*k].is_null() && !item[*k].as_u64().is_some_and(|n| (1..=65535).contains(&n))
            }))
        {
            return Err(bad.into());
        }
        if let Some(icon) = item.get("icon") {
            use base64::{Engine, engine::general_purpose::STANDARD};
            if item["kind"]!="app" || !icon.as_str().is_some_and(|raw| raw.len()==1368
                && STANDARD.decode(raw).is_ok_and(|rgba|rgba.len()==1024)) {
                return Err(bad.into());
            }
        }
        item.as_object_mut().ok_or(bad)?.retain(|k, v| {
            !v.is_null() && matches!(k.as_str(), "kind" | "id" | "title" | "width" | "height" | "parentId" | "icon")
        });
    }
    let index: std::collections::HashMap<_,_> = items.iter()
        .filter_map(|item| item["id"].as_str().map(|key| (key, item))).collect();
    for item in items.iter() {
        let mut next = item["parentId"].as_str();
        let mut remaining = items.len();
        while let Some(id) = next {
            if remaining == 0 { return Err(bad.into()); }
            remaining -= 1;
            let parent = index.get(id).ok_or(bad)?;
            if item["kind"] != "window" || parent["kind"] == "display" { return Err(bad.into()); }
            next = parent["parentId"].as_str();
        }
    }
    Ok(event)
}

fn usable(view: &View) -> bool {
    !view.stopped && view.adapter_grant.is_some()
        && !view.adapter_pause.as_ref().is_some_and(|p| p["paused"] == true)
}

pub(super) fn lookup<'a>(view: &'a View, id: &str) -> Option<&'a Value> {
    if !usable(view) { return None; }
    view.adapter_surfaces.as_ref()?["surfaces"].as_array()?.iter().find(|v| v["id"] == id)
}

fn app_control_granted(view: &View) -> bool {
    view.input["config"]["viewOnly"] == false
        && view.adapter_grant.as_ref().is_some_and(|g| g["permissions"]["input"] == true
            && g["permissions"]["extra"]["applications"] == true)
        && view.adapter_surfaces.as_ref().and_then(|v| v["capabilities"].as_array())
            .is_some_and(|caps| caps.iter().any(|s| s == "window"))
}

pub(in crate::sunshine) fn openable<'a>(view: &'a View, id: &str) -> Option<&'a Value> {
    let target = lookup(view,id)?;
    if (id.starts_with("app:") || target["kind"] == "app")
        && !(id.starts_with("app:") && target["kind"] == "app" && (view.ready || view.input["nativeCatalog"] == true) && app_control_granted(view)) {
        return None;
    }
    Some(target)
}

fn supports(view: &View, feature: &str) -> bool {
    view.adapter_surfaces.as_ref().and_then(|v| v["capabilities"].as_array())
        .is_some_and(|caps| caps.iter().any(|s| s == feature))
}

pub(super) fn opening<'a>(view: &'a View, id: &str, new_instance: bool) -> Option<&'a Value> {
    let target = openable(view, id)?;
    if new_instance && (target["kind"] != "app" || !supports(view, "newInstance")) {
        return None;
    }
    Some(target)
}

fn valid_display_id(id: &Value) -> bool {
    id.as_str().and_then(|s| s.strip_prefix("display:"))
        .is_some_and(|s| !s.starts_with('0') && s.bytes().all(|b|b.is_ascii_digit())
            && matches!(s.parse::<u8>(), Ok(1..=16)))
}

pub(super) fn state(mut event: Value) -> Option<Value> {
    if !valid_display_id(&event["display"])
        || !matches!(event["dpi"].as_u64(), Some(48..=960))
        || !["x","y"].iter().all(|&k|event[k].as_i64().is_some_and(|v|v.unsigned_abs()<=65535))
        || !["width","height"].iter().all(|&k|matches!(event[k].as_u64(),Some(1..=32768)))
        || !["foreground","minimized","maximized","popup"].iter().all(|&k|event[k].is_boolean())
    {
        return None;
    }
    event.as_object_mut()?.retain(|k,_| matches!(k.as_str(),"display"|"x"|"y"|"width"|"height"
        |"dpi"|"foreground"|"minimized"|"maximized"|"popup"));
    Some(event)
}

fn window_allowed(view: &View, action: &Value) -> bool {
    let Some(id) = view.input["nativeSurfaceId"].as_str() else { return false };
    let Some(target) = lookup(view,id) else { return false };
    // Restoring a bound, minimized application is what allows WGC to
    // deliver the first picture. Never extend this to launch or other input.
    let minimized = view.adapter_window.as_ref().is_some_and(|event|
        event["windowState"]["minimized"] == true);
    let actionable = if minimized { action == "restore" } else { view.ready };
    actionable && app_control_granted(view) && matches!(target["kind"].as_str(), Some("app" | "window"))
}

pub(super) fn still_owns_window(view: &View, cmd: &Value) -> bool {
    window_allowed(view, &cmd["action"]) && cmd["connection"] == view.connection_id.to_string()
}

pub(in crate::sunshine) fn window(
    session: &Session, caller: &str, input: &Value,
) -> Result<(), String> {
    let view = session.view.lock().unwrap();
    if caller != view.owner || !window_allowed(&view, &input["action"]) {
        return Err("请在已授权控制的应用窗口中操作".into());
    }
    let mut cmd = json!({"type":"window","connection":view.connection_id.to_string()});
    match input["action"].as_str() {
        Some("activate" | "minimize" | "maximize" | "restore" | "close") => {
            cmd["action"] = input["action"].clone();
        }
        Some("resize") if ["width", "height"].iter()
            .all(|k| input[*k].as_u64().is_some_and(|n| (64..=8192).contains(&n))) => {
            cmd["action"] = json!("resize");
            cmd["width"] = input["width"].clone();
            cmd["height"] = input["height"].clone();
        }
        Some("place") if supports(&view,"windowPlacement") && valid_display_id(&input["display"])
            && input["display"].as_str().and_then(|s|lookup(&view,s)).is_some_and(|d|d["kind"]=="display")
            && ["x","y"].iter().all(|&k|input[k].as_i64().is_some_and(|n|n.unsigned_abs()<=65535))
            && ["width","height"].iter().all(|&k|matches!(input[k].as_u64(),Some(64..=8192))) => {
            for key in ["action","display","x","y","width","height"] {
                cmd[key] = input[key].clone();
            }
        }
        _ => return Err("无效的窗口操作或尺寸".into()),
    }
    drop(view);
    if !super::activity::foreground(session) { return Err("请先激活应用窗口".into()); }
    session.send(cmd)
}

/// Only a live view of the same saved target in this workspace can sponsor
/// a new view. Neither vault synchronization nor popup restoration may turn
/// a stale child into a fresh, unscoped desktop connection.
pub(in crate::sunshine) fn parent(
    sessions: &HashMap<String, Arc<Session>>, input: &Value, root: &str,
) -> Result<Option<Link>, String> {
    if input["nativeParentSessionId"].is_null() && input["nativeSurfaceId"].is_null() {
        return Ok(None);
    }
    let parent_id = field(input, "nativeParentSessionId")?;
    let id = field(input, "nativeSurfaceId")?;
    let stale = "原连接或画面已失效，请刷新后重试";
    let parent = sessions.get(parent_id).ok_or(stale)?;
    if parent.root != root || input["sessionId"] == parent_id || parent.adapter.is_none() {
        return Err(stale.into());
    }
    let view = parent.view.lock().unwrap();
    let target = opening(&view, id, input["nativeNewInstance"] == true).ok_or(stale)?;
    if ["hostId", "nativePluginId", "address", "port"].iter()
        .any(|&k| view.input[k] != input[k])
        || !input["nativeExpectedTitle"].is_null() && (target["kind"] != "app" || target["title"] != input["nativeExpectedTitle"])
        || !input["nativeExpectedPeer"].is_null()
            && !view.adapter_grant.as_ref().is_some_and(|g| g["peerId"] == input["nativeExpectedPeer"])
        || view.input["config"]["viewOnly"] == true && input["config"]["viewOnly"] != true
    {
        return Err(stale.into());
    }
    Ok(Some(view.adapter_link.clone().ok_or(stale)?))
}

/// Following a launch may open a new window, never an executable or a display.
pub(super) struct Follow {
    at: std::time::Instant,
    existing: HashSet<String>,
}

impl Follow {
    pub(super) fn begin(view: &View) -> Option<Self> {
        if !view.ready || view.input["nativePluginId"] != "terndock.remote" || !app_control_granted(view) {
            return None;
        }
        let source = lookup(view, view.input["nativeSurfaceId"].as_str()?)?;
        if !matches!(source["kind"].as_str(), Some("app" | "window")) { return None; }
        let existing = view.adapter_surfaces.as_ref()?["surfaces"].as_array()?.iter()
            .filter_map(|s| s["id"].as_str().map(str::to_owned)).collect();
        Some(Self { at:std::time::Instant::now(), existing })
    }

    fn allows(&self, view: &View, id: &str) -> bool {
        if self.at.elapsed().as_secs() >= 45 || self.existing.contains(id) || !id.starts_with("window:")
            || !view.ready || !app_control_granted(view) { return false; }
        let Some(window) = lookup(view,id) else { return false };
        let Some(parent) = window["parentId"].as_str() else { return false };
        window["kind"] == "window" && parent.starts_with("app:") && self.existing.contains(parent)
            && lookup(view,parent).is_some_and(|app| app["kind"] == "app")
    }

    pub(super) fn open(self, session: &Session, id: &str) {
        let owner = {
            let view = session.view.lock().unwrap();
            if !self.allows(&view,id) { return; }
            view.owner.clone()
        };
        let _ = dispatch(session, &owner, Some(id), &Value::Null);
    }
}

pub(in crate::sunshine) fn dispatch(
    session: &Session, caller: &str, requested: Option<&str>, input: &Value,
) -> Result<(), String> {
    let view = session.view.lock().unwrap();
    // The main shell receives the same catalog as the detached owner.
    // Bind choices made in that catalog to the exact granted peer.
    let peer = view.adapter_grant.as_ref().map(|g| &g["peerId"]);
    let from_catalog = input["catalogPeer"].is_string() && peer == Some(&input["catalogPeer"]);
    let shell = caller == "main" && caller == session.root
        && (from_catalog || requested.is_some_and(|id| id.starts_with("app:")));
    if (caller != view.owner && !shell) || !usable(&view)
        || (!input["catalogPeer"].is_null() && !from_catalog) {
        return Err("请在已授权的当前窗口中操作".into());
    }
    let Some(id) = requested else {
        return session.send(json!({"type":"discover"}));
    };
    let new_instance = input["newInstance"] == true;
    let target = opening(&view, id, new_instance).ok_or("画面已失效或应用未获授权，请刷新后重试")?;
    if !input["expectedPeer"].is_null() && (peer != Some(&input["expectedPeer"])
        || target["kind"] != "app" || target["title"] != input["expectedTitle"]) {
        return Err("远程设备或应用已变化，请重新确认收藏。".into());
    }
    let event = json!({
        "type":"openNativeSurface", "sessionId":session.id,
        "hostId":session.host_id, "id":id, "surface":target, "newInstance":new_instance,
        "peerId":peer, "viewOnly":view.input["config"]["viewOnly"] == true
    });
    drop(view);
    session.app.emit_to(EventTarget::webview_window(&session.root), "terndock:sunshine", event)
        .map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_is_bounded_unique_and_contains_no_peer_commands() {
        let item = json!({"id":"app:1","title":"Editor","kind":"app","command":"do not relay"});
        let data = catalog(json!({"type":"surfaces","surfaces":[item],"token":"secret"})).unwrap();
        assert!(data["token"].is_null());
        assert!(data["surfaces"][0]["command"].is_null());
        assert!(catalog(json!({"surfaces":[item,item]})).is_err());
        assert!(catalog(json!({"surfaces":[item],"capabilities":["bad name"]})).is_err());
        for (key, bad) in [("title", json!("\u{202e}spoof")), ("kind", json!("unknown")),
                            ("id", json!(" ")), ("parentId", json!("app:1")), ("width", json!(-1))] {
            let mut v = item.clone();
            v[key] = bad;
            assert!(catalog(json!({"surfaces":[v]})).is_err());
        }
    }

    #[test]
    fn only_exact_16px_app_icons_are_renderable() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let icon = STANDARD.encode([91u8; 1024]);
        let mut app = json!({"kind":"app","title":"Editor","id":"app:1","icon":icon});
        let clean = catalog(json!({"surfaces":[app]})).unwrap();
        assert_eq!(clean["surfaces"][0]["icon"], icon);
        app["kind"] = json!("window");
        assert!(catalog(json!({"surfaces":[app]})).is_err());
        app["kind"] = json!("app");
        app["icon"] = json!(STANDARD.encode([91u8; 1025]));
        assert!(catalog(json!({"surfaces":[app]})).is_err());
    }

    #[test]
    fn apps_can_be_unlaunched_but_window_parents_must_be_acyclic() {
        let source = json!({"id":"app:x","kind":"app","title":"Editor","width":0,"height":0});
        let child = json!({"id":"window:1","kind":"window","title":"Find","parentId":"app:x"});
        assert!(catalog(json!({"surfaces":[source,child]})).is_ok());
        assert!(catalog(json!({"surfaces":[child]})).is_err());
        let parent = json!({"id":"app:x","kind":"window","title":"Editor","parentId":"window:1"});
        assert!(catalog(json!({"surfaces":[parent,child]})).is_err());
    }

    #[test]
    fn launching_favorites_requires_live_control_and_window_capability() {
        let mut view = View {
            ready:true,
            input: json!({"config":{"viewOnly":false}}),
            adapter_grant: Some(json!({"permissions":{"input":true,"extra":{"applications":true}}})),
            adapter_surfaces:Some(json!({"surfaces":[{"id":"app:x","kind":"app"}]})),
            ..View::default()
        };
        assert!(openable(&view,"app:x").is_none());
        view.adapter_surfaces.as_mut().unwrap()["capabilities"]=json!(["window"]);
        assert!(openable(&view,"app:x").is_some());
        assert!(opening(&view,"app:x",true).is_none());
        view.adapter_surfaces.as_mut().unwrap()["capabilities"]=json!(["window","newInstance"]);
        assert!(opening(&view,"app:x",true).is_some());
        view.ready = false;
        assert!(openable(&view, "app:x").is_none());
        view.input["nativeCatalog"] = json!(true);
        assert!(openable(&view, "app:x").is_some());
        view.input["config"]["viewOnly"]=json!(true);
        assert!(openable(&view,"app:x").is_none());
        assert!(opening(&view,"app:x",true).is_none());
    }

    #[test]
    fn follow_never_launches_an_executable_or_reopens_a_known_window() {
        let mut view = View {
            ready:true,
            input:json!({"nativePluginId":"terndock.remote","nativeSurfaceId":"app:s","config":{"viewOnly":false}}),
            adapter_grant:Some(json!({"permissions":{"input":true,"extra":{"applications":true}}})),
            adapter_surfaces:Some(json!({"capabilities":["window"],"surfaces":[
                {"id":"app:s","kind":"app"},{"id":"app:g","kind":"app"},
                {"id":"window:a","parentId":"app:g","kind":"window"}]})),
            ..View::default()
        };
        let pending = Follow::begin(&view).unwrap();
        assert!(!pending.allows(&view,"window:a"));
        assert!(!pending.allows(&view,"app:g"));
        assert!(!pending.allows(&view,"window:b"));
        view.adapter_surfaces.as_mut().unwrap()["surfaces"].as_array_mut().unwrap()
            .push(json!({"id":"window:b","parentId":"app:g","kind":"window"}));
        assert!(pending.allows(&view,"window:b"));
        view.adapter_pause=Some(json!({"paused":true}));
        assert!(!pending.allows(&view,"window:b"));
    }

    #[test]
    fn only_the_bound_minimized_window_can_restore_before_the_first_frame() {
        let mut view = View {
            ready:false,
            input:json!({"nativeSurfaceId":"app:x","config":{"viewOnly":false}}),
            adapter_grant:Some(json!({"permissions":{"input":true,"extra":{"applications":true}}})),
            adapter_surfaces:Some(json!({"capabilities":["window"],"surfaces":[{"id":"app:x","kind":"app"}]})),
            ..View::default()
        };
        let restore=json!({"connection":view.connection_id.to_string(),"action":"restore"});
        assert!(!still_owns_window(&view,&restore));
        view.adapter_window=Some(json!({"windowState":{"minimized":true}}));
        assert!(still_owns_window(&view,&restore));
        assert!(!window_allowed(&view,&json!("close")));
        assert!(openable(&view,"app:x").is_none());
        view.adapter_pause=Some(json!({"paused":true}));
        assert!(!still_owns_window(&view,&restore));
        view.adapter_pause=None;
        view.input["config"]["viewOnly"]=json!(true);
        assert!(!still_owns_window(&view,&restore));
    }

    #[test]
    fn window_reports_are_geometry_only_and_bound_to_a_valid_screen() {
        let item = json!({"display":"display:1","x":-20,"y":40,"width":1920,"height":1080,"dpi":144,
            "popup":false,"minimized":true,"maximized":false,"foreground":false,"action":"close","peerId":"bad"});
        let clean = state(item.clone()).unwrap();
        assert_eq!(clean["minimized"],true);
        assert!(clean.get("action").is_none() && clean.get("peerId").is_none());
        for (key, bad) in [("dpi",json!(0)),("display",json!("display:01")),
            ("popup",json!(1)),("height",json!(0)),("x",json!(65536))] {
            let mut copy = item.clone();
            copy[key]=bad;
            assert!(state(copy).is_none());
        }
    }

    #[test]
    fn advertised_targets_are_unavailable_during_pause_or_after_teardown() {
        let mut view = View {
            adapter_surfaces: Some(json!({"surfaces":[{"id":"window:1"}]})),
            ..View::default()
        };
        assert!(lookup(&view, "window:1").is_none());
        view.adapter_grant = Some(json!({}));
        assert!(lookup(&view, "window:1").is_some());
        assert!(lookup(&view, "window:2").is_none());
        view.adapter_pause = Some(json!({"paused":true}));
        assert!(lookup(&view, "window:1").is_none());
        view.adapter_pause = None;
        view.stopped = true;
        assert!(lookup(&view, "window:1").is_none());
    }
}
