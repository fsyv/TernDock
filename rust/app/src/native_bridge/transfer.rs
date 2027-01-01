//! Selection is a native operation. The WebView names an existing offer; it
//! cannot specify a path for the adapter to read, execute or write.
use super::{Packet, Value, json};
use std::collections::VecDeque;
use tauri::WebviewWindow;
use tauri_plugin_dialog::DialogExt;
mod drops;
pub(crate) use drops::Drops;

const INVALID: &str = "传输请求无效或已失效，请重新选择";
const DENIED: &str = "当前连接未授权此传输方向";

// Match mergeTransfers in domain/nativeWorkspace.ts. Display-only terminal
// rows must never be considered by authorize(), even on a window handoff.
const HISTORY: usize = 8;
#[derive(Default, Clone)]
pub(crate) struct Transfers {
    active: [Option<Value>; 2],
    history: VecDeque<Value>,
}

pub(crate) fn valid_result(result: &Value) -> bool {
    matches!(result.as_str(), Some("sent" | "received" | "declined" | "peerDeclined"
        | "withdrawn" | "peerWithdrew" | "cancelled" | "peerCancelled" | "interrupted"
        | "expired" | "failed" | "tooMany" | "tooLarge" | "readDenied" | "changed"
        | "unsafe" | "unreadable" | "nameConflict" | "diskFull"))
}

fn permission(grant: &Value, host: bool, incoming: bool, image: bool) -> bool {
    let feature = if image { "images" } else { "files" };
    let direction = if host == incoming { "toHost" } else { "toViewer" };
    grant["extra"][feature][direction] == true
}

fn valid_id(v: &Value) -> bool {
    v.as_u64().is_some_and(|id| id > 0 && u32::try_from(id).is_ok())
}

