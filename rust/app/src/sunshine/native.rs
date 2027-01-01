//! Session-owned adapter and player. No extension-provided HWND, process
//! argument, path, screenshot command or keyboard callback is accepted.
use super::{AppLock, Manager, Session, error, field};
use crate::native_bridge::{Packet, text_allowed, valid_grant as check_grant};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

mod activity;
#[cfg(target_os = "macos")]
use crate::native_bridge::mac_clipboard;
use crate::native_bridge::paste_stamp;
mod catalog;
mod assistant;
mod approval;
pub(super) mod extras;
mod hub;
pub(super) mod profile;
pub(super) mod shortcuts;
pub(super) mod surfaces;
pub(super) use approval::Approval;
pub(super) use hub::Link;
#[path = "../../../sunshine-player/src/desktop_text.rs"]
mod desktop_text;

fn paste_target(view: &super::View, owner: &str) -> Option<uuid::Uuid> {
    let grant = &view.adapter_grant.as_ref()?["permissions"];
    (view.owner == owner
        && view.ready
        && !view.stopped
        && view
            .adapter_pause
            .as_ref()
            .is_none_or(|event| event["paused"] != true)
        && view.input["config"]["viewOnly"] == false
        && grant["input"] == true
        && text_allowed(grant, "toHost"))
        .then_some(view.connection_id)
}

// Only the initiating foreground window may request one-shot typing. Reading
// outside the media loop keeps a delayed clipboard provider from freezing video.
pub(super) async fn paste(s: &Session, owner: &str) -> Result<(), String> {
    let target = || {
        let id = paste_target(&s.view.lock().unwrap(), owner)?;
        activity::foreground(s).then_some(id)
    };
    let connection = target().ok_or("请在已授权键鼠和剪贴板的当前桌面中操作")?;
    #[cfg(target_os = "macos")]
    let revision = mac_clipboard::text_revision(netcatty_macos_login::pasteboard::content())?;
    #[cfg(not(target_os = "macos"))]
    let revision = crate::clipboard::revision().ok_or("剪贴板暂不可用，请重试")?;
    let text = crate::clipboard::text(None)
        .await
        .map_err(|_| "未能读取剪贴板，请重试")?
        .filter(|v| !v.is_empty() && !v.contains('\0'))
        .ok_or("剪贴板中没有可键入的文本")?;
    if text.len() > 65536 {
        return Err("文本超过 64 KiB，请分段键入".into());
    }
    s.app.state::<AppLock>().require_unlocked()?;
    if target() != Some(connection) || crate::clipboard::revision() != Some(revision) {
        return Err("桌面或剪贴板已切换，已取消键入".into());
    }
    s.send(json!({"type":"paste","owner":owner,"connection":connection.to_string(),"text":text}))
}

#[cfg(windows)]
struct Player {
    _process: tokio::process::Child,
    input: tokio::process::ChildStdin,
    pid: u32,
}
#[cfg(windows)]
impl Player {
    fn new(s: &Arc<Session>, tx: mpsc::Sender<Value>) -> Result<Self, String> {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, BufReader};
        let exe = s
            .app
            .path()
            .resource_dir()
            .map_err(error)?
            .join("sunshine")
            .join("terndock-stream.exe");
        let mut child = tokio::process::Command::new(&exe)
            .arg("--native-desktop")
            .current_dir(exe.parent().ok_or("播放器路径无效")?)
            .creation_flags(0x08000000)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(error)?;
        let pid = child.id().ok_or("播放器已退出")?;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(v) = serde_json::from_str(&line)
                    && tx.send(v).await.is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            pid,
            input: child.stdin.take().unwrap(),
            _process: child,
        })
    }
    async fn send(&mut self, p: &Packet) -> Result<(), String> {
        write_player_packet(p, &mut self.input).await
    }
}

// The embedded renderer pumps window messages and video on the same thread.
// A slow restore can fill its pipe. Keep the original write in flight: retrying
// a partially written packet would desynchronise the entire stream.
#[cfg(windows)]
async fn write_player_packet(
    packet: &Packet,
    input: &mut (impl tokio::io::AsyncWrite + Unpin),
) -> Result<(), String> {
    let limit = if packet.0 == 0 { 2 } else { 6 };
    tokio::time::timeout(Duration::from_secs(limit), packet.send(input))
        .await
        .map_err(|_| "本机播放器长时间无响应，请重新连接。".to_owned())?
        .map_err(|_| "本机播放器已停止，请重新连接。".to_owned())
}
#[cfg(target_os = "macos")]
struct Player {
    mac: super::native_mac::NativeMac,
    pid: u32,
}
#[cfg(target_os = "macos")]
impl Player {
    fn new(s: &Arc<Session>, tx: mpsc::Sender<Value>) -> Result<Self, String> {
        Ok(Self {
            mac: super::native_mac::NativeMac::new(s, tx)?,
            pid: 0,
        })
    }
    async fn send(&mut self, p: &Packet) -> Result<(), String> {
        self.mac.packet(p.0, &p.1)
    }
}
impl Player {
    async fn command(&mut self, v: &Value) -> Result<(), String> {
        #[cfg(windows)]
        return self.send(&Packet::json(v)?).await;
        #[cfg(target_os = "macos")]
        self.mac.command(v)
    }
}

