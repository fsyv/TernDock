//! Native desktop API 2. Only the signed process sees its own data directory.
//! Media is never base64 encoded or sent to a WebView.
use serde_json::{Value, json};
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    process::{ChildStdin, Command},
    sync::mpsc,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
pub(crate) mod transfer;
#[cfg(target_os = "macos")]
pub(crate) mod mac_clipboard;

// A UI confirmation refers to this connection and paste, not whichever
// contents happen to be on the clipboard when the user returns to the app.
pub(crate) fn paste_stamp(connection: uuid::Uuid, kind: &str, revision: u64) -> String {
    format!("{connection}:{kind}:{revision}")
}
const INVALID_DESKTOP_ADDRESS: &str = "此地址无法连接。请使用被控端显示的局域网 IPv4 地址，例如 192.168.1.10。";

pub(crate) fn desktop_address(address: &str) -> Result<std::net::Ipv4Addr, String> {
    address
        .trim()
        .parse::<std::net::Ipv4Addr>()
        .ok()
        .filter(|ip| ip.is_private() || ip.is_loopback())
        .ok_or_else(|| INVALID_DESKTOP_ADDRESS.to_owned())
}

// Treat adapter output as untrusted. Only known protocol errors are translated
// here. Never pass arbitrary JSON-RPC messages or process stderr to the UI.
fn check_open_reply(bytes: &[u8]) -> io::Result<()> {
    let reply = serde_json::from_slice::<Value>(bytes)
        .map_err(|_| io::Error::other("桌面扩展握手失败，请检查插件版本后重试。"))?;
    if reply == json!({"jsonrpc":"2.0","id":1,"result":{"api":2,"ready":true}}) {
        return Ok(());
    }
    if reply["jsonrpc"] == "2.0" && reply["id"] == 1 && reply.get("result").is_none() {
        match reply["error"]["code"].as_i64() {
            Some(-32012) => return Err(io::Error::other(INVALID_DESKTOP_ADDRESS)),
            Some(-32011) => return Err(io::Error::other("桌面扩展缺少运行组件，请重新安装插件后重试。")),
            Some(-32602) => return Err(io::Error::other("桌面扩展未接受连接参数，请检查地址、端口和插件版本。")),
            _ => {}
        }
    }
    Err(io::Error::other("桌面扩展接口不匹配，请检查插件版本后重试。"))
}

fn opening_error(error: io::Error) -> String {
    match error.kind() {
        io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset =>
            "本机桌面扩展在初始化时退出。请检查插件是否启用、版本是否匹配，然后重试。".to_owned(),
        _ => error.to_string(),
    }
}

pub struct Packet(pub u8, pub Vec<u8>);
impl Packet {
    pub fn json(v: &Value) -> Result<Self, String> {
        let body = serde_json::to_vec(v).map_err(err)?;
        if body.len() > 65536 && body.len() <= 1_048_576 && v["type"] == "applications" {
            return Ok(Self(5, body));
        }
        if body.len() > 65536 {
            return Err("控制消息超出限制".into());
        }
        Ok(Self(0, body))
    }
    pub fn value(&self) -> Result<Value, String> {
        if self.0 != 0 {
            return Err("无效的控制消息".into());
        }
        serde_json::from_slice(&self.1).map_err(|_| "扩展返回了无效消息".into())
    }
    pub async fn send(&self, w: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        w.write_u32((self.1.len() + 1) as u32).await?;
        w.write_u8(self.0).await?;
        w.write_all(&self.1).await?;
        w.flush().await
    }
    async fn read(r: &mut (impl AsyncRead + Unpin)) -> io::Result<Self> {
        let len = r.read_u32().await?;
        let tag = r.read_u8().await?;
        match (tag, len) {
            // Tags 3/4 add a nonzero big-endian local view id before the
            // original video/audio body. Enforce the same payload limits.
            (0, 3..=65537) | (1, 11..=8388618) | (2, 2..=1276)
            | (3, 15..=8388622) | (4, 6..=1280) | (5, 65538..=1_048_577) => (),
            _ => return Err(io::Error::other("扩展返回了不支持的帧")),
        }
        let mut body = vec![0; len as usize - 1];
        r.read_exact(&mut body).await?;
        let payload = if matches!(tag, 3 | 4) {
            if body.starts_with(&[0; 4]) {
                return Err(io::Error::other("无效的画面编号"));
            }
            &body[4..]
        } else {
            &body[..]
        };
        if matches!(tag, 1 | 3) {
            let bytes = &payload[9..];
            let annex = matches!(bytes, [0,0,1,_,..] | [0,0,0,1,_,..]);
            let obu = bytes.len() >= 4 && bytes[0] & 0x83 == 2 && bytes[0] & 0x78 != 0;
            if payload[0] > 1 || !(annex || obu) {
                return Err(io::Error::other("帧格式错误"));
            }
        }
        // Large local frames are reserved for application catalogs.
        if tag == 5 {
            let catalog: Value = serde_json::from_slice(&body)?;
            if !matches!(catalog["type"].as_str(), Some("applications" | "surfaces")) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            return Ok(Self(0, body));
        }
        Ok(Self(tag, body))
    }
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// A newly extracted executable can still have a temporary writer. Retry only
// CreateProcess sharing conflicts, never a handshake or an already running child.
#[cfg(windows)]
async fn spawn_windows<T>(
    cancel: &CancellationToken,
    mut spawn: impl FnMut() -> io::Result<T>,
) -> Result<T, String> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const CANCELLED: &str = "桌面扩展启动已取消";
    let mut delays = [50, 100, 200, 400].into_iter();
    loop {
        if cancel.is_cancelled() {
            return Err(CANCELLED.into());
        }
        match spawn() {
            Ok(child) => return Ok(child),
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                let Some(ms) = delays.next() else {
                    return Err("桌面扩展文件仍被占用，请稍后重试。".into());
                };
                tokio::select! {
                    _ = cancel.cancelled() => return Err(CANCELLED.into()),
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                }
            }
            Err(e) => return Err(err(e)),
        }
    }
}

