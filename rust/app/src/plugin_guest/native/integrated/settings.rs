//! Extra Host actions never accept renderer paths, arbitrary launch commands,
//! unlisted audio endpoints or transfer IDs from a different sharing session.
use super::*;
use crate::native_bridge::{transfer::{self, Transfers, safe_text}, valid_grant};
use tauri::WebviewWindow;

const INVALID: &str = "共享对象或设备已变化，请刷新后重试";
const CLOSED: &str = "请先打开共享设置并确认当前设备";
const UNSUPPORTED: &str = "请先启用支持该功能的扩展";

#[derive(Default)]
pub(super) struct Settings {
    instance: Uuid,
    connection: Uuid,
    sharing: Option<Value>,
    connected_snapshot: bool,
    transfers: Transfers,
    drops: transfer::Drops,
    power: Option<Value>,
    devices: Option<Value>,
    apps: Option<Value>,
    discovery: Option<Value>,
    paused: bool,
}

impl Settings {
    pub(super) fn new() -> Self {
        Self { instance: Uuid::new_v4(), connection: Uuid::new_v4(), ..Self::default() }
    }

    pub(super) fn reset(&mut self) {
        self.connection = Uuid::new_v4();
        self.sharing = None;
        self.power = None;
        self.paused = true;
        self.transfers = Transfers::default();
        self.drops = transfer::Drops::default();
    }

    pub(super) fn can_review(&self, event: &Value) -> bool {
        self.sharing.is_some() && !self.paused && event["incoming"] == true && event["state"] == "offered"
            && self.transfers.pending().any(|old| old["incoming"] == true && old["state"] == "offered"
                && ["id", "name", "kind", "size", "entries", "folder"].iter().all(|k| old[*k] == event[*k]))
    }

    pub(super) fn settings_closed(&mut self, ready: bool, loading: bool) {
        // Windows reports PageLoad::Started even on a newly created settings
        // window. Its first subscriber still needs the click that opened it.
        // A real close or a reload of a subscribed page discards the old click.
        if ready || !loading {
            self.transfers.dismiss_review();
        }
    }

    pub(super) fn pending_review(&self, review: &str) -> Option<Value> {
        if self.paused || self.sharing.is_none() { return None; }
        self.transfers.pending().find(|item| {
            item["incoming"] == true && item["state"] == "offered" && item["reviewId"] == review
        }).cloned()
    }

    pub(super) fn sharing(&self) -> bool {
        self.sharing.is_some()
    }

    fn set_paused(&mut self, paused: bool) {
        if paused || self.paused {
            // A pause invalidates both directions and any outstanding picker.
            // Only reset() at the end of the session removes its receipts.
            self.transfers.clear_pending();
            self.drops = transfer::Drops::default();
        }
        if paused { self.power = None; }
        self.paused = paused;
        if let Some(sharing) = &mut self.sharing {
            sharing["paused"] = json!(paused);
        }
        self.connection = Uuid::new_v4();
    }

    pub(super) fn replay(&self) -> Vec<Value> {
        let mut events: Vec<_> = self.devices.iter().chain(self.apps.iter())
            .chain(self.discovery.iter()).cloned().collect();
        events.extend(self.transfer_replay());
        events
    }

    pub(super) fn transfer_replay(&self) -> Vec<Value> {
        let mut events = Vec::new();
        // Reopening settings starts with no active grant in the renderer.
        // It intentionally ignores transfers until it sees this exact peer.
        if !self.paused && let Some(sharing) = &self.sharing
            && (self.power.is_some() || self.transfers.replay().next().is_some())
        {
            events.push(sharing.clone());
            events.extend(self.power.iter().cloned());
            events.extend(self.transfers.replay().cloned());
        }
        events
    }