fn allowed(config: &Value, grant: &Value, paused: bool) -> Value {
    let mut c = config.clone();
    let input = grant["input"] == true && config["viewOnly"] == false && !paused;
    c["viewOnly"] = json!(!input);
    c["mcp"] = json!(input && grant["assistant"] == true);
    let pad = input && grant["gamepad"] == true && config["gamepad"] == true;
    c["gamepad"] = json!(pad);
    c["rumble"] = json!(pad && config["rumble"] == true);
    c["audio"] = json!(!paused && grant["sound"] == true && config["audio"] != false);
    c["clipboard"] = json!(!paused && (text_enabled(config, grant, "toViewer")
        || text_enabled(config, grant, "toHost")));
    if !input {
        c["lockMouse"] = json!(false);
        c["remoteKeys"] = json!(false);
        c["gameMode"] = json!(false);
    }
    c
}
/// The game is a separate surface from its launcher. Send physical keys to
/// that surface without switching the user's keyboard layout or locking the
/// pointer in a windowed game. Never take this hint from saved preferences.
pub(super) fn game_window(input: &Value) -> bool {
    input["nativePluginId"] == "terndock.remote"
        && input["nativeSurfaceId"].as_str().is_some_and(|id| id.starts_with("window:g-"))
}

fn application_window(input: &Value) -> bool {
    input["nativeSurfaceId"].as_str().is_some_and(|id| !id.starts_with("display:"))
}

fn raw_app_keys(input: &Value, config: &Value) -> bool {
    config["remoteKeys"] == true && input["nativePluginId"] == "terndock.remote"
        && input["nativeSurfaceId"].as_str()
            .is_some_and(|id| id.starts_with("app:") || id.starts_with("window:"))
}

// The Mac editor maps Command+C/X/V to Ctrl strokes. In a game the same
// physical Ctrl combination belongs to the game, even without pointer lock.
// Use the live configuration because the toolbar can change it mid-session.
fn clipboard_shortcut(input: &Value, config: &Value, key: &Value) -> bool {
    // Ctrl+C / Ctrl+V belong to the remote Mac's terminal. Only plain
    // Command editing chords participate in its clipboard exchange.
    let edit_modifier = if input["macHost"] == true { 8 } else { 2 };
    if key["type"] != "key" || key["pressed"] != true || key["modifiers"] != edit_modifier
        || !matches!(key["virtualKey"].as_u64(), Some(0x43 | 0x58 | 0x56))
    {
        return false;
    }
    if cfg!(target_os = "macos") {
        !game_window(input) && config["gameMode"] != true && config["lockMouse"] != true
            && !raw_app_keys(input, config)
    } else {
        application_window(input)
    }
}

fn player_config(input: &Value, config: &Value, grant: &Value, paused: bool) -> Value {
    let mut local = allowed(config, grant, paused);
    local["gameWindow"] = json!(game_window(input) && local["viewOnly"] == false);
    #[cfg(target_os = "macos")]
    {
        local["macHost"] = json!(input["macHost"] == true);
        local["rawAppKeys"] = json!(raw_app_keys(input, &local) && local["viewOnly"] == false);
    }
    local
}
fn text_enabled(config: &Value, grant: &Value, direction: &str) -> bool {
    config["clipboard"] == true && text_allowed(config, direction) && text_allowed(grant, direction)
}
fn check_video(v: &Value) -> bool {
    let Some(w) = v["width"].as_u64() else {
        return false;
    };
    let Some(h) = v["height"].as_u64() else {
        return false;
    };
    matches!(v["codec"].as_str(), Some("h264" | "hevc" | "av1"))
        && ["hdr","chroma444"].iter().all(|&k| v.get(k).is_none_or(Value::is_boolean))
        && !(v["hdr"] == true && (v["chroma444"] == true || v["codec"] == "h264"))
        && matches!(v["fps"].as_u64(), Some(1..=240))
        && [w, h]
            .iter()
            .all(|d| (64..=8192).contains(d) && d.is_multiple_of(2))
        && w * h <= 33554432
}

// The adapter knows about network delivery and the negotiated profile. The
// renderer alone knows what it decoded and presented during the last sample.
fn enrich_stats(event: &mut Value, network: &Value, target: &Value) {
    if let Some(ms) = network["rttMs"].as_f64().filter(|v| *v >= 0.0) {
        event["latency"] = json!(ms);
    }
    if let Some(kbps) = target.as_u64().filter(|v| (1..=1_000_000).contains(v)) {
        event["targetBitrate"] = json!(kbps as f64 / 1000.0);
    }
    if let Some(gap) = network["videoGapPct"]
        .as_f64()
        .filter(|v| (0.0..=100.0).contains(v))
    {
        event["videoGapPct"] = json!(gap);
    }
}

/// Optional measurements use the host's clock. Aggregate them over the
/// renderer's reporting interval without correlating timestamps across PCs.
#[derive(Default)]
struct HostTiming {
    samples: u64,
    dropped: u64,
    capture_us: u64,
    encode_us: u64,
    before_upload_us: u64,
    upload_us: u64,
}

impl HostTiming {
    fn push(&mut self, frames: &Value) {
        let Some(batch) = frames.as_array().filter(|rows| (1..=16).contains(&rows.len())) else {
            return;
        };
        for row in batch {
            if self.samples >= 65_536 { break; }
            let Ok([_, capture, encode, before_upload, upload, queued]) =
                serde_json::from_value::<[u32; 6]>(row.clone()) else { continue; };
            if queued > 1 { continue; }
            self.samples += 1;
            self.dropped += u64::from(queued == 0);
            self.capture_us += u64::from(capture);
            self.encode_us += u64::from(encode);
            self.before_upload_us += u64::from(before_upload);
            self.upload_us += u64::from(upload);
        }
    }

    fn emit(&mut self, stats: &mut Value) {
        let sample = std::mem::take(self);
        if sample.samples == 0 { return; }
        let divisor = sample.samples as f64 * 1000.0;
        stats["hostSampleCount"] = json!(sample.samples);
        stats["hostQueueDrops"] = json!(sample.dropped);
        stats["captureMs"] = json!(sample.capture_us as f64 / divisor);
        stats["encodeMs"] = json!(sample.encode_us as f64 / divisor);
        stats["uploadMs"] = json!(sample.upload_us as f64 / divisor);
        // Time to upload already includes capture and encoding.
        stats["hostPipelineMs"] = json!((sample.before_upload_us + sample.upload_us) as f64 / divisor);
    }
}