pub struct Child {
    child: tokio::process::Child,
    input: Option<ChildStdin>,
    capabilities: Value,
    pub packets: mpsc::Receiver<Packet>,
    pub cancel: CancellationToken,
    pub cleanup: Option<Box<dyn FnOnce() + Send>>,
    directory: Option<tempfile::TempDir>,
}
impl Child {
    pub fn allows(&self, grant: &Value) -> bool {
        valid_grant(grant) && within_capabilities(&self.capabilities, grant)
    }
    pub fn supports(&self, key: &str) -> bool {
        self.capabilities.as_array().is_some_and(|caps| caps.iter().any(|c| c == key))
    }
    pub fn allows_config(&self, config: &Value) -> bool {
        config["extra"].is_null()
            || (valid_extra(&config["extra"])
                && within_capabilities(&self.capabilities, &json!({"extra":config["extra"]})))
    }
    pub async fn launch(
        mut command: Command,
        params: Value,
        directory: tempfile::TempDir,
        cancel: CancellationToken,
    ) -> Result<Self, String> {
        let capabilities = params["capabilities"].clone();
        command
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        let mut child = spawn_windows(&cancel, || command.spawn()).await?;
        #[cfg(not(windows))]
        let mut child = command.spawn().map_err(err)?;
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let request =
            json!({"jsonrpc":"2.0","id":1,"method":"native.open","params":params}).to_string();
        let opening = async {
            input
                .write_all(
                    format!("Content-Length: {}\r\n\r\n{}", request.len(), request).as_bytes(),
                )
                .await?;
            input.flush().await?;
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") && header.len() < 64 {
                header.push(output.read_u8().await?)
            }
            let len = std::str::from_utf8(&header)
                .ok()
                .and_then(|s| s.strip_prefix("Content-Length: "))
                .and_then(|s| s.strip_suffix("\r\n\r\n"))
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| *n <= 4096)
                .ok_or_else(|| io::Error::other("扩展握手格式错误"))?;
            let mut bytes = vec![0; len];
            output.read_exact(&mut bytes).await?;
            check_open_reply(&bytes)
        };
        if let Err(e) = timeout(Duration::from_secs(8), opening)
            .await
            .map_err(|_| "本机桌面扩展启动超时，请检查插件后重试。".to_string())
            .and_then(|r| r.map_err(opening_error))
        {
            let _ = child.kill().await;
            return Err(e);
        }
        let (tx, packets) = mpsc::channel(4);
        let stop = cancel.clone();
        // A partial read must not be cancelled by a concurrent input event.
        tokio::spawn(async move {
            loop {
                let packet = tokio::select! {_=stop.cancelled()=>break,result=Packet::read(&mut output)=>result};
                let Ok(packet) = packet else { break };
                if tx.send(packet).await.is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input: Some(input),
            capabilities,
            packets,
            cancel,
            cleanup: None,
            directory: Some(directory),
        })
    }
    pub async fn send(&mut self, v: &Value) -> Result<(), String> {
        let p = Packet::json(v)?;
        let input = self.input.as_mut().ok_or("扩展连接已关闭")?;
        let result = timeout(Duration::from_secs(2), p.send(input))
            .await
            .map_err(|_| "本机桌面扩展无响应，请重新连接。".to_owned())
            .and_then(|write| write.map_err(err));
        if result.is_err() {
            // A partial write invalidates framing, including for the final stop packet.
            self.input.take();
        }
        result
    }
    #[cfg(any(windows, target_os = "macos"))]
    pub async fn close_host(&mut self) {
        // EOF releases the Host's control, audio and temporary display leases.
        // stopSharing would additionally revoke the user's saved standby
        // choice. The caller handles that only on an explicit stop or removal.
        drop(self.input.take());
        self.packets.close();
        let _ = timeout(Duration::from_millis(2200), self.child.wait()).await;
        // Child::drop still kills a stalled process.
    }
    #[cfg(any(target_os = "macos", test))]
    pub async fn check_probe(mut self) -> Result<(), String> {
        let status = timeout(Duration::from_secs(4), self.child.wait())
            .await
            .map_err(|_| "本机桌面扩展自检超时，请重试。".to_owned())?
            .map_err(err)?;
        if !status.success() {
            return Err("扩展自检未通过".into());
        }
        Ok(())
    }
}
// Enforce the reviewed manifest even for an automatic reconnection where
// the adapter has its own previously confirmed device record.
const DIRECTIONS: [&str; 2] = ["toHost", "toViewer"];
// The wire never carries command lines, process names, flags or user paths.
// Only the authenticated root view can initiate an action. Local Host settings
// can only cancel an already announced countdown for that same session.
pub(crate) fn power_event(raw: &Value) -> Result<Value, String> {
    let invalid = "无效的电源操作";
    let pending = raw["state"] == "pending";
    if raw["type"] != "power" || !matches!(raw["action"].as_str(), Some("restart"|"shutdown"|"sleep"))
        || !matches!(raw["state"].as_str(), Some("pending"|"confirming"|"cancelled"|"failed"|"requested"))
        || !matches!(raw["requestId"].as_u64(), Some(1..=4_294_967_295))
        || !raw["seconds"].as_u64().is_some_and(|s| s <= 15 && (pending || s == 0))
    { return Err(invalid.into()); }
    let mut result = json!({"type":"power","action":raw["action"],"requestId":raw["requestId"],
        "seconds":raw["seconds"],"state":raw["state"]});
    if pending {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid)?.as_millis() as u64;
        // Adapter and UI share this machine's clock. Preserve elapsed time
        // in the IPC queue, and never let an adapter extend the local limit.
        let deadline = raw["deadline"].as_u64().filter(|&d| d > 0).ok_or(invalid)?;
        result["deadline"] = json!(deadline.min(now + raw["seconds"].as_u64().unwrap() * 1000));
    }
    if let Some(text) = raw["error"].as_str().filter(|s| s.len() <= 512 && !s.chars().any(char::is_control)) {
        result["error"] = json!(text);
    }
    Ok(result)
}

