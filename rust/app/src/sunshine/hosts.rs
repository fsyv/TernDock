use super::{Streams, error, field};
use deskferry_sunshine::{Host, Identity, PairedHost};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    net::{Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::{AppHandle, Manager};
use tempfile::NamedTempFile;
use uuid::Uuid;
#[cfg(windows)]
use windows_dpapi::{Scope, decrypt_data, encrypt_data};

#[cfg(windows)]
pub(super) const PAIR_FILE: &str = "pair.dpapi";
#[cfg(target_os = "macos")]
pub(super) const PAIR_FILE: &str = "pair.keychain";

#[derive(Deserialize, Serialize)]
struct Pairing {
    server_id: String,
    server_certificate: Vec<u8>,
    certificate: Vec<u8>,
    private_key: Vec<u8>,
}

impl Drop for Pairing {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.private_key);
    }
}

impl Pairing {
    fn authenticate(&self, host: &Host) -> Result<PairedHost, String> {
        if host.info.id != self.server_id {
            return Err("该地址对应另一台电脑，请检查地址或重新配对。".into());
        }
        let identity = Identity::from_pem(&self.certificate, &self.private_key).map_err(error)?;
        host.paired(&identity, &self.server_certificate)
            .map_err(error)
    }
}

pub(super) fn directory(app: &AppHandle, id: &str) -> Result<PathBuf, String> {
    if id.is_empty() || id.len() > 1024 {
        return Err("主机 ID 无效".into());
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, id.as_bytes());
    let key = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(app
        .path()
        .app_local_data_dir()
        .map_err(error)?
        .join("sunshine")
        .join(key))
}

pub(super) fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("无效的配置路径")?;
    fs::create_dir_all(dir).map_err(error)?;
    let mut file = NamedTempFile::new_in(dir).map_err(error)?;
    file.write_all(data).map_err(error)?;
    file.as_file().sync_all().map_err(error)?;
    file.persist(path).map_err(error)?;
    Ok(())
}

fn read_pair(_app: &AppHandle, dir: &Path) -> Result<Option<(Pairing, Vec<u8>)>, String> {
    let bytes = match fs::read(dir.join(PAIR_FILE)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(error(err)),
    };
    #[cfg(target_os = "macos")]
    let secret = zeroize::Zeroizing::new(
        crate::credentials::unprotect(_app, std::str::from_utf8(&bytes).map_err(error)?)
            .ok_or("无法通过钥匙串解密串流配对记录，请检查权限。")?
            .into_bytes(),
    );
    #[cfg(windows)]
    let secret = zeroize::Zeroizing::new(decrypt_data(&bytes, Scope::User, None).map_err(error)?);
    let pair = serde_json::from_slice(&secret).map_err(error)?;
    Ok(Some((pair, bytes)))
}

pub(super) fn endpoint(input: &Value) -> Result<String, String> {
    let address = field(input, "address")?.trim();
    let port = input["port"]
        .as_u64()
        .filter(|n| (1..=65535).contains(n))
        .ok_or("端口无效")?;
    let host = address.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        return Ok(format!("[{ip}]:{port}"));
    }
    if host.is_empty()
        || host.contains([':', '/', '\\', '@', '#', '?', '%', '[', ']'])
        || host.chars().any(char::is_whitespace)
    {
        return Err("请输入主机 IP 或域名，端口请在更多设置中填写。".into());
    }
    Ok(format!("{host}:{port}"))
}

pub(super) fn discover() -> Result<Value, String> {
    let entries = deskferry_sunshine::discover(Duration::from_secs(3)).map_err(error)?;
    Ok(Value::Array(entries.into_iter().filter_map(|entry| {
        let socket: SocketAddr = entry.address.parse().ok()?;
        Some(json!({"name":entry.name,"address":socket.ip().to_string(),"port":socket.port()}))
    }).collect()))
}

pub(super) fn paired(app: &AppHandle, input: &Value) -> Result<PairedHost, String> {
    let dir = directory(app, field(input, "hostId")?)?;
    let (pair, _) = read_pair(app, &dir)?.ok_or("请先配对 Sunshine 主机")?;
    let client = pair.authenticate(&Host::probe(&endpoint(input)?).map_err(error)?)?;
    let info = client.info().map_err(error)?;
    if !info.paired || info.id != pair.server_id {
        return Err("主机配对已失效，请重新配对".into());
    }
    Ok(client)
}