    pub(super) fn receive(&mut self, child: &Child, mut event: Value) -> Result<Value, String> {
        if matches!(event["type"].as_str(),Some("state"|"sharing")) && event.get("audit").is_some() {
            let entries=event["audit"].as_array().filter(|items|items.len()<=32).ok_or(INVALID)?;
            let mut rows=Vec::with_capacity(entries.len());
            for item in entries {
                let at=item["at"].as_u64().filter(|v|*v<=253402300799).ok_or(INVALID)?;
                let action=item["action"].as_str().ok_or(INVALID)?;
                if !matches!(action,"connected"|"disconnected"|"denied"|"paused"|"resumed"|
                    "revoked"|"restricted"|"assistant"|"microphone"|"display"|"application"|"transfer"|"powerCancelled"|"restart"|"sleep"|"shutdown") {
                    return Err(INVALID.into());
                }
                let mut entry=json!({"at":at,"action":action});
                if action == "denied" && matches!(item["reason"].as_str(), Some("timeout" | "cancelled")) {
                    entry["reason"] = item["reason"].clone();
                }
                if action == "transfer" && transfer::valid_result(&item["result"]) {
                    entry["result"] = item["result"].clone();
                }
                if let Some(grant)=item.get("permissions") {
                    if !valid_grant(grant){return Err(INVALID.into());}
                    entry["permissions"]=grant.clone();
                }
                rows.push(entry);
            }
            event["audit"]=Value::Array(rows);
        }
        match event["type"].as_str() {
            Some("state") if event["connected"] != true => {
                self.connected_snapshot = false;
                let source = std::mem::take(&mut self.drops);
                source.interrupted();
                self.reset();
                self.drops = source;
            }
            Some("state") => self.connected_snapshot = true,
            Some("pause") => self.set_paused(event["paused"] != false),
            Some("sharing") => {
                if !valid_grant(&event["permissions"]) { return Err(INVALID.into()); }
                if self.sharing.as_ref().is_some_and(|old| old["peerId"] != event["peerId"]
                    || old["address"] != event["address"] || old["permissions"] != event["permissions"]) {
                    self.reset();
                }
                self.paused = event["paused"] == true;
                self.sharing = Some(event.clone());
            }
            Some("discovery") => self.discovery = Some(event.clone()),
            Some("power") => {
                if !child.supports("power") { return Err(UNSUPPORTED.into()); }
                event = crate::native_bridge::power_event(&event)?;
                if event["state"] == "pending" {
                    if self.paused || !self.sharing.as_ref().is_some_and(|s|
                        s["permissions"]["input"] == true && s["permissions"]["extra"]["power"] == true)
                    { return Err(CLOSED.into()); }
                    self.power = Some(event.clone());
                } else if self.power.as_ref().is_some_and(|p| p["requestId"] == event["requestId"]) {
                    self.power = None;
                }
            }
            Some("transfer") => {
                let review = event["reviewRequested"] == true;
                event = transfer::event(event)?;
                if self.sharing.is_none() { return Err(CLOSED.into()); }
                if review && self.can_review(&event) {
                    // The local sharing indicator can navigate to an existing offer.
                    // No receiver decision or filesystem path is granted by this signal.
                    event["reviewId"] = json!(uuid::Uuid::new_v4().to_string());
                }
                self.transfers.record(&event);
                self.drops.record(&event);
            }
            Some("micOutput") => {
                if !safe_text(&event["endpoint"], 512)
                    || !event["outputs"].as_array().is_some_and(|rows|
                        rows.len() <= 128 && rows.iter().all(|v| safe_text(v,512))) {
                    return Err(INVALID.into());
                }
                if child.supports("microphone") {
                    self.devices = Some(event.clone());
                } else {
                    event = json!({"type":"micOutput","endpoint":"","outputs":[]});
                }
            }
            Some("applications") => {
                let supported = child.supports("applications");
                let clean = application_items(&event["items"], supported)?;
                let mut filtered = json!({"type":"applications","items":clean,
                    "supportsSteamGames":supported && event["supportsSteamGames"] == true});
                if supported && let Some(rows) = event.get("candidates") {
                    let rows = rows.as_array().filter(|rows| rows.len()<=192).ok_or(INVALID)?;
                    let mut candidates=Vec::new();
                    for row in rows {
                        if !safe_text(&row["id"],128) || !safe_text(&row["title"],512)
                            || !safe_text(&row["path"],512) || !row["running"].is_boolean() {return Err(INVALID.into())}
                        candidates.push(json!({"id":row["id"],"title":row["title"],"path":row["path"],"running":row["running"]}));
                    }
                    filtered["candidates"]=Value::Array(candidates);
                    if let Some(deadline) = event["candidatesExpireAt"].as_u64().filter(|&v| v <= 9_007_199_254_740_991) {
                        filtered["candidatesExpireAt"] = json!(deadline);
                    }
                }
                if safe_text(&event["error"],2048) { filtered["error"] = event["error"].clone(); }
                event = filtered;
                self.apps = Some(event.clone());
            }
            _ => {}
        }
        Ok(event)
    }