async fn finish_adapter(child: &mut crate::native_bridge::Child) {
    // Let the remote endpoint see an orderly close. Drain queued frames so the
    // adapter cannot block on its stdout, but never wait indefinitely for it.
    let _ = tokio::time::timeout(Duration::from_millis(750), async {
        if child.send(&json!({"type":"stop"})).await.is_ok() {
            while child.packets.recv().await.is_some() {}
        }
    })
    .await;
}
pub(super) async fn run(
    s: &Arc<Session>,
    mut commands: mpsc::Receiver<Value>,
) -> Result<(), String> {
    let mut input = s.view.lock().unwrap().input.clone();
    let mut config = input["config"].clone();
    profile::validate(&config)?;
    if input["nativeCatalog"] == true {
        if input["nativePluginId"] != "terndock.remote" || !input["nativeSurfaceId"].is_null()
            || !input["nativeParentSessionId"].is_null() {
            return Err("此连接不支持应用目录".into());
        }
        return catalog::run(s, &input, commands).await;
    }
    let mut profile = profile::Profile::new(s, &input);
    let mut resolved = profile.resolve(&config);
    input["config"] = resolved.clone();
    let mut child = tokio::select! {
        _=s.adapter_stop.cancelled()=>return Ok(()),
        result=hub::Endpoint::connect(s,&input)=>result?
    };
    let cancel = child.cancel();
    let (events, mut messages) = mpsc::channel(256);
    let mut player = Player::new(s, events)?;
    let mut grant = Value::Null;
    let mut paused = false;
    let mut confirmed = assistant::Confirmations::default();
    let mut host_ack = false;
    #[cfg(windows)]
    let mut selecting_drop:Option<tokio::task::JoinHandle<()>>=None;
    let mut video = false;
    let mut fallback = false;
    let mut attention = activity::Attention::default();
    #[cfg(target_os = "macos")]
    let mut microphone_requested = false;
    let mut follow: Option<surfaces::Follow> = None;
    let mut network = Value::Null;
    let mut timing = HostTiming::default();
    let mut target = Value::Null;
    let app_window = application_window(&input);
    let mut next_clip = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut expired = Instant::now() + Duration::from_secs(110);
    loop {
        tokio::select! {
            _=s.adapter_stop.cancelled()=>return Ok(()),
            _=cancel.cancelled()=>return Err(child.reason()),
            _=tick.tick()=>{
                s.app.state::<AppLock>().require_unlocked()?;
                attention.refresh(s,&mut player,&mut child,!grant.is_null(),None).await?;
                #[cfg(target_os="macos")]
                if microphone_requested && (paused || !attention.focused() || config["viewOnly"] != false
                    || grant["extra"]["microphone"] != true
                    || deskferry_stream::macos_meter::access(false) != Some(true)) {
                    microphone_requested = false;
                    if !paused && !grant.is_null() {
                        child.send(&json!({"type":"microphone","enabled":false})).await?;
                    }
                }
                #[cfg(target_os="macos")]
                player.mac.tick()?;
                if !grant.is_null() && !paused && !fallback && profile.poll(s, &config) {
                    let next = profile.resolve(&config);
                    if next != resolved {
                        child.send(&json!({"type":"configure","config":next})).await?;
                        resolved = next;
                    }
                }
                if !paused && (!video || fallback) && Instant::now()>=expired{return Err("等待桌面超时，请重新连接".into())}
                if Instant::now()>=next_clip || attention.clipboard.needs_baseline() {
                    next_clip=Instant::now()+Duration::from_millis(300);
                    attention.observe_clipboard(!paused && text_enabled(&config,&grant,"toHost"));
                }
            }
            result=async{attention.clipboard.reading.as_mut().unwrap().await},if attention.clipboard.reading.is_some()=>{
                if !paused && attention.in_foreground(s) && text_enabled(&config,&grant,"toHost") {
                    if let Some(text)=attention.clipboard.finish(result,crate::clipboard::revision()){
                        child.send(&json!({"type":"clipboard","text":text})).await?;
                    }
                } else {
                    attention.clipboard.baseline(None);
                }
            }
            event=messages.recv()=>{
                let mut event=event.ok_or("桌面播放器意外退出")?;
                match event["type"].as_str(){
                    Some("assistantInput")=>{
                        if !paused && grant["input"]==true && grant["assistant"]==true && config["viewOnly"]==false
                            && s.desktop.permits_assistant_input(&event,&s.view.lock().unwrap()){
                            let mut input=json!({"type":"assistantInput","event":event["event"].take()});
                            if event["requestId"].is_string() {
                                if !host_ack {
                                    s.desktop.resolve(json!({"requestId":event["requestId"],"ok":false,
                                        "error":"远端尚未提供输入确认，请刷新连接并检查 TD Host 版本。"}));
                                    continue;
                                }
                                input["serial"]=json!(confirmed.fragment(&event["requestId"])?);
                            }
                            child.send(&input).await?;
                        }else if event["requestId"].is_string() {
                            s.desktop.resolve(json!({"requestId":event["requestId"],"ok":false,"error":"远端输入授权或窗口已改变"}));
                        }
                    }
                    // Paths originate only from our own local Windows renderer.
                    // Never emit these events to the webview or expose them via MCP.
                    #[cfg(windows)]
                    Some("localFileDrop") if !paused && grant["extra"]["files"]["toHost"]==true
                        && selecting_drop.as_ref().is_none_or(|t|t.is_finished())=>{
                        let session=s.clone();
                        selecting_drop=Some(tokio::spawn(async move {
                            if let Err(reason)=extras::confirm_drop(&session,event).await{
                                session.emit(json!({"type":"status","message":reason}));
                            }
                        }));
                    }
                    Some("localFileDrop")=>s.emit(json!({"type":"status","message":"请检查文件发送权限或等待上一次选择完成。"})),
                    Some("desktopReply")=>{
                        if let Some(reply)=confirmed.local(event){s.desktop.resolve(reply);}
                    }
                    Some("requestKeyframe") if video=>child.send(&event).await?,
                    Some("videoFallback") if video && !fallback=>{
                        fallback=true;
                        profile.fallback();
                        expired=Instant::now()+Duration::from_secs(15);
                        s.view.lock().unwrap().ready=false;
                        s.desktop.cancel();
                        child.send(&json!({"type":"videoFallback","codec":"h264"})).await?;
                        s.emit(json!({"type":"status","message":"当前显示器或解码器无法播放所选画质，正在切换至兼容模式"}));
                    }
                    Some("input")=>{
                        let pad=event["event"]["type"]=="gamepad";
                        if !paused && grant["input"]==true && config["viewOnly"]==false
                            && (!pad || (attention.focused() && config["gamepad"]==true && grant["gamepad"]==true)){
                            let key=&event["event"];
                            if app_window && key["pressed"]==true && ((key["type"]=="button" && key["button"]==1)
                                || (key["type"]=="key" && key["virtualKey"]==13 && key["modifiers"]==0)) {
                                follow=surfaces::Follow::begin(&s.view.lock().unwrap());
                            }
                            if clipboard_shortcut(&input, &config, key) && attention.in_foreground(s) {
                                if matches!(key["virtualKey"].as_u64(),Some(0x43|0x58)) {
                                    attention.copy_on_host();
                                }
                                if key["virtualKey"]==0x56 {
                                    let paste = activity::paste(&attention,&grant,text_enabled(&config,&grant,"toHost"));
                                    match paste {
                                        activity::Paste::Offer(kind, revision) => {
                                            let stamp = revision.map(|rev| {
                                                let view = s.view.lock().unwrap();
                                                paste_stamp(view.connection_id, kind, rev)
                                            });
                                            s.emit(json!({"type":"pasteOffer","pasteKind":kind,"pasteStamp":stamp}));
                                            continue;
                                        }
                                        #[cfg(target_os = "macos")]
                                        activity::Paste::Blocked(message) => {
                                            s.emit(json!({"type":"status","message":message}));
                                            continue;
                                        }
                                        activity::Paste::Remote => {}
                                        activity::Paste::Text(rev) => match tokio::time::timeout(Duration::from_millis(450),crate::clipboard::text(None)).await{
                                            Ok(Ok(Some(text))) if text.is_empty() && cfg!(windows)=>{},
                                            Ok(Ok(Some(text))) if !text.is_empty() && text.len()<=8192 && !text.contains('\0') && rev.is_some()
                                                && rev==crate::clipboard::revision() && attention.in_foreground(s)=>{
                                                attention.clipboard.baseline(rev);
                                                // Application windows use the Host's target-bound
                                                // paste operation. Displays receive the clipboard on
                                                // the same ordered channel before the physical V.
                                                if app_window {
                                                    child.send(&json!({"type":"clipboard","paste":true,"text":text})).await?;
                                                    continue;
                                                }
                                                child.send(&json!({"type":"clipboard","text":text})).await?;
                                                if !attention.in_foreground(s) { continue; }
                                            }
                                            _=>{
                                                s.emit(json!({"type":"status","message":"剪贴板内容已变化或过长，未粘贴"}));
                                                continue;
                                            }
                                        }
                                    }
                                }
                            }
                            child.send(&event).await?;
                        }
                    }
                    Some("stats")=>{
                        enrich_stats(&mut event,&network,&target);
                        event["requestedFps"]=resolved["fps"].clone();
                        event["requestedBitrate"]=resolved["bitrate"].clone();
                        event["decoderFallback"]=json!(profile.decoder_fallback());
                        timing.emit(&mut event);
                        s.handle_output(event,player.pid);
                    }
                    _=>s.handle_output(event,player.pid)
                }
            }
            msg=commands.recv()=>{
                let mut cmd=msg.ok_or("桌面会话已关闭")?;
                match cmd["type"].as_str(){
                    Some("approve"|"deny") if grant.is_null()=>{
                        s.view.lock().unwrap().adapter_approval.decide(&cmd)?;
                        child.send(&cmd).await?;
                        if cmd["type"]=="deny" {
                            return Ok(());
                        }
                    }
                    Some("focus")=>{
                        attention.refresh(s,&mut player,&mut child,!grant.is_null(),Some(&cmd)).await?;
                    }
                    Some("configure") if cmd["config"].is_object()=>{
                        profile.edit(s,&config,&cmd["config"]);
                        config=cmd["config"].clone();
                        resolved=profile.resolve(&config);
                        if !text_enabled(&config,&grant,"toHost"){attention.clipboard.baseline(None)}
                        if !grant.is_null(){
                            child.send(&json!({"type":"configure","config":resolved})).await?;
                        }
                        cmd["config"]=player_config(&input,&config,&grant,paused);
                        player.command(&cmd).await?;
                    }
                    Some("selectDisplay") if video && !paused && input["nativeSurfaceId"].is_null()=>{child.send(&cmd).await?;}
                    Some("discover") if !grant.is_null() && !paused=>{child.send(&json!({"type":"discover"})).await?;}
                    Some("displayLayout"|"transfer"|"microphone"|"power") if !paused && !grant.is_null()=>{
                        #[cfg(target_os = "macos")]
                        if cmd["clipboardRevision"].as_u64().is_some_and(|rev| Some(rev) != crate::clipboard::revision()) {
                            s.emit(json!({"type":"status","message":mac_clipboard::CHANGED}));
                            continue;
                        }
                        if extras::current(&s.view.lock().unwrap(),&cmd) {
                            #[cfg(target_os="macos")]
                            if cmd["type"] == "microphone" {
                                if cmd["enabled"] == true {
                                    attention.refresh(s,&mut player,&mut child,true,None).await?;
                                    if !attention.in_foreground(s) || deskferry_stream::macos_meter::access(false) != Some(true)
                                        || !extras::current(&s.view.lock().unwrap(),&cmd) {
                                        s.emit(json!({"type":"status","message":"窗口或麦克风权限已变化，请重新开启。"}));
                                        continue;
                                    }
                                }
                                microphone_requested = cmd["enabled"] == true;
                            }
                            cmd.as_object_mut().unwrap().remove("connection");
                            child.send(&cmd).await?;
                        } else {
                            s.emit(json!({"type":"status","message":"连接或权限已变化，已取消本次操作"}));
                        }
                    }
                    // A minimized window may have sent only WindowState.
                    // WGC cannot provide its first frame until it is restored.
                    Some("shortcut"|"window") if !paused && grant["input"]==true && config["viewOnly"]==false
                        && (video || (cmd["type"]=="window" && cmd["action"]=="restore"))=>{
                        attention.refresh(s,&mut player,&mut child,true,None).await?;
                        let valid = {
                            let view = s.view.lock().unwrap();
                            if cmd["type"]=="shortcut" {shortcuts::current(&view,&cmd)}
                            else {surfaces::still_owns_window(&view,&cmd)}
                        };
                        if valid && attention.in_foreground(s) {
                            s.desktop.cancel();
                            let control = if cmd["chord"]=="release" {"release"} else {"preempt"};
                            player.command(&json!({"type":control})).await?;
                            cmd.as_object_mut().unwrap().remove("connection");
                            child.send(&cmd).await?;
                        } else {
                            s.emit(json!({"type":"status","message":"远程画面已切换，已取消操作"}));
                        }
                    }
                    Some("paste")=>{
                        let owner=cmd["owner"].as_str().unwrap_or_default();
                        attention.refresh(s,&mut player,&mut child,!grant.is_null(),None).await?;
                        for part in desktop_text::text_parts(cmd["text"].as_str().unwrap_or_default()){
                            let target=paste_target(&s.view.lock().unwrap(),owner);
                            if paused || config["viewOnly"]!=false || grant["input"]!=true || !text_allowed(&grant,"toHost")
                                || target.is_none_or(|id|cmd["connection"]!=id.to_string()) || !attention.in_foreground(s){
                                s.emit(json!({"type":"status","message":"桌面状态已变化，已停止键入"}));
                                break;
                            }
                            child.send(&json!({"type":"input","event":{"type":"text","text":part}})).await?;
                        }
                    }
                    Some("manualInput") if cmd["event"]["type"]=="focus"=>{
                        // WebKit sends focus once per gesture, possibly before the next tick.
                        attention.refresh(s,&mut player,&mut child,!grant.is_null(),None).await?;
                        player.command(&cmd).await?;
                    }
                    Some("desktopRequest") if cmd["op"]!="release"
                        && !s.desktop.owns(&cmd,&s.view.lock().unwrap())=>{
                        // The player queue can outlive the approval, e.g. after a pause.
                        s.desktop.resolve(json!({"requestId":cmd["requestId"],"ok":false,"error":"Desktop authorization changed"}));
                    }
                    Some("manualInput"|"release"|"screenshot"|"desktopRequest")=>player.command(&cmd).await?,
                    _=>()
                }
            }
            packet=child.recv()=>{
                let packet=packet.ok_or_else(||child.reason())?;
                if packet.0!=0{
                    if !video || grant.is_null(){return Err("扩展在授权前发送数据".into())}
                    if fallback && packet.0==1 {continue}
                    if !paused && (packet.0==1 || grant["sound"]==true && config["audio"]!=false){
                        // Closing a view or losing the grant must preempt a blocked media write.
                        // Both branches leave the loop and drop this player and its pipe.
                        tokio::select! {
                            biased;
                            _=s.adapter_stop.cancelled()=>return Ok(()),
                            _=cancel.cancelled()=>return Err(child.reason()),
                            result=player.send(&packet)=>result?,
                        }
                    }
                    continue
                }
                let event=packet.value()?;
                if matches!(event["type"].as_str(),Some("video"|"pause")){confirmed.cancel();}
                match event["type"].as_str(){
                    Some("approval") if grant.is_null()=>{
                        if (event["passwordRequired"] == true || event["waitingForHost"] == true || event["hostDecides"] == true)
                            && input["nativePluginId"] != "terndock.remote" {
                            return Err("此扩展不支持 TD Host 验证".into());
                        }
                        s.view.lock().unwrap().adapter_approval.request(&event)?;
                        expired=Instant::now()+Duration::from_secs(95);s.emit(event);
                    }
                    Some("grant") if grant.is_null()=>{
                        s.view.lock().unwrap().adapter_approval.verify(&event["permissions"])?;
                        grant=event["permissions"].clone();
                        input["macHost"]=json!(input["nativePluginId"]=="terndock.remote" && event["hostPlatform"]=="macos");
                        player.command(&json!({"type":"configure","config":player_config(&input,&config,&grant,false)})).await?;
                        child.send(&json!({"type":"configure","config":resolved})).await?;
                        child.send(&attention.command()).await?;
                        s.view.lock().unwrap().adapter_grant=Some(event.clone());
                        s.emit(event);
                        expired=Instant::now()+Duration::from_secs(15);
                    }
                    Some("video") if !grant.is_null() && check_video(&event)=>{
                        video=true;
                        let compatible=event["codec"]=="h264" && event["chroma444"]!=true && event["hdr"]!=true;
                        if fallback && !compatible{return Err("主机无法使用兼容画质".into())}
                        #[cfg(target_os = "macos")]
                        if !super::native_mac::playable(&event, config["hardware"] != false) {
                            fallback=true;
                            profile.fallback();
                            expired=Instant::now()+Duration::from_secs(15);
                            child.send(&json!({"type":"videoFallback","codec":"h264"})).await?;
                            continue
                        }
                        fallback=false;
                        target=event["targetKbps"].clone();
                        network=Value::Null;
                        timing=HostTiming::default();
                        s.desktop.cancel();
                        s.view.lock().unwrap().adapter_video=Some(event.clone());
                        super::windows::refresh_application(s);
                        #[cfg(target_os = "macos")]
                        player.mac.set_video_epoch(child.epoch());
                        player.send(&packet).await?;
                        s.emit(event);
                    }
                    Some("audio") if grant["sound"]==true && event["enabled"].is_boolean()=>{
                        let channels=event["channels"].as_u64().unwrap_or(2);
                        if !matches!(channels,2|6|8) || (cfg!(target_os="macos") && channels!=2){
                            return Err("客户端不支持该音频声道配置".into())
                        }
                        player.command(&json!({"type":"audio","enabled":event["enabled"],"channels":channels})).await?
                    }
                    Some("network") if video=>{
                        // A bitrate-only switch can reuse the decoder and
                        // omit a video event. Keep the new target's report
                        // free of accumulated samples from the previous rate.
                        if event["targetKbps"].is_number() && target != event["targetKbps"] {
                            target = event["targetKbps"].clone();
                            timing = HostTiming::default();
                        }
                        network=event;
                    }
                    Some("network")=>(),
                    Some("hostTiming")=>{
                        if video && !paused && !fallback { timing.push(&event["frames"]); }
                    }
                    Some("assistantResult")=>{
                        if !paused && grant["assistant"]==true && grant["input"]==true && config["viewOnly"]==false
                            && let Some(reply)=confirmed.remote(&event){s.desktop.resolve(reply);}
                    }
                    Some("launchedWindow")=>{
                        if let Some(pending)=follow.take() && !paused && video && attention.in_foreground(s)
                            && let Some(id)=event["window"].as_str() {
                            pending.open(s,id);
                        }
                    }
                    Some("surfaces") if !grant.is_null()=>{
                        let mut event=surfaces::catalog(event)?;
                        host_ack=event["capabilities"].as_array().is_some_and(|c|c.iter().any(|v|v=="assistantResult"));
                        if grant["extra"]["applications"]!=true {
                            event["surfaces"].as_array_mut().unwrap().retain(|v|v["kind"]=="display");
                        }
                        profile.inventory(&event);
                        s.view.lock().unwrap().adapter_surfaces=Some(event.clone());
                        super::windows::refresh_application(s);
                        s.emit(event);
                    }
                    Some("windowState") if grant["extra"]["applications"]==true
                        && input["nativeSurfaceId"].as_str().is_some_and(|id|!id.starts_with("display:"))=>{
                        let state=surfaces::state(event).ok_or("远端应用窗口状态无效")?;
                        profile.window_state(&state);
                        let event=json!({"type":"windowState","windowState":state});
                        s.view.lock().unwrap().adapter_window=Some(event.clone());
                        s.emit(event);
                    }
                    Some("transfer") if !grant.is_null()=>{
                        s.transfer_events.send(&s.view, Some(event), |event| s.emit(event));
                    }
                    Some("power") if grant["input"] == true && grant["extra"]["power"] == true
                        && input["nativeSurfaceId"].is_null() => {
                        let event = crate::native_bridge::power_event(&event)?;
                        s.view.lock().unwrap().adapter_power = (event["state"] == "pending").then(|| event.clone());
                        s.emit(event);
                    }
                    Some("displayLayout"|"microphone") if !grant.is_null()=>{
                        {
                            let mut view=s.view.lock().unwrap();
                            if event["type"]=="microphone" {view.adapter_microphone=Some(event.clone());}
                            if event["type"]=="displayLayout" {view.adapter_layout=Some(extras::layout_snapshot(&event));}
                        }
                        s.emit(event);
                    }
                    Some("displays") if !grant.is_null()=>{
                        let list=event["displays"].as_array().filter(|l|!l.is_empty()&&l.len()<=16)
                            .ok_or("主机显示器清单无效")?;
                        // A privacy-restricted view can expose only display 3.
                        // Keep its real id, so selecting it cannot address display 1.
                        if !list.iter().enumerate().all(|(i,d)|d["id"].as_str().is_some_and(|id|
                                !id.starts_with('0') && id.bytes().all(|c|c.is_ascii_digit())
                                && matches!(id.parse::<u8>(),Ok(1..=16)))
                            && !list[..i].iter().any(|p|p["id"]==d["id"])
                            && d["primary"].is_boolean()
                            && ["width","height"].iter().all(|&k|d[k].as_u64().is_some_and(|n|(1..=65535).contains(&n))))
                            || !list.iter().any(|d|d["id"]==event["selected"]){return Err("显示器信息无效".into())}
                        profile.inventory(&event);
                        s.view.lock().unwrap().displays=Some(event.clone());
                        s.emit(event);
                    }
                    Some("rumble") if grant["gamepad"]==true=>{
                        if attention.focused() && allowed(&config,&grant,paused)["rumble"]==true
                           && event["slot"].as_u64().is_some_and(|v|v<4)
                           && ["low","high"].iter().all(|&k|event[k].as_u64().is_some_and(|v|v<=65535)){
                            player.command(&event).await?
                        }
                    }
                    Some("pause") if !grant.is_null() && event["paused"].is_boolean()=>{
                        follow=None;
                        let was_paused=paused;
                        paused=event["paused"]==true;
                        if was_paused && !paused && (!video || fallback) {
                            expired=Instant::now()+Duration::from_secs(15);
                        }
                        if paused {
                            timing=HostTiming::default();
                            let mut view=s.view.lock().unwrap();
                            s.desktop.pause(&mut view,&event);
                            drop(view);
                            attention.pause_clipboard(event["recovering"] == true);
                        }
                        player.command(&json!({"type":"configure","config":player_config(&input,&config,&grant,paused)})).await?;
                        #[cfg(target_os="macos")]
                        if paused && !was_paused && event["recovering"]!=true && input["nativePluginId"]=="terndock.remote" {
                            player.mac.suspend_video()?;
                        }
                        if !paused { s.view.lock().unwrap().adapter_pause=Some(event.clone()); }
                        s.emit(event)
                    }
                    Some("clipboard")=>{
                        if !paused && attention.in_foreground(s) && text_enabled(&config,&grant,"toViewer")
                            && let Some(text)=event["text"].as_str().filter(|t|!t.is_empty() && t.len()<=8192 && !t.contains('\0'))
                        {
                            attention.receive_text(text.to_owned()).await;
                        }
                    }
                    Some("error")=>return Err(event["message"].as_str().unwrap_or("远程连接失败").chars().take(512).collect()),
                    Some("closed")=>return Err("对方已结束共享".into()),
                    _=>return Err("扩展发送了未授权的消息".into())
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn stalled_player_preserves_framing_after_a_slow_restore() {
        use tokio::io::AsyncReadExt;
        let (mut writer, mut reader) = tokio::io::duplex(16);
        let packet = Packet(1, vec![0x52; 1024]);
        let next = Packet(2, vec![0x83; 12]);
        let send = async {
            write_player_packet(&packet, &mut writer).await.unwrap();
            write_player_packet(&next, &mut writer).await.unwrap();
        };
        let receive = async {
            assert_eq!(reader.read_u32().await.unwrap(), 1025);
            assert_eq!(reader.read_u8().await.unwrap(), 1);
            tokio::time::sleep(Duration::from_millis(2150)).await;
            let mut body = [0; 1024];
            reader.read_exact(&mut body).await.unwrap();
            assert_eq!(body, [0x52; 1024]);
            assert_eq!(reader.read_u32().await.unwrap(), 13);
            assert_eq!(reader.read_u8().await.unwrap(), 2);
            let mut tail = [0; 12];
            reader.read_exact(&mut tail).await.unwrap();
            assert_eq!(tail, [0x83; 12]);
        };
        tokio::join!(send, receive);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn stalled_player_times_out_control_and_reports_a_closed_pipe_separately() {
        let (mut writer, reader) = tokio::io::duplex(1);
        let request = Packet::json(&json!({"type":"focus"})).unwrap();
        let error = write_player_packet(&request, &mut writer).await.unwrap_err();
        assert!(error.contains("本机播放器") && error.contains("无响应"));
        drop(reader);
        let (mut writer, reader) = tokio::io::duplex(1);
        drop(reader);
        assert!(write_player_packet(&request, &mut writer).await.unwrap_err().contains("已停止"));
    }

    #[test]
    fn host_timing_is_bounded_to_one_report_and_does_not_count_capture_twice() {
        let mut timing = HostTiming::default();
        timing.push(&json!([
            [42,1000,2500,4000,500,1],
            [43,3000,3500,7000,1500,0],
            [44,0,0,0,0,2],
            [45,0]
        ]));
        let mut stats = json!({});
        timing.emit(&mut stats);
        assert_eq!(stats, json!({"hostSampleCount":2,"hostQueueDrops":1,
            "captureMs":2.0,"encodeMs":3.0,"uploadMs":1.0,"hostPipelineMs":6.5}));
        let mut next = json!({});
        timing.emit(&mut next);
        assert_eq!(next, json!({}));
    }

    #[test]
    fn typing_requires_both_grants_and_the_live_owning_window() {
        let mut view = super::super::View {
            ready: true,
            owner: "popup".into(),
            connection_id: uuid::Uuid::new_v4(),
            input: json!({"config":{"viewOnly":false,"clipboard":false}}),
            ..Default::default()
        };
        for (input, clipboard) in [(true, false), (false, true), (false, false), (true, true)] {
            view.adapter_grant = Some(json!({"permissions":{"input":input,"extra":{"clipboard":{"toHost":clipboard,"toViewer":false}}}}));
            assert_eq!(paste_target(&view, "popup").is_some(), input && clipboard);
        }
        assert!(paste_target(&view, "main").is_none());
        view.input["config"]["viewOnly"] = true.into();
        assert!(paste_target(&view, "popup").is_none());
        view.input["config"]["viewOnly"] = false.into();
        view.adapter_pause = Some(json!({"paused":true}));
        assert!(paste_target(&view, "popup").is_none());
        view.adapter_pause = None;
        let old = paste_target(&view, "popup").unwrap();
        view.accept_player_event(&json!({"type":"reconnecting"}));
        assert!(paste_target(&view, "popup").is_none());
        view.accept_player_event(&json!({"type":"ready"}));
        assert_ne!(paste_target(&view, "popup").unwrap(), old);
    }

    #[test]
    fn explicit_typing_fits_the_bridge_even_for_escaped_text_and_split_crlf() {
        let text = format!("{}\r\n{}", "\u{1}".repeat(8191), "中文📎".repeat(5000));
        let mut received = String::new();
        for part in desktop_text::text_parts(&text) {
            let packet =
                Packet::json(&json!({"type":"input","event":{"type":"text","text":part}})).unwrap();
            assert!(!part.ends_with('\r'));
            received.push_str(packet.value().unwrap()["event"]["text"].as_str().unwrap());
        }
        assert_eq!(received, text);
    }

    #[test]
    fn telemetry_keeps_video_delivery_separate_from_presentation() {
        let mut sample = json!({"bitrate":3.6,"fps":59.2});
        enrich_stats(
            &mut sample,
            &json!({"mbps":4.2,"videoGapPct":1.2,"rttMs":1.7}),
            &json!(24500),
        );
        assert_eq!(
            sample,
            json!({"bitrate":3.6,"fps":59.2,"videoGapPct":1.2,"latency":1.7,"targetBitrate":24.5})
        );
        let mut empty = json!({});
        enrich_stats(
            &mut empty,
            &json!({"videoGapPct":101,"rttMs":-1}),
            &json!(0),
        );
        assert_eq!(empty, json!({}));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_host_only_command_triggers_clipboard_exchange() {
        let mut input = json!({"nativePluginId":"terndock.remote","macHost":true});
        let config = json!({"remoteKeys":false,"lockMouse":false,"gameMode":false});
        for surface in [Value::Null, json!("window:editor")] {
            input["nativeSurfaceId"] = surface;
            assert_eq!(player_config(&input, &config, &json!({"input":true}), false)["macHost"],true);
            for vk in [b'C', b'X', b'V'] {
                for modifiers in [2, 8, 9, 10, 12] {
                    let key = json!({"type":"key","virtualKey":vk,"pressed":true,"modifiers":modifiers});
                    assert_eq!(clipboard_shortcut(&input, &config, &key), modifiers == 8);
                    assert!(!clipboard_shortcut(&input, &json!({"gameMode":true}), &key));
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_physical_game_chords_follow_live_keyboard_mode_without_pasting() {
        let mut input = json!({"nativePluginId":"terndock.remote","nativeSurfaceId":"app:direct"});
        let mut config = json!({"remoteKeys":false,"lockMouse":false,"gameMode":false});
        let ctrl = |vk: u8| json!({"type":"key","virtualKey":vk,"pressed":true,"modifiers":2});
        for id in ["app:direct", "window:direct"] {
            input["nativeSurfaceId"] = json!(id);
            for vk in [b'C', b'X', b'V'] {
                let key = ctrl(vk);
                assert!(clipboard_shortcut(&input, &config, &key));
                for toggle in ["remoteKeys", "lockMouse", "gameMode"] {
                    config[toggle] = json!(true);
                    assert!(!clipboard_shortcut(&input, &config, &key));
                    config[toggle] = json!(false);
                    assert!(clipboard_shortcut(&input, &config, &key));
                }
            }
        }
        let mut key = ctrl(b'V');
        key["modifiers"] = json!(8); // A physical Command/Windows key is not Ctrl.
        assert!(!clipboard_shortcut(&input, &config, &key));
        input["nativeSurfaceId"] = json!("window:g-demo");
        assert!(!clipboard_shortcut(&input, &config, &ctrl(b'V')));
        // Forwarding the Windows key on a full desktop does not disable Ctrl+V.
        config["remoteKeys"] = json!(true);
        input["nativeSurfaceId"] = json!("display:1");
        assert!(clipboard_shortcut(&input, &config, &ctrl(b'V')));
        input["nativeSurfaceId"] = Value::Null;
        assert!(clipboard_shortcut(&input, &config, &ctrl(b'V')));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_raw_app_keys_require_an_explicit_granted_application() {
        let config = json!({"viewOnly":false,"remoteKeys":true,"rawAppKeys":true});
        let grant = json!({"input":true});
        for id in ["app:direct", "window:direct", "display:1"] {
            let input = json!({"nativePluginId":"terndock.remote","nativeSurfaceId":id});
            assert_eq!(player_config(&input, &config, &grant, false)["rawAppKeys"], id != "display:1");
            assert_eq!(player_config(&input, &config, &grant, true)["rawAppKeys"], false);
            assert_eq!(player_config(&input, &config, &Value::Null, false)["rawAppKeys"], false);
        }
    }

    #[test]
    fn game_window_keys_are_local_to_the_granted_view() {
        let mut input = json!({"nativePluginId":"terndock.remote","nativeSurfaceId":"window:g-demo"});
        let config = json!({"viewOnly":false,"lockMouse":false,"gameMode":false,"gameWindow":true});
        let grant = json!({"input":true});
        let local = player_config(&input, &config, &grant, false);
        assert_eq!(local["gameWindow"], true);
        assert_eq!(local["lockMouse"], false);
        assert_eq!(local["gameMode"], false);
        assert_eq!(player_config(&input, &config, &grant, true)["gameWindow"], false);
        assert_eq!(player_config(&input, &config, &Value::Null, false)["gameWindow"], false);
        for id in ["window:library", "app:steam", "display:1"] {
            input["nativeSurfaceId"] = json!(id);
            assert_eq!(player_config(&input, &config, &grant, false)["gameWindow"], false);
        }
        input["nativeSurfaceId"] = json!("window:g-demo");
        input["nativePluginId"] = json!("other");
        assert_eq!(player_config(&input, &config, &grant, false)["gameWindow"], false);
    }

    #[test]
    fn local_controls_never_widen_peer_permissions() {
        let wide =
            json!({"viewOnly":false,"audio":true,"mcp":true,"remoteKeys":true,"clipboard":true});
        let none = allowed(&wide, &Value::Null, false);
        assert_eq!(none["viewOnly"], true);
        for k in ["audio", "mcp", "clipboard", "remoteKeys"] {
            assert_eq!(none[k], false);
        }
        let off = json!({"toHost":false,"toViewer":false});
        let full = json!({"input":true,"sound":true,"assistant":true,"gamepad":false,
            "extra":{
                "clipboard":{"toHost":true,"toViewer":false},"images":off,"files":off,
                "microphone":false,"applications":false,"virtualDisplays":false,
                "privacy":false,"curtain":false,"power":false
            }});
        assert!(check_grant(&full));
        assert_eq!(allowed(&wide, &full, false)["clipboard"], false);
        let mut one_way = wide.clone();
        one_way["extra"] = full["extra"].clone();
        assert_eq!(allowed(&one_way, &full, false)["clipboard"], true);
        assert_eq!(allowed(&one_way, &full, true)["clipboard"], false);
        one_way["extra"]["clipboard"] = json!({"toHost":false,"toViewer":true});
        assert_eq!(allowed(&one_way, &full, false)["clipboard"], false);
        assert_eq!(allowed(&wide, &full, true)["viewOnly"], true);
        assert_eq!(allowed(&wide, &full, false)["viewOnly"], false);
        assert!(!check_video(
            &json!({"width":8192,"height":8192,"fps":60,"codec":"h264"})
        ));
    }
}