pub(super) fn same_machine(a: &Value, b: &Value) -> bool {
    fn key(value: &Value) -> Option<String> {
        let name = value
            .get("address")?
            .as_str()?
            .trim()
            .trim_end_matches('.')
            .trim_matches(['[', ']']);
        if name.is_empty() {
            return None;
        }
        Some(
            name.parse::<std::net::IpAddr>()
                .map(|ip| ip.to_canonical().to_string())
                .unwrap_or_else(|_| name.to_ascii_lowercase()),
        )
    }
    key(a).is_some_and(|k| Some(k) == key(b))
}

fn inventory(list: &deskferry_sunshine::DisplayList) -> Value {
    let displays = list
        .displays
        .iter()
        .map(|d| {
            json!({
                "id":d.id, "name":d.label(), "number":d.index.saturating_add(1), "primary":d.primary,
                "selectable":list.active_stable_display(&d.id).is_some(),
                "active":d.activity == deskferry_sunshine::DisplayActivity::Active,
                "isVirtual":d.kind == deskferry_sunshine::DisplayKind::FoundationVirtual,
                "width":d.width, "height":d.height
            })
        })
        .collect::<Vec<_>>();
    json!({"displays":displays,"vddState":list.vdd.as_ref().map(|v| &v.state)})
}