    fn command(&self, raw: &Value) -> Result<(Uuid, Value), String> {
        let cmd = match raw["type"].as_str() {
            Some("power") if raw["action"] == "cancel" && !self.paused &&
                self.power.as_ref().is_some_and(|p| p["requestId"] == raw["requestId"]) => {
                return Ok((self.connection, json!({"type":"power","action":"cancel","requestId":raw["requestId"]})));
            }
            Some("transfer") => {
                let sharing = self.sharing.as_ref().filter(|_| !self.paused).ok_or(CLOSED)?;
                let cmd = self.transfers.authorize(&sharing["permissions"], true, raw)?;
                return Ok((self.connection,cmd));
            }
            Some("micOutput") => {
                let name = raw["endpoint"].as_str().ok_or(INVALID)?;
                if !name.is_empty() && !self.devices.as_ref().and_then(|v|v["outputs"].as_array())
                    .is_some_and(|items| items.iter().any(|n| n == name)) {
                    return Err(INVALID.into());
                }
                json!({"type":"micOutput","endpoint":name})
            }
            Some("applications") => match raw["action"].as_str() {
                // A connected snapshot can precede the full sharing event. Only
                // revoking an existing game grant is allowed while connected.
                Some("steamGames") => {
                    let id = raw["id"].as_str().ok_or(INVALID)?;
                    let enabled = raw["enabled"].as_bool().ok_or(INVALID)?;
                    let rows = self.apps.as_ref().and_then(|v| v["items"].as_array()).ok_or(INVALID)?;
                    let current = rows.iter().find(|item| item["id"] == id)
                        .and_then(|item| item["steamGames"].as_bool()).ok_or(INVALID)?;
                    if (self.sharing() || self.connected_snapshot) && (enabled || !current) {
                        return Err("连接期间只能关闭已开启的游戏共享".into());
                    }
                    json!({"type":"applications","action":"steamGames","id":id,"enabled":enabled})
                }
                action if action != Some("read") && (self.sharing() || self.connected_snapshot) =>
                    return Err("请先断开连接再更改允许的应用".into()),
                Some(action @ ("read" | "add" | "browse")) => json!({"type":"applications","action":action}),
                Some(action @ ("allow" | "removeMany")) => {
                    let key = if action == "allow" { "candidates" } else { "items" };
                    let rows=self.apps.as_ref().and_then(|v|v[key].as_array()).ok_or(INVALID)?;
                    let ids=raw["ids"].as_array().filter(|ids| !ids.is_empty() && ids.len()<=rows.len()).ok_or(INVALID)?;
                    let mut allowed: std::collections::HashSet<_> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
                    if !ids.iter().all(|id| id.as_str().is_some_and(|key| allowed.remove(key))) {
                        return Err(INVALID.into());
                    }
                    json!({"type":"applications","action":action,"ids":ids})
                }
                Some("remove") if self.apps.as_ref().and_then(|v|v["items"].as_array())
                    .is_some_and(|rows| rows.iter().any(|item| item["id"] == raw["id"])) =>
                    json!({"type":"applications","action":"remove","id":raw["id"]}),
                _ => return Err(INVALID.into()),
            },
            _ => return Err(INVALID.into()),
        };
        Ok((self.instance,cmd))
    }

    pub(super) fn current(&self, cmd: &Value) -> bool {
        self.command(cmd).is_ok_and(|(id,_)| cmd["context"] == id.to_string())
    }
}

fn application_items(value: &Value, supported: bool) -> Result<Vec<Value>, String> {
    let rows = value.as_array().filter(|rows| rows.len() <= 2048).ok_or(INVALID)?;
    let mut seen = std::collections::HashSet::new();
    let mut clean = Vec::new();
    for row in rows {
        let id = row["id"].as_str().filter(|s| !s.trim().is_empty()).ok_or(INVALID)?;
        if !seen.insert(id) || !safe_text(&row["id"], 128) || !safe_text(&row["title"], 512)
            || !row["title"].as_str().is_some_and(|s| !s.trim().is_empty()) {
            return Err(INVALID.into());
        }
        let mut item = json!({"id":id,"title":row["title"]});
        // Absence is different from false: only the Host identifies an eligible library.
        if let Some(games) = row.get("steamGames") {
            item["steamGames"] = json!(games.as_bool().ok_or(INVALID)?);
        }
        if supported { clean.push(item); }
    }
    Ok(clean)
}