const BASE: [&str; 4] = ["input", "sound", "assistant", "gamepad"];
const TOGGLES: [&str; 6] = ["microphone", "applications", "virtualDisplays", "privacy", "curtain", "power"];
const TRANSFERS: [&str; 3] = ["clipboard", "images", "files"];

fn valid_extra(extra: &Value) -> bool {
    extra.as_object().is_some_and(|o| o.len() == TOGGLES.len() + TRANSFERS.len())
        && TOGGLES.iter().all(|&k| extra[k].is_boolean())
        && TRANSFERS.iter().all(|&k| extra[k].as_object().is_some_and(|o| o.len() == 2)
            && DIRECTIONS.iter().all(|&d| extra[k][d].is_boolean()))
}

pub(crate) fn valid_grant(p: &Value) -> bool {
    p.as_object().is_some_and(|o| o.len() == BASE.len() + usize::from(o.contains_key("extra")))
        && BASE.iter().all(|&k| p[k].is_boolean())
        && p.get("extra").is_none_or(valid_extra)
        && (p["input"] == true || (p["assistant"] != true && p["gamepad"] != true
            && p["extra"]["power"] != true && p["extra"]["curtain"] != true))
}

pub(crate) fn text_allowed(p: &Value, direction: &str) -> bool {
    p["extra"]["clipboard"][direction] == true
}

pub(crate) fn within_grant(requested: &Value, limit: &Value) -> bool {
    valid_grant(requested) && valid_grant(limit)
        && BASE.iter().all(|&k| requested[k] != true || limit[k] == true)
        && TOGGLES.iter().all(|&k| requested["extra"][k] != true || limit["extra"][k] == true)
        && TRANSFERS.iter().all(|&k| DIRECTIONS.iter().all(|&d|
            requested["extra"][k][d] != true || limit["extra"][k][d] == true))
}