pub(super) fn display_request(
    session: &super::Session,
    owner: &str,
    action: &str,
    input: &Value,
) -> Result<Value, String> {
    let generation = session.view.lock().unwrap().generation;
    let check = || {
        session
            .app
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        let view = session.view.lock().unwrap();
        if view.owner != owner || !view.ready || view.stopped || view.generation != generation {
            return Err("串流会话已变化，请在当前窗口重试".to_owned());
        }
        Ok(view.input.clone())
    };
    let saved = check()?;
    let client = paired(&session.app, &saved)?;
    let info = client.info().map_err(error)?;
    if action == "displayScale" {
        let target = client.current_display().map_err(error)?;
        let scale = input["scale"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("无效的缩放比例")?;
        if target.id.is_empty()
            || input["displayId"] != target.id
            || !target.scale_set_supported
            || !target.supported_scales.contains(&scale)
        {
            return Err("当前屏幕或可用缩放比例已改变，请刷新后重试".into());
        }
        check()?;
        let change = client.set_display_scale(&target.id, scale).map_err(error)?;
        return Ok(
            json!({"effective":change.effective_immediately && change.current_scale_percent == Some(scale),
            "restartRequired":change.restart_required}),
        );
    }
    let mut result = inventory(&client.displays().map_err(error)?);
    result["captureOutputId"] = json!(info.capture_output_id);
    if let Ok(current) = client.current_display() {
        result["currentId"] = json!(current.id);
        // Live capture can refer to a VDD that the cached /displays omits.
        // Keep this separate from the list of selectable, active outputs.
        let name = current.name.trim();
        result["currentName"] = json!(if name.is_empty() {
            current.system_name.as_str()
        } else {
            name
        });
        result["currentVirtual"] = json!(
            deskferry_sunshine::DisplayKind::from_host_name(name)
                == deskferry_sunshine::DisplayKind::FoundationVirtual
        );
        if current.scale_set_supported {
            result["scales"] = json!(current.supported_scales);
            result["scale"] = json!(current.scale_percent);
        }
    }
    check()?;
    Ok(result)
}

pub(super) fn probe(app: &AppHandle, input: &Value) -> Result<Value, String> {
    let host = Host::probe(&endpoint(input)?).map_err(error)?;
    let dir = directory(app, field(input, "hostId")?)?;
    let mut result = json!({"name":host.info.name,"displays":[]});
    let mut paired = false;
    if let Some((pair, _)) = read_pair(app, &dir)? {
        let client = pair.authenticate(&host)?;
        let info = match client.info() {
            Ok(info) => info,
            // Only a response from the pinned peer can reject a saved pairing.
            // Keep it until a replacement has passed the full pairing handshake.
            Err(deskferry_sunshine::Error::Host { status: 401, .. }) => {
                result["paired"] = json!(false);
                result["pairingRejected"] = json!(true);
                return Ok(result);
            }
            Err(err) => return Err(format!("无法验证已配对主机。{err}")),
        };
        paired = info.paired && info.id == pair.server_id;
        if paired && let Ok(list) = client.displays() {
            result["captureOutputId"] = json!(info.capture_output_id);
            let mut screens = inventory(&list);
            result["displays"] = screens["displays"].take();
            result["vddState"] = screens["vddState"].take();
        }
    }
    result["paired"] = json!(paired);
    Ok(result)
}

fn pairing_error(err: deskferry_sunshine::Error) -> String {
    use deskferry_sunshine::Error;
    match err {
        Error::Timeout("等待主机确认 PIN") | Error::Host { status: 408, .. } => {
            "本次配对请求已超时。请重新配对，在 Sunshine 中选择最新的 TernDock 请求并输入新 PIN。"
                .into()
        }
        Error::Host { status: 429, .. } => {
            "主机正在限制配对次数。请先处理 Sunshine 中过期的待配对请求，稍后再试。".into()
        }
        Error::Network { stage, source } => {
            let reason = if source.is_connect() {
                "无法建立连接"
            } else {
                "连接中断，未收到完整响应"
            };
            format!("配对失败（{stage}）：{reason}。")
        }
        other => other.to_string(),
    }
}

pub(super) fn pairing(
    app: &AppHandle,
    owner: &str,
    action: &str,
    input: &Value,
) -> Result<Value, String> {
    let id = field(input, "hostId")?;
    let dir = directory(app, id)?;
    let streams = app.state::<Streams>();
    let ticket = (
        if action == "forget" {
            Uuid::nil()
        } else {
            Uuid::parse_str(field(input, "attemptId")?).map_err(|_| "配对请求标识无效")?
        },
        owner.to_owned(),
    );
    {
        let mut active = streams.pairings.lock().unwrap();
        app.state::<crate::app_lock::AppLock>().require_unlocked()?;
        if action != "pair" {
            if action == "forget" || active.get(id) == Some(&ticket) {
                active.remove(id);
            }
            if action == "forget" {
                match fs::remove_file(dir.join(PAIR_FILE)) {
                    Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error(err));
                    }
                    _ => {}
                }
            }
            return Ok(Value::Null);
        }
        if active.contains_key(id) {
            return Err("这台主机正在配对，请返回已打开的配对标签页。".to_owned());
        }
        active.insert(id.to_owned(), ticket.clone());
    }
    let attempt = (|| {
        let host = Host::probe(&endpoint(input)?)
            .map_err(|err| format!("无法读取 Sunshine 主机信息。{err}"))?;
        let identity = Identity::generate().map_err(error)?;
        if streams.pairings.lock().unwrap().get(id) != Some(&ticket) {
            return Err("配对已取消".to_owned());
        }
        let pin = field(input, "pin")?;
        let request_name = format!("TernDock-{:08X}", ticket.0.as_fields().0);
        // Pairing verifies both PairStatus and the host ID over pinned
        // TLS. Persist immediately instead of opening another TLS session.
        let certificate = host
            .pair_named_while(&identity, pin, &request_name, || {
                streams.pairings.lock().unwrap().get(id) == Some(&ticket)
            })
            .map_err(pairing_error)?;
        let secret = Pairing {
            server_id: host.info.id,
            server_certificate: certificate,
            certificate: identity.certificate_pem().to_vec(),
            private_key: identity.private_key_pem().map_err(error)?.into_bytes(),
        };
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&secret).map_err(error)?);
        #[cfg(windows)]
        let encrypted = encrypt_data(&bytes, Scope::User, None).map_err(error)?;
        #[cfg(target_os = "macos")]
        let encrypted =
            crate::credentials::protect(app, std::str::from_utf8(&bytes).map_err(error)?)?
                .ok_or("无法使用钥匙串保护串流私钥，未保存配对。")?
                .into_bytes();
        Ok::<_, String>(encrypted)
    })();
    let mut active = streams.pairings.lock().unwrap();
    if active.get(id) != Some(&ticket) {
        return Err("配对已取消".into());
    }
    active.remove(id);
    app.state::<crate::app_lock::AppLock>().require_unlocked()?;
    write(&dir.join(PAIR_FILE), &attempt?)
        .map_err(|err| format!("主机已确认配对，但本机保存配对信息失败。{err}"))?;
    Ok(Value::Null)
}

fn app_id(input: &Value) -> Result<u32, String> {
    input["appId"]
        .as_u64()
        .and_then(|id| u32::try_from(id).ok())
        .filter(|id| *id > 0)
        .ok_or_else(|| "应用编号无效".to_string())
}

fn select_application<'a>(
    apps: &'a [deskferry_sunshine::App],
    input: &Value,
) -> Result<&'a deskferry_sunshine::App, String> {
    let requested = input.get("appId").map(|_| app_id(input)).transpose()?;
    let mut matches = apps.iter().filter(|app| match requested {
        Some(id) => app.id == id,
        None => app.is_desktop(),
    });
    let target = matches.next().ok_or(if requested.is_some() {
        "主机上找不到此应用，请刷新应用列表。"
    } else {
        "请在 Sunshine 应用列表中启用“桌面”或 Desktop。"
    })?;
    if matches.next().is_some()
        || requested.is_some() && input["appName"].as_str() != Some(target.name.as_str())
    {
        return Err("应用信息已变化或存在重复，请刷新应用列表。".into());
    }
    Ok(target)
}