fn application_picker_result(selected: Option<Value>) -> Value {
    // Settings waits for the Host's application list, even after a cancelled
    // picker. A read refreshes that list without changing the allow-list.
    selected.unwrap_or_else(|| json!({"type":"applications","action":"read"}))
}

#[cfg(windows)]
pub(super) async fn dispatch(
    plugins: &Plugins, window: &WebviewWindow, id: &str, raw: &Value,
) -> Result<(),String> {
    window.state::<AppLock>().require_unlocked()?;
    let plugin = plugins.store.get(id)?.filter(|p| p.enabled).ok_or(UNSUPPORTED)?;
    let cap = |name: &str| plugin.manifest["main"]["native"]["capabilities"]
        .as_array().is_some_and(|list| list.iter().any(|v| v == name));
    if raw["type"] == "applications" && !cap("applications")
        || raw["type"] == "power" && !cap("power")
        || raw["type"] == "micOutput" && !cap("microphone") {
        return Err(UNSUPPORTED.into());
    }
    let (settings, sender) = {
        let state = plugins.native.state.lock().unwrap();
        let host = state.hosts.get(id).filter(|h| !h.tx.is_closed()).ok_or(CLOSED)?;
        (host.settings.clone(),host.tx.clone())
    };
    dispatch_checked(settings, sender, window, raw).await
}