pub(crate) fn safe_text(v: &Value, max: usize) -> bool {
    v.as_str().is_some_and(|s| s.len() <= max && !s.chars().any(|c|
        c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')))
}

/// Use the saved local host label, never the title of a remote window.
pub(crate) fn destination(address: &str, local_label: Option<&Value>) -> String {
    let ip = address.parse::<std::net::IpAddr>().ok();
    if ip.is_some_and(|address| address.is_loopback()) { return "本机".into(); }
    if let Some(label) = local_label.filter(|label| safe_text(label, 192))
        .and_then(Value::as_str).map(str::trim)
        .filter(|label| !label.is_empty() && label.parse::<std::net::IpAddr>().is_err()) {
        return format!("「{label}」");
    }
    ip.map(|address| address.to_string()).unwrap_or_else(|| "当前已授权设备".into())
}

pub(crate) fn event(mut value: Value) -> Result<Value, String> {
    if value["type"] != "transfer" || !valid_id(&value["id"]) || !value["incoming"].is_boolean()
        || !matches!(value["kind"].as_str(), Some("file" | "image"))
        || (!value["result"].is_null() && !valid_result(&value["result"]))
        || !matches!(value["state"].as_str(), Some("preparing" | "offered" | "sending" | "receiving"
            | "paused" | "resuming" | "complete" | "failed" | "cancelled"))
        || (value["state"]=="paused" && (!value["localHold"].is_boolean() || !value["peerHold"].is_boolean()))
        || !safe_text(&value["name"], 1024)
        || value.get("folder").is_some_and(|v| !v.is_null() && !v.is_boolean())
        || value.get("entries").is_some_and(|v| !v.is_null() && !v.as_u64().is_some_and(|n| u32::try_from(n).is_ok()))
        || ["size","done"].iter().any(|k| value[*k].as_u64().is_none_or(|n| n > (1u64 << 53) - 1))
    {
        return Err(INVALID.into());
    }
    if !value["error"].is_null() && !safe_text(&value["error"], 1024) {
        value["error"] = json!("传输失败，请稍后重试");
    }
    // Older adapters can report a conflict without supporting an alternate
    // name. Only a failed incoming file can grant this one local action.
    let can_keep_both = value["incoming"] == true && value["kind"] == "file"
        && value["state"] == "failed" && value["result"] == "nameConflict"
        && value["canKeepBoth"] == true;
    let remaining = value["remaining"].as_u64().filter(|count|
        value["incoming"] == false && value["kind"] == "file" && value["state"] != "complete"
        && (1..=2048).contains(count));
    let copied = value["copied"] == true && value["incoming"] == true && value["kind"] == "file"
        && value["state"] == "complete" && value["result"] == "received" && value["error"].is_null();
    value.as_object_mut().unwrap().retain(|k,v| !v.is_null() && matches!(k.as_str(),
        "type" | "id" | "incoming" | "state" | "kind" | "name" | "size" | "done" | "error"
            | "folder" | "entries" | "localHold" | "peerHold" | "result"));
    if can_keep_both { value["canKeepBoth"] = json!(true); }
    if let Some(count) = remaining { value["remaining"] = json!(count); }
    if copied { value["copied"] = json!(true); }
    Ok(value)
}

impl Transfers {
    pub(crate) fn record(&mut self, event: &Value) {
        let index = usize::from(event["incoming"] == true);
        self.history.retain(|old| old["id"] != event["id"] || old["incoming"] != event["incoming"]);
        if matches!(event["state"].as_str(), Some("complete" | "cancelled")) {
            if self.active[index].as_ref().is_some_and(|v| v["id"] == event["id"]) {
                self.active[index] = None;
            }
            if self.history.len() >= HISTORY { self.history.pop_front(); }
            self.history.push_back(event.clone());
        } else {
            self.active[index] = Some(event.clone());
        }
    }

    pub(crate) fn dismiss_review(&mut self) {
        if let Some(offer) = self.active[1].as_mut().and_then(Value::as_object_mut) {
            offer.remove("reviewId");
        }
    }

    pub(crate) fn clear_pending(&mut self) {
        self.active = [None, None];
    }

    pub(crate) fn pending(&self) -> impl Iterator<Item = &Value> {
        self.active.iter().flatten()
    }

    pub(crate) fn replay(&self) -> impl Iterator<Item = &Value> {
        // The UI prepends updates. Replay completed items oldest first, then
        // both active directions so a new window restores their actions.
        self.history.iter().chain(self.pending())
    }

    pub(crate) fn authorize(&self, grant: &Value, host: bool, requested: &Value) -> Result<Value,String> {
        let action = requested["action"].as_str().ok_or(INVALID)?;
        if self.active[0].as_ref().is_some_and(|v|v["state"]!="failed")
            && (action.starts_with("send") || action.starts_with("drop") && action != "dropCancel") {
            return Err("已有文件正在发送，请完成后重试".into());
        }
        let mut result = json!({"type":"transfer","action":action});
        let (incoming, image) = match action {
            "send" | "sendFolder" | "sendClipboardFiles" | "dropBegin" | "dropChunk"
                | "dropCommit" | "dropCancel" => (false,false),
            "sendImage" => (false,true),
            _ => {
                let slot = self.pending().find(|v| v["id"] == requested["id"]).ok_or(INVALID)?;
                result["id"] = slot["id"].clone();
                let incoming = slot["incoming"] == true;
                let image = slot["kind"] == "image";
                let offered = matches!(slot["state"].as_str(), Some("offered" | "failed"));
                match action {
                    "accept" | "acceptCopy" if incoming && !image && offered => (),
                    "acceptKeepBoth" if incoming && !image && slot["state"] == "failed"
                        && slot["result"] == "nameConflict" && slot["canKeepBoth"] == true => (),
                    "pause" if !image && matches!(slot["state"].as_str(),Some("receiving"|"sending")) => (),
                    "resume" if !image && slot["state"]=="paused" && slot["localHold"]==true => (),
                    "acceptImage" if incoming && image && slot["state"] == "offered" => (),
                    "retry" | "acceptImage" if image && slot["state"] == "failed" => {
                        return Err(if incoming {
                            "图片接收失败，请让对方重新发送"
                        } else {
                            "图片发送失败，请重新复制图片并点击「发送剪贴板图片」"
                        }.into());
                    }
                    "retry" if !image && !incoming && slot["state"] == "failed" => (),
                    "retry" if incoming && !image && offered
                        && slot["done"].as_u64().is_some_and(|n| n > 0) => (),
                    "reject" if incoming && offered => return Ok(result),
                    "cancel" => return Ok(result),
                    _ => return Err(INVALID.into()),
                }
                (incoming, image)
            }
        };
        if !permission(grant, host, incoming, image) { return Err(DENIED.into()); }
        Ok(result)
    }
}

/// Called outside all session locks. The caller must re-check ownership,
/// connection generation and offer after the blocking platform picker returns.
pub(crate) async fn choose(window: WebviewWindow, mut cmd: Value) -> Result<Option<Value>, String> {
    if !window.is_focused().unwrap_or(false) {
        return Err("请在当前窗口发起文件操作".into());
    }
    let action = cmd["action"].as_str().ok_or(INVALID)?.to_owned();
    if !matches!(action.as_str(), "send" | "sendFolder" | "accept" | "acceptCopy" | "acceptKeepBoth" | "add") { return Ok(Some(cmd)); }
    tauri::async_runtime::spawn_blocking(move || {
        let dialog = window.dialog().file().set_parent(&window);
        match action.as_str() {
            "send" => {
                let Some(list) = dialog.set_title("选择要发送的文件").blocking_pick_files() else {
                    return Ok(None);
                };
                if list.len() > 2048 { return Err("一次最多发送 2048 项，请分批选择文件。".to_owned()); }
                if list.is_empty() { return Ok(None); }
                let paths: Vec<_> = list.into_iter().map(|v| v.into_path().map_err(|_| INVALID))
                    .collect::<Result<_,_>>()?;
                cmd["paths"] = serde_json::to_value(paths).map_err(|_| INVALID)?;
            }
            "sendFolder" => {
                let Some(selected) = dialog.set_title("选择要发送的文件夹").blocking_pick_folder() else {
                    return Ok(None);
                };
                cmd["action"] = json!("send");
                cmd["paths"] = serde_json::to_value([selected.into_path().map_err(|_| INVALID)?])
                    .map_err(|_| INVALID)?;
            }
            "accept" | "acceptCopy" | "acceptKeepBoth" => {
                let title = if action == "acceptKeepBoth" {
                    "选择接收文件夹，重名时自动编号"
                } else { "选择接收文件夹" };
                let Some(selected) = dialog.set_title(title).blocking_pick_folder() else {
                    return Ok(None);
                };
                cmd["directory"] = serde_json::to_value(selected.into_path().map_err(|_| INVALID)?)
                    .map_err(|_| INVALID)?;
            }
            "add" => {
                let Some(selected) = dialog.set_title("选择允许远程打开的应用（可多选）")
                    .add_filter("应用程序", &["exe"]).blocking_pick_files() else { return Ok(None) };
                if selected.is_empty() { return Ok(None) }
                let paths = selected.into_iter().map(|p| p.into_path().map_err(|_| INVALID)).collect::<Result<Vec<_>,_>>()?;
                if paths.iter().any(|path| !path.is_absolute() || !path.is_file()
                    || !path.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe"))) {
                    return Err("请选择本机应用程序".to_owned());
                }
                cmd["paths"] = serde_json::to_value(paths).map_err(|_| INVALID)?;
            }
            _ => return Err(INVALID.into()),
        }
        Packet::json(&cmd)?;
        Ok(Some(cmd))
    }).await.map_err(|_| "无法打开文件选择器".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_sibling_send_does_not_block_rolling_back_an_unsubmitted_drop() {
        let mut state = Transfers::default();
        state.record(&json!({"id":7,"incoming":false,"state":"sending","kind":"file"}));
        let grant = json!({"extra":{"files":{"toHost":true}}});
        let cancel = json!({"action":"dropCancel"});
        assert!(state.authorize(&grant, false, &cancel).is_ok());
        assert!(state.authorize(&grant, true, &cancel).is_err());
        assert!(state.authorize(&grant, false, &json!({"action":"dropCommit"})).is_err());
    }

    #[test]
    fn queue_counts_and_clipboard_receipts_are_local_and_directional() {
        let mut report = json!({"type":"transfer","id":1,"name":"doc","size":1,"done":1,
            "incoming":false,"kind":"file","state":"sending","remaining":2,"copied":true});
        let clean = event(report.clone()).unwrap();
        assert_eq!(clean["remaining"],2);
        assert!(clean.get("copied").is_none());
        report["state"] = json!("complete");
        report["result"] = json!("received");
        report["incoming"] = json!(true);
        let clean = event(report.clone()).unwrap();
        assert_eq!(clean["copied"],true);
        assert!(clean.get("remaining").is_none());
        report["error"] = json!("copy failed");
        assert!(event(report).unwrap().get("copied").is_none());
    }

    #[test]
    fn local_save_failures_reach_the_view_without_the_destination_path() {
        for result in ["nameConflict", "diskFull"] {
            let clean = event(json!({"type":"transfer","id":1,"name":"a","size":6,"done":0,
                "incoming":true,"kind":"file","state":"failed","result":result,
                "directory":"private"})).unwrap();
            assert_eq!(clean["result"], result);
            assert!(clean.get("directory").is_none());
        }
    }

    #[test]
    fn keep_both_requires_a_supported_conflict_and_current_receive_permission() {
        let mut state = Transfers::default();
        let grant = json!({"extra":{"files":{"toViewer":true}}});
        let request = json!({"action":"acceptKeepBoth","id":1,"directory":"untrusted","canKeepBoth":true});
        let mut offer = json!({"type":"transfer","id":1,"name":"a","size":6,"done":0,
            "incoming":true,"kind":"file","state":"failed","result":"nameConflict"});
        state.record(&event(offer.clone()).unwrap());
        assert!(state.authorize(&grant, false, &request).is_err());
        offer["canKeepBoth"] = json!(true);
        state.record(&event(offer.clone()).unwrap());
        assert!(state.authorize(&grant, true, &request).is_err());
        assert_eq!(state.authorize(&grant, false, &request).unwrap(),
            json!({"type":"transfer","action":"acceptKeepBoth","id":1}));
        offer["result"] = json!("diskFull");
        state.record(&event(offer).unwrap());
        assert!(state.authorize(&grant, false, &request).is_err());
    }

    #[test]
    fn window_replay_keeps_bounded_receipts_but_never_actionable_paths_or_tickets() {
        let mut transfers = Transfers::default();
        let grant = json!({"extra":{"files":{"toViewer":true}}});
        let pending = json!({"id":24,"incoming":true,"kind":"file","state":"offered"});
        transfers.record(&pending);
        for id in 1..=10 {
            let mut receipt = json!({"id":id, "incoming":false, "type":"transfer", "name":"f",
                "kind":"file","size":8,"done":0,"state":"cancelled","result":"peerDeclined",
                "directory":"private","token":"secret","paths":["local"]});
            let clean = event(receipt.clone()).unwrap();
            assert_eq!(clean["result"],"peerDeclined");
            assert!(["directory","token","paths"].iter().all(|key| clean.get(*key).is_none()));
            transfers.record(&clean);
            transfers.record(&clean);
            receipt["result"] = json!("free-form peer text");
            assert!(event(receipt).is_err());
        }
        let snapshot = transfers.clone();
        let order: Vec<_> = snapshot.replay().map(|e| e["id"].as_u64().unwrap()).collect();
        assert_eq!(order, [3,4,5,6,7,8,9,10,24]);
        assert_eq!(snapshot.pending().count(),1);
        assert!(snapshot.authorize(&grant,false,&json!({"action":"accept","id":24})).is_ok());
        assert!(snapshot.authorize(&grant,false,&json!({"action":"cancel","id":10})).is_err());
        let mut finished = pending;
        finished["state"]=json!("complete");
        transfers.record(&finished);
        assert_eq!(transfers.pending().count(),0);
        assert_eq!(transfers.replay().count(),HISTORY);
        assert!(transfers.authorize(&grant,false,&json!({"action":"accept","id":24})).is_err());
        assert_eq!(Transfers::default().replay().count(),0);
    }

    #[test]
    fn failed_images_require_a_new_send_and_offer_but_files_can_retry() {
        let grant = json!({"extra":{"images":{"toHost":true,"toViewer":true},"files":{"toHost":true}}});
        let mut state = Transfers::default();
        state.record(&json!({"id":3,"incoming":false,"state":"failed","kind":"image"}));
        let retry = json!({"action":"retry","id":3});
        assert!(state.authorize(&grant,false,&retry).unwrap_err().contains("重新复制"));
        assert!(state.authorize(&grant,false,&json!({"action":"sendImage"})).is_ok());
        state.record(&json!({"id":4,"incoming":true,"state":"failed","kind":"image"}));
        for action in ["acceptImage","retry"] {
            assert!(state.authorize(&grant,false,&json!({"action":action,"id":4}))
                .unwrap_err().contains("对方重新发送"));
        }
        state.record(&json!({"id":6,"incoming":true,"state":"offered","kind":"image"}));
        assert!(state.authorize(&grant,false,&json!({"action":"acceptImage","id":6})).is_ok());
        state.record(&json!({"id":5,"incoming":false,"state":"failed","kind":"file"}));
        assert!(state.authorize(&grant,false,&json!({"action":"retry","id":5})).is_ok());
    }

    #[test]
    fn directions_are_relative_to_host_and_paths_never_come_from_the_webview() {
        let grant = json!({"extra":{"files":{"toHost":true, "toViewer":false}}});
        let mut state = Transfers::default();
        let send = json!({"action":"send","paths":["untrusted"]});
        assert!(state.authorize(&grant, true, &send).is_err());
        assert!(state.authorize(&grant, false, &send).unwrap()["paths"].is_null());
        let folder = json!({"action":"sendFolder","paths":["untrusted"]});
        assert!(state.authorize(&grant,false,&folder).unwrap()["paths"].is_null());
        assert!(state.authorize(&grant,true,&folder).is_err());
        let offer = json!({"id":23,"incoming":true,"state":"offered","kind":"file"});
        state.record(&offer);
        let retry = json!({"id":23,"action":"retry"});
        assert!(state.authorize(&grant,true,&retry).is_err());
        let mut partial = offer.clone();
        partial["done"] = json!(42);
        state.record(&partial);
        assert!(state.authorize(&grant,true,&retry).is_ok());
        let copy = json!({"id":23,"action":"acceptCopy","directory":"injected"});
        assert!(state.authorize(&grant,true,&copy).unwrap()["directory"].is_null());
        assert!(state.authorize(&grant,false,&copy).is_err());
        let paused=json!({"id":23,"incoming":true,"state":"paused","kind":"file","localHold":false,"peerHold":true});
        state.record(&paused);
        let resume=json!({"id":23,"action":"resume"});
        assert!(state.authorize(&grant,true,&resume).is_err());
        let mut local=paused;
        local["localHold"]=json!(true);
        state.record(&local);
        assert!(state.authorize(&grant,true,&resume).is_ok());
        assert!(state.authorize(&grant,false,&resume).is_err());
        state.record(&partial);
        let cmd = json!({"id":23,"action":"accept","directory":"injected"});
        assert!(state.authorize(&grant, true, &cmd).unwrap()["directory"].is_null());
        assert!(state.authorize(&grant, false, &cmd).is_err());
        state.record(&json!({"id":23,"incoming":true,"state":"cancelled"}));
        assert!(state.authorize(&grant, true, &cmd).is_err());
    }
}