pub(super) fn applications(app: &AppHandle, action: &str, input: &Value) -> Result<Value, String> {
    use base64::Engine;
    let client = paired(app, input)?;
    if action == "appPoster" {
        let poster = client.poster(app_id(input)?).map_err(error)?;
        let mime = if poster.starts_with(b"\x89PNG") {
            "image/png"
        } else if poster.starts_with(b"\xff\xd8") {
            "image/jpeg"
        } else if poster.starts_with(b"RIFF") && poster.get(8..12) == Some(b"WEBP") {
            "image/webp"
        } else {
            return Err("未知封面格式".into());
        };
        return Ok(json!(format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(poster)
        )));
    }
    let apps = client.apps().map_err(error)?;
    let info = client.info().map_err(error)?;
    if action == "applications" {
        return Ok(json!({"apps":apps,"current":info.current_app}));
    }
    let expected = app_id(input)?;
    select_application(&apps, input)?;
    if info.current_app != Some(expected) {
        return Err("主机运行状态已变化，请刷新后重试。".into());
    }
    client.cancel_checked(&info.id, expected, || false)?;
    Ok(Value::Null)
}

#[test]
fn application_selection_never_substitutes_a_different_target() {
    let mut apps = vec![];
    for (id, name) in [(3, "Editor"), (7, "Desktop")] {
        apps.push(deskferry_sunshine::App {
            id,
            name: name.into(),
            hdr: false,
            kind: String::new(),
            art_version: String::new(),
        });
    }
    let request = json!({"appId":3,"appName":"Editor"});
    assert_eq!(select_application(&apps, &json!({})).unwrap().id, 7);
    assert_eq!(select_application(&apps, &request).unwrap().id, 3);
    assert!(select_application(&apps, &json!({"appId":3,"appName":"Old"})).is_err());
    assert!(select_application(&apps, &json!({"appId":4294967299u64,"appName":"Editor"})).is_err());
    apps.push(apps[0].clone());
    assert!(select_application(&apps, &request).is_err());
}

pub(super) struct Prepared {
    pub address: String,
    pub app_id: u32,
    #[cfg(windows)]
    pub encrypted: Vec<u8>,
    #[cfg(target_os = "macos")]
    pub client: PairedHost,
    #[cfg(target_os = "macos")]
    pub info: deskferry_sunshine::ServerInfo,
}

pub(super) fn prepare(app: &AppHandle, input: &Value, peers: &[Value]) -> Result<Prepared, String> {
    let address = endpoint(input)?;
    let dir = directory(app, field(input, "hostId")?)?;
    let (pair, _encrypted) = read_pair(app, &dir)?.ok_or("请先配对 Sunshine 主机")?;
    let host = Host::probe(&address).map_err(error)?;
    let client = pair.authenticate(&host)?;
    let info = client.info().map_err(error)?;
    if !info.paired || info.id != pair.server_id {
        return Err("主机配对已失效，请重新配对".into());
    }
    for current in peers {
        let peer = paired(app, current)?;
        deskferry_sunshine::verify_independent_outputs(&peer, &client)
            .map_err(|e| format!("无法确认两个独立屏幕，已保留原串流。{e}"))?;
    }
    let apps = client.apps().map_err(error)?;
    let target = select_application(&apps, input)?;
    if let Some(id) = info.current_app
        && id != target.id
    {
        let title = apps
            .iter()
            .find(|app| app.id == id)
            .map_or("其他应用", |app| &app.name);
        return Err(format!(
            "主机正在串流 {title}，请在“远程应用”中继续使用或切换应用。"
        ));
    }
    Ok(Prepared {
        #[cfg(windows)]
        address,
        #[cfg(windows)]
        encrypted: _encrypted,
        app_id: target.id,
        #[cfg(target_os = "macos")]
        address: host.address,
        #[cfg(target_os = "macos")]
        client,
        #[cfg(target_os = "macos")]
        info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_machine_matches_endpoints_not_ports() {
        let a = json!({"address":"Office.local.", "port":47989});
        assert!(same_machine(
            &a,
            &json!({"address":"office.local","port":48989})
        ));
        assert!(same_machine(
            &json!({"address":"[::ffff:192.0.2.1]"}),
            &json!({"address":"192.0.2.1"})
        ));
        assert!(!same_machine(&a, &json!({"address":"office2.local"})));
        assert!(!same_machine(&Value::Null, &Value::Null));
    }
}