fn within_capabilities(capabilities: &Value, grant: &Value) -> bool {
    let Some(caps) = capabilities.as_array() else {
        return false;
    };
    BASE.iter()
        .all(|&key| {
            let cap = if key == "sound" { "audio" } else { key };
            grant[key] != true || caps.iter().any(|c| c == cap)
        })
        && (grant["input"] == true || (grant["assistant"] != true && grant["gamepad"] != true))
        && TOGGLES.iter().all(|&key| grant["extra"][key] != true || caps.iter().any(|c| c == key))
        && TRANSFERS.iter().all(|&key| caps.iter().any(|c| c == key)
            || !DIRECTIONS.iter().any(|&d| grant["extra"][key][d] == true))
}
impl Drop for Child {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = self.child.start_kill();
        let cleanup = self.cleanup.take();
        let dir = self.directory.take();
        tauri::async_runtime::spawn_blocking(move || {
            if let Some(dir) = dir {
                let path = dir.path().to_owned();
                if dir.close().is_err() {
                    for _ in 0..30 {
                        std::thread::sleep(Duration::from_millis(50));
                        if !path.exists() || std::fs::remove_dir_all(&path).is_ok() {
                            break;
                        }
                    }
                }
            }
            if let Some(done) = cleanup {
                done()
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_countdown_preserves_elapsed_time_and_rejects_unbounded_requests() {
        let base = json!({"type":"power","action":"restart","state":"pending","seconds":15,
            "requestId":1, "deadline":1000, "force":true});
        let clean = power_event(&base).unwrap();
        assert_eq!(clean["deadline"], 1000);
        let mut late = base.clone();
        late["deadline"] = json!(u64::MAX);
        assert!(power_event(&late).unwrap()["deadline"].as_u64().unwrap() < u64::MAX);
        assert!(clean.get("force").is_none());
        for (field, value) in [
            ("requestId", json!(0)), ("requestId", json!(4294967296u64)), ("action",json!("custom")),
            ("deadline", Value::Null), ("deadline", json!(0)), ("seconds", json!(16)), ("state", json!("requested")), ("seconds", json!(-1)),
        ] {
            let mut invalid = base.clone();
            invalid[field] = value;
            assert!(power_event(&invalid).is_err());
        }
        let mut handoff = base;
        handoff["state"] = json!("confirming");
        handoff["seconds"] = json!(0);
        assert!(power_event(&handoff).unwrap().get("deadline").is_none());
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn spawn_windows_retries_sharing_only_and_stops_on_success() {
        let cancel = CancellationToken::new();
        let mut attempts = 0;
        let child = spawn_windows(&cancel, || {
            attempts += 1;
            match attempts {
                1 => Err(io::Error::from_raw_os_error(32)),
                2 => Ok(42),
                _ => panic!("the child already started"),
            }
        }).await.unwrap();
        assert_eq!(child, 42);
        let denied = spawn_windows::<()>(&cancel, || {
            attempts += 1;
            Err(io::Error::from_raw_os_error(5))
        }).await.unwrap_err();
        assert_eq!(denied, io::Error::from_raw_os_error(5).to_string());
        assert_eq!(attempts, 3);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn spawn_windows_stops_after_bounded_sharing_conflicts() {
        let mut attempts = 0;
        let error = spawn_windows::<()>(&CancellationToken::new(), || {
            attempts += 1;
            Err(io::Error::from_raw_os_error(32))
        }).await.unwrap_err();
        assert_eq!(attempts, 5);
        assert!(error.contains("文件仍被占用"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn spawn_windows_cancellation_prevents_first_or_subsequent_launch() {
        let cancel = CancellationToken::new();
        let mut attempts = 0;
        let (result, ()) = tokio::join!(
            biased;
            spawn_windows::<()>(&cancel, || {
                attempts += 1;
                Err(io::Error::from_raw_os_error(32))
            }),
            async { cancel.cancel() }
        );
        assert!(result.unwrap_err().contains("取消"));
        assert_eq!(attempts, 1);
        assert!(spawn_windows::<()>(&cancel, || panic!("already cancelled")).await.is_err());
    }

    #[test]
    fn desktop_endpoint_and_adapter_rejections_are_consistent() {
        for address in ["127.0.0.1", " 192.168.8.1 ", "10.0.0.1", "172.31.255.1"] {
            assert!(desktop_address(address).is_ok());
        }
        for bad in ["169.254.12.34", "0.0.0.0", "172.32.1.1", "127.01.1.1", "::1", "8.8.8.8"] {
            assert_eq!(desktop_address(bad).unwrap_err(), INVALID_DESKTOP_ADDRESS);
        }
        let rejected = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32012,"message":"never display this"}}"#;
        assert_eq!(opening_error(check_open_reply(rejected).unwrap_err()), INVALID_DESKTOP_ADDRESS);
        assert!(opening_error(io::ErrorKind::UnexpectedEof.into()).contains("扩展在初始化时退出"));
        assert!(check_open_reply(br#"{"jsonrpc":"2.0","id":1,"result":{"api":2,"ready":true}}"#).is_ok());
    }
    #[test]
    fn remembered_grants_are_capped_by_the_current_package() {
        let caps = json!(["lan", "audio", "input"]);
        let mut grant = json!({"input":true, "sound":true, "assistant":false, "gamepad":false});
        assert!(within_capabilities(&caps, &grant));
        assert!(valid_grant(&grant));
        grant["clipboard"] = json!(true);
        assert!(!valid_grant(&grant));
        grant.as_object_mut().unwrap().remove("clipboard");
        grant["assistant"] = json!(true);
        assert!(!within_capabilities(&caps, &grant));
        grant["input"] = json!(false);
        assert!(!within_capabilities(
            &json!(["audio", "assistant", "input"]),
            &grant
        ));
    }

    #[tokio::test]
    async fn multiplexed_media_is_bounded_and_cannot_masquerade_as_primary() {
        for (route, accepted) in [(0u32, false), (608, true)] {
            let mut sample = route.to_be_bytes().to_vec();
            sample.extend_from_slice(&[1,0,0,0,6,0,0,0,7,0,0,1,5]);
            let mut wire = vec![];
            Packet(3, sample).send(&mut wire).await.unwrap();
            assert_eq!(Packet::read(&mut &wire[..]).await.is_ok(), accepted);
        }
        for tag in [3, 4] {
            let wire = [255u8,255,255,255,tag];
            assert!(Packet::read(&mut &wire[..]).await.is_err());
        }
    }

    #[test]
    fn transfers_require_each_direction_and_its_package_capability() {
        let no = json!({"toHost":false,"toViewer":false});
        let grant = json!({"input":true,"assistant":false,"gamepad":false,"sound":false,
            "extra":{
                "clipboard":{"toHost":false,"toViewer":true},"files":no,"images":no,
                "microphone":false,"applications":false,"virtualDisplays":false,
                "privacy":false,"curtain":false,"power":false
            }});
        assert!(within_grant(&grant, &grant));
        let mut more = grant.clone();
        more["extra"]["clipboard"]["toHost"] = true.into();
        assert!(within_grant(&grant, &more));
        assert!(!within_grant(&more, &grant));
        let caps = json!(["lan","input","clipboard"]);
        assert!(within_capabilities(&caps, &grant));
        assert!(!within_capabilities(&json!(["lan","input"]), &grant));
        more["extra"]["files"]["toHost"] = true.into();
        assert!(!within_capabilities(&caps, &more));
        more["extra"].as_object_mut().unwrap().remove("power");
        assert!(!valid_grant(&more));
    }

    #[tokio::test]
    async fn large_catalogs_do_not_raise_the_limit_for_other_controls() {
        let payload = "a".repeat(70_000);
        let mut wire = vec![];
        let msg = json!({"type":"applications","paths":[payload]});
        Packet::json(&msg).unwrap().send(&mut wire).await.unwrap();
        assert_eq!(wire[4], 5);
        assert_eq!(Packet::read(&mut &wire[..]).await.unwrap().value().unwrap(), msg);
        let other = json!({"type":"focus","text":payload});
        assert!(Packet::json(&other).is_err());
        wire.clear();
        Packet(5, serde_json::to_vec(&other).unwrap()).send(&mut wire).await.unwrap();
        assert!(Packet::read(&mut &wire[..]).await.is_err());
        assert!(Packet::read(&mut &[0,16,0,2,5][..]).await.is_err());
    }

    #[tokio::test]
    async fn reject_non_media_or_oversized_before_allocating() {
        for bytes in [
            &[255u8; 5][..],
            &[0, 1, 0, 2, 0],
            &[0, 0, 0, 2, 1, 0],
            &[0, 0, 0, 4, 7, 0, 0, 0],
        ] {
            assert!(Packet::read(&mut &bytes[..]).await.is_err());
        }
        let original = json!({"type":"focus","active":true});
        let mut wire = vec![];
        Packet::json(&original)
            .unwrap()
            .send(&mut wire)
            .await
            .unwrap();
        assert_eq!(
            Packet::read(&mut &wire[..]).await.unwrap().value().unwrap(),
            original
        );
    }
}