// Both desktop hosts share the same native picker, drop leases and
// connection generation checks. No path comes from a renderer.
pub(super) async fn dispatch_checked(
    settings: Arc<Mutex<Settings>>,
    sender: tokio::sync::mpsc::Sender<Value>,
    window: &WebviewWindow,
    raw: &Value,
) -> Result<(), String> {
    window.state::<AppLock>().require_unlocked()?;
    let (context, cmd, drops, peer) = {
        let state = settings.lock().unwrap();
        let (context,cmd) = state.command(raw)?;
        let peer = state.sharing.as_ref().and_then(|s|s["address"].as_str()).unwrap_or_default();
        (context,cmd,state.drops.clone(),transfer::destination(peer, None))
    };
    let mut cmd = if raw["type"] == "transfer" {
        let Some(selected) = drops.select(window.clone(),context,cmd,raw,&peer).await?
            else { return Ok(()) };
        selected
    } else if cmd["action"] == "add" {
        application_picker_result(transfer::choose(window.clone(),cmd).await?)
    } else { cmd };
    window.state::<AppLock>().require_unlocked()?;
    cmd["context"] = json!(context.to_string());
    if !settings.lock().unwrap().current(&cmd) { return Err(INVALID.into()); }
    sender.try_send(cmd).map_err(|_| "共享状态已改变，请重新打开设置".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_games_preserves_only_explicit_boolean_flags_on_unique_applications() {
        let rows = json!([{"id":"a","title":"Steam"},{"id":"b","title":"Launcher","steamGames":false,"path":"private"}]);
        let clean = application_items(&rows, true).unwrap();
        assert_eq!(clean[0], json!({"id":"a","title":"Steam"}));
        assert_eq!(clean[1], json!({"id":"b","title":"Launcher","steamGames":false}));
        assert!(application_items(&rows, false).unwrap().is_empty());
        for bad in [json!(null), json!("true"), json!(1)] {
            assert!(application_items(&json!([{"id":"b","title":"Launcher","steamGames":bad}]), true).is_err());
        }
        assert!(application_items(&json!([rows[0], rows[0]]), true).is_err());
        assert!(application_items(&json!([{"id":" ","title":"Steam","steamGames":true}]), true).is_err());
    }

    #[test]
    fn enabling_steam_games_requires_a_current_host_verified_application_and_no_connection() {
        let mut host = Settings::new();
        let mut request = json!({"type":"applications","action":"steamGames","id":"b","enabled":true,"path":"extra"});
        assert!(host.command(&request).is_err());
        host.apps = Some(json!({"items":[{"id":"a","title":"Steam"},{"id":"b","title":"Launcher","steamGames":false}],
            "candidates":[{"id":"c","title":"Steam","steamGames":true}]}));
        let (context, mut cmd) = host.command(&request).unwrap();
        assert_eq!(cmd, json!({"type":"applications","action":"steamGames","id":"b","enabled":true}));
        cmd["context"] = json!(context.to_string());
        assert!(host.current(&cmd));
        request["enabled"] = json!(false);
        assert_eq!(host.command(&request).unwrap().1["enabled"], false);
        for bad in [json!(null), json!("true"), json!(1)] {
            request["enabled"] = bad;
            assert!(host.command(&request).is_err());
        }
        request["enabled"] = json!(true);
        for id in ["a", "c", "unknown", ""] {
            request["id"] = json!(id);
            assert!(host.command(&request).is_err());
        }
        host.sharing = Some(json!({}));
        assert!(!host.current(&cmd));
        host.sharing = None;
        host.apps = Some(json!({"items":[{"id":"b","title":"Launcher"}]}));
        assert!(!host.current(&cmd));
    }

    #[test]
    fn connected_app_edits_only_allow_revoking_a_current_steam_game_grant() {
        let mut host = Settings::new();
        host.apps = Some(json!({
            "items":[{"id":"on","title":"Launcher","steamGames":true},
                {"id":"off","title":"Other","steamGames":false},{"id":"ordinary","title":"Steam"}],
            "candidates":[{"id":"new","title":"Launcher","steamGames":true}]
        }));
        let revoke = json!({"type":"applications","action":"steamGames","id":"on","enabled":false});
        for state in 0..3 {
            host.connected_snapshot = state == 0;
            host.sharing = (state != 0).then(|| json!({"paused":state == 2}));
            host.paused = state == 2;
            assert_eq!(host.command(&revoke).unwrap().1, revoke);
            assert!(host.command(&json!({"type":"applications","action":"read"})).is_ok());
            for id in ["on", "off", "ordinary", "new", "unknown"] {
                for enabled in [true, false] {
                    let cmd = json!({"type":"applications","action":"steamGames","id":id,"enabled":enabled});
                    assert_eq!(host.command(&cmd).is_ok(), id == "on" && !enabled);
                }
            }
            for action in ["browse", "add", "allow", "remove", "removeMany"] {
                let id = if action == "allow" { "new" } else { "on" };
                let cmd = json!({"type":"applications","action":action,"id":id,"ids":[id],"enabled":false});
                assert!(host.command(&cmd).is_err());
            }
        }
        let (context, mut cmd) = host.command(&revoke).unwrap();
        cmd["context"] = json!(context.to_string());
        assert!(host.current(&cmd));
        host.apps.as_mut().unwrap()["items"][0]["steamGames"] = json!(false);
        assert!(!host.current(&cmd));
    }

    #[test]
    fn cancelling_application_selection_completes_with_a_read_only_refresh() {
        let mut host = Settings::new();
        let (context, add) = host.command(&json!({"type":"applications","action":"add"})).unwrap();
        let selected = json!({"type":"applications","action":"add","path":"C:/picked.exe"});
        assert_eq!(application_picker_result(Some(selected.clone())), selected);
        let mut refresh = application_picker_result(None);
        assert_eq!(refresh, json!({"type":"applications","action":"read"}));
        assert_ne!(refresh,add);
        refresh["context"] = json!(context.to_string());
        assert!(host.current(&refresh));
        host.sharing = Some(json!({}));
        assert!(host.current(&refresh));
        assert!(!Settings::new().current(&refresh));
    }

    #[test]
    fn reopening_settings_restores_the_peer_before_pending_offers() {
        let mut host = Settings::new();
        let offer = json!({"type":"transfer","incoming":true,"id":3,"state":"offered","kind":"file"});
        host.transfers.record(&offer);
        assert!(host.replay().is_empty());
        let sharing = json!({"type":"sharing","peerId":"current","permissions":{"extra":{"files":{"toHost":true}}}});
        host.sharing = Some(sharing.clone());
        assert_eq!(host.replay(), vec![sharing.clone(),offer.clone()]);
        assert!(host.can_review(&offer));
        let mut stale = offer.clone();
        stale["id"] = json!(4);
        assert!(!host.can_review(&stale));
        let mut request = offer.clone();
        request["reviewId"] = json!("click");
        host.transfers.record(&request);
        assert_eq!(host.replay(), vec![sharing.clone(), request.clone()]);
        assert_eq!(host.pending_review("click"), Some(request.clone()));
        host.settings_closed(false, true);
        assert_eq!(host.pending_review("click"), Some(request.clone()));
        host.settings_closed(true, true);
        assert_eq!(host.pending_review("click"), None);
        host.transfers.record(&request);
        host.settings_closed(false, false);
        assert_eq!(host.pending_review("click"), None);
        assert!(host.replay()[1]["reviewId"].is_null());
        host.transfers.record(&request);
        let mut receipt = offer.clone();
        receipt["state"] = json!("cancelled");
        receipt["result"] = json!("declined");
        host.transfers.record(&receipt);
        assert_eq!(host.pending_review("click"), None);
        assert!(!host.can_review(&offer));
        assert_eq!(host.replay(), vec![sharing,receipt]);
        assert_eq!(host.transfers.pending().count(),0);
        host.paused = true;
        assert!(host.replay().is_empty());
        host.reset();
        host.paused = false;
        assert!(host.replay().is_empty());
    }

    #[test]
    fn opening_settings_must_not_redirect_an_old_click_to_a_new_transfer() {
        let mut host = Settings::new();
        host.sharing = Some(json!({"type":"sharing"}));
        let mut request = json!({"type":"transfer","incoming":true,"id":1,"state":"offered","reviewId":"old"});
        host.transfers.record(&request);
        request["state"] = json!("cancelled");
        host.transfers.record(&request);
        let next = json!({"type":"transfer","incoming":true,"id":2,"state":"offered","reviewId":"current"});
        host.transfers.record(&next);
        assert_eq!(host.pending_review("old"), None);
        assert_eq!(host.pending_review("current"), Some(next));
        host.set_paused(true);
        assert_eq!(host.pending_review("current"), None);
    }

    #[test]
    fn host_pause_keeps_only_receipts_until_the_same_session_ends() {
        let mut host = Settings::new();
        let sharing = json!({"type":"sharing","peerId":"same","paused":false,
            "permissions":{"extra":{"files":{"toHost":true}}}});
        host.sharing = Some(sharing.clone());
        let receipt = json!({"type":"transfer","incoming":true,"id":1,"state":"complete","result":"received"});
        let pending = json!({"type":"transfer","incoming":true,"id":3,"state":"offered","kind":"file"});
        host.transfers.record(&receipt);
        host.transfers.record(&pending);
        let accept = json!({"type":"transfer","action":"accept","id":3});
        let (context, mut picker) = host.command(&accept).unwrap();
        picker["context"] = json!(context.to_string());
        assert!(host.current(&picker));

        host.set_paused(true);
        assert!(host.replay().is_empty());
        assert!(!host.current(&picker));
        host.set_paused(false);
        assert_eq!(host.transfer_replay(), [sharing.clone(), receipt]);
        assert_eq!(host.replay(), host.transfer_replay());
        assert!(host.command(&accept).is_err());
        assert!(!host.can_review(&pending));

        host.reset();
        host.sharing = Some(sharing);
        host.paused = false;
        assert!(host.replay().is_empty());
        host.transfers.record(&pending);
        assert!(!host.current(&picker));
    }

    #[test]
    fn host_never_accepts_executable_paths_or_unlisted_audio_devices_from_settings() {
        let mut host = Settings::new();
        let (_, cmd) = host.command(&json!({"type":"applications","action":"add","path":"C:/arbitrary.exe"})).unwrap();
        assert!(cmd["path"].is_null());
        let pick = json!({"type":"micOutput","endpoint":"Virtual Cable"});
        assert!(host.command(&pick).is_err());
        host.devices = Some(json!({"outputs":["Virtual Cable"]}));
        assert!(host.command(&pick).is_ok());
        assert!(host.command(&json!({"type":"micOutput","endpoint":""})).is_ok());
    }

    #[test]
    fn connecting_while_the_application_picker_is_open_invalidates_the_add_request() {
        let mut host = Settings::new();
        let (context, mut command) = host.command(&json!({"type":"applications","action":"add"})).unwrap();
        command["context"] = json!(context.to_string());
        assert!(host.current(&command));
        host.sharing = Some(json!({}));
        assert!(!host.current(&command));
        assert!(host.command(&json!({"type":"applications","action":"read"})).is_ok());
    }

    #[test]
    fn disconnect_revokes_pending_picker_even_if_the_same_device_returns() {
        let mut host = Settings::new();
        let peer = json!({"permissions":{"extra":{"files":{"toViewer":true}}}});
        host.sharing = Some(peer.clone());
        let (context, mut cmd) = host.command(&json!({"type":"transfer","action":"send"})).unwrap();
        cmd["context"] = json!(context.to_string());
        assert!(host.current(&cmd));
        host.reset();
        assert!(!host.sharing());
        host.sharing = Some(peer);
        host.paused = false;
        assert!(!host.current(&cmd));
    }
}
