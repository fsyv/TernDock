// SPDX-License-Identifier: GPL-3.0-or-later
//! GameStream host control and Foundation Sunshine display extensions.

mod abr;
mod clipboard;
mod display_helper;
mod displays;
mod file_mapping;
mod pairing;
mod transport;
pub mod usb;

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent};
use rand::{RngCore, rngs::OsRng};
use roxmltree::Node;
use serde::{Deserialize, Serialize};
use transport::{Endpoint, Transport};
use url::Url;

pub use abr::{
    ABR_FEEDBACK_INTERVAL, AbrAdjustment, AbrCapabilities, AbrConfiguration, AbrFeedback, AbrMode,
    AbrSettings,
};
pub use clipboard::{
    CLIPBOARD_BLOB_LIMIT, ClipboardCapabilities, ClipboardMime, ClipboardReference,
};
pub use display_helper::{
    DisplayHelperAcknowledged, DisplayHelperAction, FixedDisplayLeaseId, FixedSuperAction,
};
pub use displays::{
    DISPLAY_INVENTORY_CACHE, DisplayActivity, DisplayKind, DisplayScaleChange, DisplayTopology,
    DisplayTransition, DisplayTransitionReport, VIRTUAL_SECONDARY_ID, verify_independent_outputs,
};
pub use file_mapping::{
    DirectoryListing, FileChunk, FileMappingSession, RemoteFileEntry, RemoteFileKind,
    RemoteFileMetadata, SharedFolder,
};
pub use pairing::{Identity, generate_pin};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const START_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_HTTP_PORT: u16 = 47989;
const DEFAULT_HTTPS_PORT: u16 = 47984;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("主机地址无效。请输入主机名或 IP 地址，可附加端口。")]
    Address,
    #[error("连接主机超时：{0}")]
    Timeout(&'static str),
    #[error("请求主机失败（{stage}）：{source}")]
    Network {
        stage: &'static str,
        source: reqwest::Error,
    },
    #[error("主机拒绝请求（{stage}，{status}）：{message}")]
    Host {
        stage: &'static str,
        status: u32,
        message: String,
    },
    #[error(
        "主机暂时无法配置显示器（{stage}，503）。请解锁主机的控制台桌面，检查是否正通过 RDP 使用这台电脑。"
    )]
    DisplayDeferred {
        stage: &'static str,
        recoverable: bool,
    },
    #[error("主机没有可采集的活动显示器（{stage}，503）。请确认主机已连接并启用显示器。")]
    NoActiveDisplay { stage: &'static str },
    #[error("主机暂时无法采集或编码桌面（{stage}，503）。请检查主机的显示器和编码器。")]
    CaptureNotReady { stage: &'static str },
    #[error("主机暂时无法调整虚拟屏布局（{stage}，503）。请检查主机显示器状态。")]
    VirtualTopology { stage: &'static str },
    #[error("上次的桌面会话已结束（resume，503），请重新连接。")]
    NoAppToResume,
    #[error("主机响应无法解析：{0}")]
    Response(&'static str),
    #[error("无效的串流设置：{0}")]
    Launch(&'static str),
    #[error("远端正在运行应用 {running}。请继续该应用或手动结束后再连接。")]
    OtherAppRunning { running: u32 },
    #[error("主机配对证书无效：{0}")]
    Certificate(&'static str),
    #[error("配对 PIN 必须为 4 位数字。")]
    InvalidPin,
    #[error("PIN 错误，或主机无法验证配对响应。")]
    WrongPin,
    #[error("主机没有确认配对步骤：{0}")]
    Pair(&'static str),
    #[error("发现局域网主机失败：{0}")]
    Discovery(#[from] mdns_sd::Error),
    #[error("系统随机数生成失败。")]
    Random,
    #[error("剪贴板传输失败：{0}")]
    Clipboard(&'static str),
    #[error("自适应码率请求失败：{0}")]
    Abr(&'static str),
    #[error("主机文件访问失败：{0}")]
    FileMapping(&'static str),
    #[error("主机文件传输失败：{0}")]
    FileIo(#[from] std::io::Error),
    #[error("主机扩展屏请求失败：{0}")]
    DisplayHelper(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug)]
pub struct DiscoveredHost {
    pub name: String,
    /// Hostname or numeric address with the advertised HTTP port.
    pub address: String,
}

pub fn discover(timeout: Duration) -> Result<Vec<DiscoveredHost>> {
    let daemon = ServiceDaemon::new()?;
    let browser = daemon.browse("_nvstream._tcp.local.")?;
    let started = Instant::now();
    let mut hosts = BTreeMap::new();

    while let Ok(event) = browser.recv_timeout(timeout.saturating_sub(started.elapsed())) {
        if started.elapsed() >= timeout {
            break;
        }
        match event {
            ServiceEvent::ServiceResolved(service) => {
                let name = service
                    .get_fullname()
                    .strip_suffix("._nvstream._tcp.local.")
                    .unwrap_or_else(|| service.get_fullname());
                // A link-local IPv6 address requires an interface zone. URL/HTTP handling
                // only supports global IPv6 addresses, so prefer the advertised IPv4.
                let ip = service
                    .get_addresses()
                    .iter()
                    .map(|address| address.to_ip_addr())
                    .filter(|ip| !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()))
                    .min_by_key(|ip| (ip.is_ipv6(), *ip));
                if let Some(ip) = ip {
                    let address = SocketAddr::new(ip, service.get_port()).to_string();
                    hosts.insert(
                        service.get_fullname().to_owned(),
                        DiscoveredHost {
                            name: name.to_owned(),
                            address,
                        },
                    );
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                hosts.remove(&fullname);
            }
            _ => {}
        }
    }

    let _ = daemon.shutdown();
    Ok(hosts.into_values().collect())
}

#[derive(Clone, Debug)]
pub struct ServerInfo {
    pub name: String,
    pub id: String,
    pub app_version: String,
    pub sunshine_version: String,
    pub gfe_version: String,
    pub state: String,
    pub current_app: Option<u32>,
    pub paired: bool,
    pub codec_modes: u32,
    pub max_luma_pixels_hevc: u32,
    /// Fixed stable output reported by a paired Foundation instance over pinned TLS.
    pub capture_output_id: Option<String>,
    /// The authenticated capture instance supports explicit display lease ownership.
    pub fixed_display_lease: bool,
    pub fixed_display_transition: bool,
}

impl ServerInfo {
    fn parse(body: &str, authenticated: bool) -> Result<Self> {
        let doc = xml_document(body, "serverinfo")?;
        let root = doc.root_element();
        let app_version = field(root, "appversion");
        let id = field(root, "uniqueid");
        if app_version.is_empty() || id.is_empty() {
            return Err(Error::Response("serverinfo 主机标识"));
        }
        let state = field(root, "state");
        let paired = field(root, "PairStatus") == "1";
        let capture_output_id = if authenticated && paired {
            let mut outputs = root
                .children()
                .filter(|node| node.has_tag_name("DeskFerryCaptureOutputId"));
            match outputs.next() {
                None => None,
                Some(node) => {
                    let id = node
                        .text()
                        .filter(|id| {
                            !id.is_empty()
                                && id.len() <= 1024
                                && *id == id.trim()
                                && !id.chars().any(char::is_control)
                        })
                        .ok_or(Error::Response("固定采集目标标识"))?;
                    if outputs.next().is_some() || node.children().any(|child| child.is_element()) {
                        return Err(Error::Response("固定采集目标标识"));
                    }
                    Some(id.to_owned())
                }
            }
        } else {
            None
        };
        let mut lease_version = root
            .children()
            .filter(|node| node.has_tag_name("DeskFerryDisplayLeaseVersion"));
        let lease_version = lease_version
            .next()
            .filter(|node| node.children().all(|child| child.is_text()))
            .filter(|_| capture_output_id.is_some() && lease_version.next().is_none())
            .and_then(|node| node.text());
        let current_app = if state.ends_with("_SERVER_BUSY") {
            field(root, "currentgame")
                .parse()
                .ok()
                .filter(|id| *id != 0)
        } else {
            None
        };
        Ok(Self {
            name: field(root, "hostname").to_owned(),
            id: id.to_owned(),
            app_version: app_version.to_owned(),
            sunshine_version: field(root, "SunshineVersion").to_owned(),
            gfe_version: field(root, "GfeVersion").to_owned(),
            state: state.to_owned(),
            current_app,
            paired,
            codec_modes: field(root, "ServerCodecModeSupport").parse().unwrap_or(0),
            max_luma_pixels_hevc: field(root, "MaxLumaPixelsHEVC").parse().unwrap_or(0),
            capture_output_id,
            fixed_display_lease: matches!(lease_version, Some("1" | "2")),
            fixed_display_transition: lease_version == Some("2"),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Host {
    /// Hostname or IP literal without port or brackets.
    pub address: String,
    pub http_port: u16,
    pub https_port: u16,
    /// Unauthenticated discovery information. Fetch `PairedHost::info` before starting.
    pub info: ServerInfo,
}

impl Host {
    pub fn probe(address: &str) -> Result<Self> {
        let (address, http_port) = parse_address(address)?;
        let endpoint = Endpoint::new(&address, http_port, false)?;
        let transport = Transport::http()?;
        let body = transport.get(
            &endpoint,
            "serverinfo",
            "0123456789ABCDEF",
            &[],
            PROBE_TIMEOUT,
        )?;
        let document = xml_document(&body, "serverinfo")?;
        let https_port = field(document.root_element(), "HttpsPort")
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .or_else(|| http_port.checked_sub(DEFAULT_HTTP_PORT - DEFAULT_HTTPS_PORT))
            .filter(|port| *port != 0)
            .ok_or(Error::Response("HttpsPort"))?;
        Ok(Self {
            address,
            http_port,
            https_port,
            info: ServerInfo::parse(&body, false)?,
        })
    }

    pub fn paired(&self, identity: &Identity, server_certificate: &[u8]) -> Result<PairedHost> {
        let endpoint = Endpoint::new(&self.address, self.https_port, true)?;
        Ok(PairedHost {
            endpoint,
            id: identity.unique_id().to_owned(),
            transport: Transport::pinned(identity, server_certificate)?,
        })
    }
}

fn parse_address(input: &str) -> Result<(String, u16)> {
    let input = input.trim();
    if let Ok(v6) = input.parse::<Ipv6Addr>() {
        return Ok((v6.to_string(), DEFAULT_HTTP_PORT));
    }
    if input.is_empty() || input.contains(['/', '\\', '?', '#', '@', '%']) {
        return Err(Error::Address);
    }
    let url = Url::parse(&format!("http://{input}")).map_err(|_| Error::Address)?;
    let address = url.host().ok_or(Error::Address)?;
    let address = match address {
        url::Host::Ipv6(v6) => v6.to_string(),
        other => other.to_string(),
    };
    let port = url.port_or_known_default().ok_or(Error::Address)?;
    let explicitly_specifies_port = if input.starts_with('[') {
        input
            .split_once(']')
            .is_some_and(|(_, suffix)| suffix.starts_with(':'))
    } else {
        input.contains(':')
    };
    if explicitly_specifies_port && (port == 0 || input.ends_with(':')) {
        return Err(Error::Address);
    }
    Ok((
        address,
        if explicitly_specifies_port {
            port
        } else {
            DEFAULT_HTTP_PORT
        },
    ))
}

/// Foundation's browser PIN page normally uses the GameStream HTTP port plus one.
pub fn pairing_page(address: &str) -> Result<Url> {
    let (host, http_port) = parse_address(address)?;
    let web_port = http_port.checked_add(1).ok_or(Error::Address)?;
    Ok(Endpoint::new(&host, web_port, true)?.path("/pin"))
}

pub struct PairedHost {
    endpoint: Endpoint,
    id: String,
    transport: Transport,
}

#[derive(Clone, Copy)]
enum LaunchRequest {
    Start,
    Resume,
    ResumePreservingDisplayMode,
    ResumeFollowingDisplayMode,
}

impl LaunchRequest {
    fn endpoint(self) -> &'static str {
        match self {
            Self::Start => "launch",
            Self::Resume | Self::ResumePreservingDisplayMode | Self::ResumeFollowingDisplayMode => {
                "resume"
            }
        }
    }
}

impl PairedHost {
    pub fn info(&self) -> Result<ServerInfo> {
        self.info_with_timeout(REQUEST_TIMEOUT)
    }

    /// A short, read-only liveness check during a service handoff. Never
    /// shorten the timeout on a request that could actually start a session.
    pub fn info_with_timeout(&self, timeout: Duration) -> Result<ServerInfo> {
        ServerInfo::parse(&self.get("serverinfo", &[], timeout)?, true)
    }

    pub fn poster(&self, app: u32) -> Result<Vec<u8>> {
        self.transport.poster(&self.endpoint, &self.id, app)
    }

    pub fn apps(&self) -> Result<Vec<App>> {
        let body = self.get("applist", &[], REQUEST_TIMEOUT)?;
        let xml = xml_document(&body, "applist")?;
        xml.root_element()
            .children()
            .filter(|node| node.has_tag_name("App"))
            .map(|node| {
                let id = field(node, "ID")
                    .parse()
                    .ok()
                    .filter(|id| *id != 0)
                    .ok_or(Error::Response("applist 应用编号"))?;
                Ok(App {
                    id,
                    name: field(node, "AppTitle").to_owned(),
                    kind: field(node, "FsKind").to_owned(),
                    art_version: field(node, "FsArtVersion").to_owned(),
                    hdr: field(node, "IsHdrSupported") == "1",
                })
            })
            .collect()
    }

    pub fn displays(&self) -> Result<DisplayList> {
        self.displays_with_timeout(Duration::from_secs(15))
    }

    fn displays_with_timeout(&self, timeout: Duration) -> Result<DisplayList> {
        let body = self.get("displays", &[], timeout)?;
        DisplayList::parse(&body)
    }

    /// Query the display captured by this paired identity's first active video session.
    pub fn current_display(&self) -> Result<CapturedDisplay> {
        let body = self.get(
            "display-scale-options",
            &[("target", "current")],
            REQUEST_TIMEOUT,
        )?;
        CapturedDisplay::parse(&body)
    }

    pub fn start(&self, server: &ServerInfo, options: &LaunchOptions) -> Result<Launch> {
        self.start_with_dynamic_range(server, options, DynamicRange::Sdr)
    }

    pub fn start_with_dynamic_range(
        &self,
        server: &ServerInfo,
        options: &LaunchOptions,
        range: DynamicRange,
    ) -> Result<Launch> {
        let request = match server.current_app {
            None => LaunchRequest::Start,
            Some(id) if id == options.app_id => LaunchRequest::Resume,
            Some(running) => return Err(Error::OtherAppRunning { running }),
        };
        self.request_launch(request, options, range)
    }

    /// Select Resume explicitly for a second session without inferring host state.
    pub fn resume(&self, options: &LaunchOptions) -> Result<Launch> {
        self.resume_with_dynamic_range(options, DynamicRange::Sdr)
    }

    pub fn resume_with_dynamic_range(
        &self,
        options: &LaunchOptions,
        range: DynamicRange,
    ) -> Result<Launch> {
        self.request_launch(LaunchRequest::Resume, options, range)
    }

    /// Resume on a previously observed stable display ID without applying the
    /// requested stream resolution and refresh rate to that host display.
    pub fn resume_preserving_display_mode(
        &self,
        options: &LaunchOptions,
        range: DynamicRange,
    ) -> Result<Launch> {
        self.request_launch(LaunchRequest::ResumePreservingDisplayMode, options, range)
    }

    /// Resume a desktop without asking Foundation to change its resolution or refresh rate.
    pub fn resume_following_display_mode(
        &self,
        options: &LaunchOptions,
        range: DynamicRange,
    ) -> Result<Launch> {
        self.request_launch(LaunchRequest::ResumeFollowingDisplayMode, options, range)
    }

    /// Cancel only the verified foreground app, once. A lost reply must never
    /// cause a second cancel against a replacement application.
    pub fn cancel_checked(
        &self,
        server_id: &str,
        expected: u32,
        cancelled: impl Fn() -> bool,
    ) -> std::result::Result<(), String> {
        let info = self.info().map_err(|e| e.to_string())?;
        if !info.paired || info.id != server_id || info.current_app != Some(expected) || cancelled()
        {
            return Err("主机或应用状态已变化，已取消操作。".into());
        }
        // Tearing down a VDD can interrupt the serverinfo read inside cancel().
        // Never repeat cancel: a different app could have started in the meantime.
        match self.cancel() {
            Ok(()) | Err(Error::Network { .. } | Error::Timeout(_)) => {}
            Err(Error::OtherAppRunning { running }) if running == expected => {}
            Err(e) => return Err(e.to_string()),
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        let mut idle = false;
        while Instant::now() < deadline {
            if cancelled() {
                return Err("已取消".into());
            }
            std::thread::sleep(Duration::from_millis(350));
            match self.info_with_timeout(Duration::from_secs(2)) {
                Ok(next) => {
                    if !next.paired || next.id != server_id {
                        return Err("主机身份或配对状态已变化，已取消切换。".into());
                    }
                    if next.current_app.is_some_and(|id| id != expected) {
                        return Err("主机已启动其他应用，请刷新后重试。".into());
                    }
                    let free = next.current_app.is_none() && next.state.ends_with("_SERVER_FREE");
                    if free && idle {
                        return Ok(());
                    }
                    idle = free;
                }
                Err(Error::Network { .. } | Error::Timeout(_)) => idle = false,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("暂时无法确认主机已空闲，请刷新应用列表后再试。".into())
    }

    pub fn cancel(&self) -> Result<()> {
        let body = self.get("cancel", &[], Duration::from_secs(30))?;
        xml_document(&body, "cancel")?;
        if let Some(running) = self.info()?.current_app {
            return Err(Error::OtherAppRunning { running });
        }
        Ok(())
    }

    fn request_launch(
        &self,
        request: LaunchRequest,
        options: &LaunchOptions,
        range: DynamicRange,
    ) -> Result<Launch> {
        let mut input_key = [0; 16];
        OsRng
            .try_fill_bytes(&mut input_key)
            .map_err(|_| Error::Random)?;
        // ID is a signed decimal 32-bit value in GameStream HTTP. The first four
        // bytes of the 16-byte IV use its network order, and the rest are zero.
        let mut input_iv = [0; 16];
        OsRng
            .try_fill_bytes(&mut input_iv[..4])
            .map_err(|_| Error::Random)?;
        let key_id = i32::from_be_bytes([input_iv[0], input_iv[1], input_iv[2], input_iv[3]]);
        let mut query = launch_query(request, options, &input_key, key_id)?;
        add_dynamic_range(&mut query, range);
        let encoded_query: Vec<_> = query
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let endpoint = request.endpoint();
        let body = self.get(endpoint, &encoded_query, START_TIMEOUT)?;
        let doc = xml_document(&body, endpoint)?;
        let session_url = field(doc.root_element(), "sessionUrl0");
        let url = Url::parse(session_url).map_err(|_| Error::Response("sessionUrl0"))?;
        if !matches!(url.scheme(), "rtsp" | "rtspenc") || url.host().is_none() {
            return Err(Error::Response("sessionUrl0"));
        }
        Ok(Launch {
            rtsp_url: session_url.to_owned(),
            input_key,
            input_iv,
        })
    }

    pub(crate) fn get(
        &self,
        stage: &'static str,
        query: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<String> {
        self.transport
            .get(&self.endpoint, stage, &self.id, query, timeout)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct App {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub art_version: String,
    pub id: u32,
    pub name: String,
    pub hdr: bool,
}

impl App {
    pub fn is_desktop(&self) -> bool {
        self.kind == "desktop"
            || self.name.trim().eq_ignore_ascii_case("desktop")
            || self.name.trim() == "桌面"
    }
}

#[derive(Clone, Debug)]
pub struct DisplayList {
    pub displays: Vec<Display>,
    pub vdd: Option<VddStatus>,
    inventory_complete: bool,
}

impl DisplayList {
    /// Resolve an exact device ID in a complete active inventory.
    pub fn active_stable_display(&self, id: &str) -> Option<&Display> {
        self.inventory_complete.then_some(())?;
        self.displays.iter().find(|display| {
            display.id == id
                && display.stable_id
                && display.activity == DisplayActivity::Active
                && !display.system_name.is_empty()
        })
    }

    fn parse(body: &str) -> Result<Self> {
        let payload: DisplayResponse =
            serde_json::from_str(body).map_err(|_| Error::Response("displays JSON"))?;
        if payload.status_code != 200 {
            return Err(Error::Host {
                stage: "displays",
                status: payload.status_code,
                message: payload.status_message,
            });
        }
        let listed = payload
            .displays
            .ok_or(Error::Response("displays 缺少显示器清单"))?;
        let listed_count = listed.len();
        let mut seen = HashSet::new();
        let displays: Vec<_> = listed
            .into_iter()
            .map(Display::from)
            .filter(|display| !display.id.is_empty() && seen.insert(display.id.clone()))
            .collect();
        Ok(Self {
            inventory_complete: listed_count == displays.len()
                && payload.count.is_none_or(|count| count == listed_count),
            displays,
            vdd: payload.vdd,
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct CapturedDisplay {
    #[serde(rename = "device_id")]
    pub id: String,
    #[serde(rename = "display_name")]
    pub system_name: String,
    #[serde(default, rename = "friendly_name")]
    pub name: String,
    #[serde(default, rename = "is_primary")]
    pub primary: Option<bool>,
    #[serde(default, rename = "current_scale_percent")]
    pub scale_percent: Option<u32>,
    #[serde(default, rename = "recommended_scale_percent")]
    pub recommended_scale_percent: Option<u32>,
    #[serde(default, rename = "supported_scale_percents")]
    pub supported_scales: Vec<u32>,
    #[serde(default)]
    pub scale_set_supported: bool,
}

impl CapturedDisplay {
    fn parse(body: &str) -> Result<Self> {
        let result: Self = serde_json::from_str(body)
            .map_err(|_| Error::Response("display-scale-options JSON"))?;
        if result.id.is_empty() || result.system_name.is_empty() {
            return Err(Error::Response("当前显示器标识"));
        }
        Ok(result)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct VddStatus {
    pub state: String,
    #[serde(default)]
    pub capability_version: u32,
}

impl VddStatus {
    pub fn is_ready(&self) -> bool {
        self.state == "ready"
    }
}

#[derive(Clone, Debug, Deserialize)]
struct DisplayResponse {
    status_code: u32,
    #[serde(default)]
    status_message: String,
    displays: Option<Vec<DisplayNode>>,
    vdd: Option<VddStatus>,
    count: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
struct DisplayNode {
    index: u32,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    friendly_name: String,
    #[serde(default)]
    is_primary: bool,
    width: Option<u32>,
    height: Option<u32>,
    current_scale_percent: Option<u32>,
    recommended_scale_percent: Option<u32>,
    #[serde(default)]
    supported_scale_percents: Vec<u32>,
    #[serde(default)]
    scale_set_supported: bool,
}

#[derive(Clone, Debug)]
pub struct Display {
    pub index: u32,
    pub id: String,
    pub name: String,
    pub system_name: String,
    pub activity: DisplayActivity,
    pub kind: DisplayKind,
    /// True when the host supplied a device ID instead of a GDI name fallback.
    pub stable_id: bool,
    pub primary: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub scale_percent: Option<u32>,
    pub recommended_scale_percent: Option<u32>,
    pub supported_scales: Vec<u32>,
    pub scale_set_supported: bool,
}

impl Display {
    pub fn label(&self) -> String {
        format!("屏幕 {} · {}", self.index.saturating_add(1), self.name)
    }
}

impl From<DisplayNode> for Display {
    fn from(node: DisplayNode) -> Self {
        let stable_id = !node.device_id.is_empty();
        let id = if stable_id {
            node.device_id
        } else {
            node.display_name.clone()
        };
        let name = if node.friendly_name.is_empty() {
            node.display_name.clone()
        } else {
            node.friendly_name
        };
        Self {
            index: node.index,
            id,
            kind: DisplayKind::from_host_name(&name),
            name,
            activity: if !node.display_name.is_empty() {
                DisplayActivity::Active
            } else if stable_id {
                DisplayActivity::Inactive
            } else {
                DisplayActivity::Unknown
            },
            stable_id,
            system_name: node.display_name,
            primary: node.is_primary,
            width: node.width,
            height: node.height,
            scale_percent: node.current_scale_percent,
            recommended_scale_percent: node.recommended_scale_percent,
            supported_scales: node.supported_scale_percents,
            scale_set_supported: node.scale_set_supported,
        }
    }
}

#[derive(Clone, Default, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub enum DisplayTarget {
    #[default]
    Default,
    /// Select an existing display without changing the host topology.
    Named(String),
    /// Request a managed Foundation VDD alongside the host's physical displays.
    VirtualSecondary,
    /// Activate the VDD without asking Windows to reorder the other displays.
    VirtualActive,
    /// Foundation's managed VDD becomes the only active output.
    SuperScreen,
    /// An existing virtual display becomes the only active output.
    Only(String),
}

#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub app_id: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub display: DisplayTarget,
    pub play_audio_on_host: bool,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            app_id: 0,
            width: 1920,
            height: 1080,
            fps: 60,
            display: DisplayTarget::Default,
            play_audio_on_host: false,
        }
    }
}

pub struct Launch {
    pub rtsp_url: String,
    pub input_key: [u8; 16],
    pub input_iv: [u8; 16],
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DynamicRange {
    #[default]
    Sdr,
    Hdr10,
}

fn add_dynamic_range(query: &mut Vec<(&'static str, String)>, range: DynamicRange) {
    if range == DynamicRange::Hdr10 {
        query.extend([
            ("hdrMode", "1".into()),
            ("clientHdrCapVersion", "0".into()),
            ("clientHdrCapSupportedFlagsInUint32", "0".into()),
            ("clientHdrCapMetaDataId", "NV_STATIC_METADATA_TYPE_1".into()),
            ("clientHdrCapDisplayData", "0x0x0x0x0x0x0x0x0x0x0".into()),
        ]);
    }
}

fn launch_query(
    request: LaunchRequest,
    options: &LaunchOptions,
    key: &[u8; 16],
    key_id: i32,
) -> Result<Vec<(&'static str, String)>> {
    if options.app_id == 0 || options.width == 0 || options.height == 0 || options.fps == 0 {
        return Err(Error::Launch("应用编号、分辨率和刷新率必须大于零。"));
    }
    let mode = match request {
        LaunchRequest::ResumePreservingDisplayMode => {
            if !matches!(&options.display, DisplayTarget::Named(id) if !id.trim().is_empty()) {
                return Err(Error::Launch("保留主机显示模式需要固定的显示器标识。"));
            }
            // Foundation treats a zero Resume mode as no display-mode override.
            "0x0x0".into()
        }
        LaunchRequest::ResumeFollowingDisplayMode => {
            if !matches!(&options.display, DisplayTarget::Default)
                && !matches!(&options.display, DisplayTarget::Named(id) if !id.trim().is_empty())
            {
                return Err(Error::Launch("跟随主机显示模式需要普通桌面输出。"));
            }
            "0x0x0".into()
        }
        LaunchRequest::Start | LaunchRequest::Resume => {
            format!("{}x{}x{}", options.width, options.height, options.fps)
        }
    };
    let mut query = vec![
        ("appid", options.app_id.to_string()),
        ("mode", mode),
        ("additionalStates", "1".into()),
        ("sops", "1".into()),
        ("rikey", hex::encode(key)),
        ("rikeyid", key_id.to_string()),
        (
            "localAudioPlayMode",
            u8::from(options.play_audio_on_host).to_string(),
        ),
        ("surroundAudioInfo", ((0x3u32 << 16) | 2).to_string()),
        ("remoteControllersBitmap", "0".into()),
        ("gcmap", "0".into()),
        ("gcpersist", "0".into()),
        ("corever", "1".into()),
    ];
    match &options.display {
        DisplayTarget::Default => {}
        DisplayTarget::Named(id) => {
            if id.is_empty() {
                return Err(Error::Launch("显示器编号为空。"));
            }
            query.push(("display_name", id.clone()));
            query.push(("useVdd", "0".into()));
            query.push(("customScreenMode", "0".into()));
        }
        DisplayTarget::VirtualSecondary | DisplayTarget::VirtualActive => {
            query.push(("useVdd", "1".into()));
            let mode = if options.display == DisplayTarget::VirtualActive { "1" } else { "4" };
            query.push(("customScreenMode", mode.into()));
        }
        DisplayTarget::SuperScreen => {
            query.push(("useVdd", "1".into()));
            query.push(("customScreenMode", "3".into()));
        }
        DisplayTarget::Only(id) => {
            if id.is_empty() {
                return Err(Error::Launch("虚拟显示器编号为空。"));
            }
            query.push(("display_name", id.clone()));
            query.push(("useVdd", "0".into()));
            query.push(("customScreenMode", "3".into()));
        }
    }
    Ok(query)
}

pub(crate) fn xml_document<'a>(
    body: &'a str,
    stage: &'static str,
) -> Result<roxmltree::Document<'a>> {
    let xml = roxmltree::Document::parse(body).map_err(|_| Error::Response(stage))?;
    let root = xml.root_element();
    if !root.has_tag_name("root") {
        return Err(Error::Response(stage));
    }
    let code = root
        .attribute("status_code")
        .and_then(|code| code.parse::<u32>().ok())
        .ok_or(Error::Response(stage))?;
    if code != 200 {
        let message = root.attribute("status_message").unwrap_or("");
        // Foundation uses the same XML status for display, encoder and session
        // failures. Retry decisions must never be based on 503 alone. Older
        // builds only included the English status message.
        if code == 503 && matches!(stage, "launch" | "resume") {
            let reason = field(root, "sunshine_error_code");
            let recoverable = field(root, "sunshine_recoverable") != "0";
            if recoverable && (reason == "DISPLAY_TOPOLOGY_FAILED"
                || (reason.is_empty() && message.starts_with("Sunshine could not apply the requested virtual display topology.")))
            {
                return Err(Error::VirtualTopology { stage });
            }
            if reason == "DISPLAY_CONFIG_DEFERRED"
                || (reason.is_empty()
                    && message.starts_with("Display settings cannot be changed yet"))
            {
                return Err(Error::DisplayDeferred { stage, recoverable });
            }
            if reason == "NO_ACTIVE_DISPLAY" && recoverable {
                return Err(Error::NoActiveDisplay { stage });
            }
            // Only Foundation's explicit transient signals qualify. In
            // particular, unsupported codecs and missing drivers need a fix.
            if field(root, "sunshine_recoverable") == "1"
                && matches!(reason, "NO_WORKING_ENCODER" | "VIDEO_INITIALIZATION_FAILED")
            {
                return Err(Error::CaptureNotReady { stage });
            }
            if stage == "resume" && reason == "NO_APP_TO_RESUME" && recoverable {
                return Err(Error::NoAppToResume);
            }
        }
        return Err(Error::Host {
            stage,
            status: code,
            message: message.to_owned(),
        });
    }
    Ok(xml)
}

pub(crate) fn field<'a>(root: Node<'a, '_>, name: &str) -> &'a str {
    root.children()
        .find(|node| node.has_tag_name(name))
        .and_then(|node| node.text())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_handoff_requires_explicit_recoverability_and_a_start_response() {
        for reason in ["NO_WORKING_ENCODER", "VIDEO_INITIALIZATION_FAILED"] {
            let xml = format!(r#"<root status_code="503"><sunshine_error_code>{reason}</sunshine_error_code><sunshine_recoverable>1</sunshine_recoverable></root>"#);
            assert!(matches!(xml_document(&xml, "resume"), Err(Error::CaptureNotReady { .. })));
            assert!(matches!(xml_document(&xml, "serverinfo"), Err(Error::Host { .. })));
            for other in [xml.replace(">1<", ">0<"), xml.replace(">1<", "><"), xml.replace(reason, "CONFIGURED_ENCODER_UNAVAILABLE")] {
                assert!(matches!(xml_document(&other, "launch"), Err(Error::Host { .. })));
            }
        }
    }

    #[test]
    fn virtual_topology_failure_requires_a_recoverable_start_rejection() {
        let body = r#"<root status_code="503"><sunshine_error_code>DISPLAY_TOPOLOGY_FAILED</sunshine_error_code><sunshine_recoverable>1</sunshine_recoverable></root>"#;
        assert!(matches!(xml_document(body, "launch"), Err(Error::VirtualTopology { .. })));
        assert!(matches!(xml_document(&body.replace(">1<", ">0<"), "launch"), Err(Error::Host { .. })));
        assert!(matches!(xml_document(body, "serverinfo"), Err(Error::Host { .. })));
        assert!(matches!(xml_document(&body.replace("503", "403"), "resume"), Err(Error::Host { .. })));
    }

    #[test]
    fn foundation_start_failures_are_scoped_to_the_endpoint_and_error_code() {
        let deferred = r#"<root status_code="503" status_message="Display settings cannot be changed yet; Sunshine will retry while the stream starts. Unlock the desktop, make sure Windows display settings are available, and Sunshine will retry automatically."><sunshine_error_code>DISPLAY_CONFIG_DEFERRED</sunshine_error_code><sunshine_recoverable>1</sunshine_recoverable><resume>0</resume></root>"#;
        let other = deferred.replace("DISPLAY_CONFIG_DEFERRED", "NO_WORKING_ENCODER");
        let legacy = r#"<root status_code="503" status_message="Display settings cannot be changed yet; Sunshine will retry while the stream starts."/>"#;
        for endpoint in ["launch", "resume"] {
            for xml in [deferred, legacy] {
                assert!(matches!(
                    xml_document(xml, endpoint),
                    Err(Error::DisplayDeferred { stage, recoverable: true }) if stage == endpoint
                ));
            }
            assert!(matches!(
                xml_document(&other, endpoint),
                Err(Error::CaptureNotReady { stage }) if stage == endpoint
            ));
            assert!(matches!(
                xml_document(&deferred.replace("DISPLAY_CONFIG_DEFERRED", "NO_ACTIVE_DISPLAY"), endpoint),
                Err(Error::NoActiveDisplay { stage }) if stage == endpoint
            ));
        }
        assert!(matches!(
            xml_document(deferred, "serverinfo"),
            Err(Error::Host { .. })
        ));
        assert!(matches!(
            xml_document(&deferred.replace(">1<", ">0<"), "resume"),
            Err(Error::DisplayDeferred {
                recoverable: false,
                ..
            })
        ));
        let gone = deferred.replace("DISPLAY_CONFIG_DEFERRED", "NO_APP_TO_RESUME");
        assert!(matches!(
            xml_document(&gone, "resume"),
            Err(Error::NoAppToResume)
        ));
        assert!(matches!(
            xml_document(&gone, "launch"),
            Err(Error::Host { .. })
        ));
        assert!(matches!(
            xml_document(&gone.replace(">1<", ">0<"), "resume"),
            Err(Error::Host { .. })
        ));
    }

    #[test]
    fn parses_manual_addresses_and_ports() {
        assert_eq!(
            parse_address("sunshine.local").unwrap(),
            ("sunshine.local".into(), 47989)
        );
        assert_eq!(
            parse_address("sunshine.local:80").unwrap(),
            ("sunshine.local".into(), 80)
        );
        assert_eq!(
            parse_address("[2001:db8::1]:50300").unwrap(),
            ("2001:db8::1".into(), 50300)
        );
        assert_eq!(
            parse_address("2001:db8::1").unwrap(),
            ("2001:db8::1".into(), 47989)
        );
        for value in [
            "",
            "host:",
            "host:0",
            "host/path",
            "https://host",
            "user@host",
            "[::1]:65536",
        ] {
            assert!(
                matches!(parse_address(value), Err(Error::Address)),
                "{value}"
            );
        }
    }

    #[test]
    fn derives_a_browser_pin_page_without_credentials_or_query_data() {
        assert_eq!(
            pairing_page("sunshine.local").unwrap().as_str(),
            "https://sunshine.local:47990/pin"
        );
        assert_eq!(
            pairing_page("[2001:db8::1]:50300").unwrap().as_str(),
            "https://[2001:db8::1]:50301/pin"
        );
        assert!(pairing_page("127.0.0.1:65535").is_err());
        assert!(pairing_page("sunshine.local@other.local").is_err());
    }

    #[test]
    fn fixed_output_id_ignores_discovery_and_rejects_ambiguous_paired_metadata() {
        let tag = "<DeskFerryCaptureOutputId>device&amp;name</DeskFerryCaptureOutputId>";
        let response = |paired: u8, output: &str| {
            format!(
                "<root status_code=\"200\"><uniqueid>abc</uniqueid><appversion>7.1.0</appversion><PairStatus>{paired}</PairStatus>{output}</root>"
            )
        };
        assert_eq!(
            ServerInfo::parse(&response(1, tag), false)
                .unwrap()
                .capture_output_id,
            None
        );
        assert_eq!(
            ServerInfo::parse(&response(0, tag), true)
                .unwrap()
                .capture_output_id,
            None
        );
        assert_eq!(
            ServerInfo::parse(&response(1, tag), true)
                .unwrap()
                .capture_output_id
                .as_deref(),
            Some("device&name")
        );
        assert!(ServerInfo::parse(&response(1, &format!("{tag}{tag}")), true).is_err());
    }

    #[test]
    fn legacy_peer_metadata_does_not_change_the_authenticated_capture() {
        let port = "<DeskFerryPeerPort>48989</DeskFerryPeerPort>";
        for metadata in [
            port.to_owned(),
            format!("{port}{port}"),
            "<DeskFerryPeerPort/>".into(),
        ] {
            let body = format!(
                "<root status_code=\"200\"><uniqueid>abc</uniqueid><appversion>7.1.0</appversion><PairStatus>1</PairStatus><DeskFerryCaptureOutputId>output-a</DeskFerryCaptureOutputId>{metadata}</root>"
            );
            let info = ServerInfo::parse(&body, true).unwrap();
            assert_eq!(info.capture_output_id.as_deref(), Some("output-a"));
            assert!(!info.fixed_display_lease);
            assert!(!info.fixed_display_transition);
        }
    }

    #[test]
    fn fixed_display_lease_requires_an_unambiguous_version_on_the_paired_capture_instance() {
        let pin = "<DeskFerryCaptureOutputId>output-a</DeskFerryCaptureOutputId>";
        let version = "<DeskFerryDisplayLeaseVersion>1</DeskFerryDisplayLeaseVersion>";
        let response = |capabilities: &str| {
            format!(
                "<root status_code=\"200\"><uniqueid>abc</uniqueid><appversion>7.1.0</appversion><PairStatus>1</PairStatus>{capabilities}</root>"
            )
        };
        let advertised = response(&format!("{pin}{version}"));
        assert!(
            ServerInfo::parse(&advertised, true)
                .unwrap()
                .fixed_display_lease
        );
        assert!(
            !ServerInfo::parse(&advertised, false)
                .unwrap()
                .fixed_display_lease
        );
        for value in [
            version.to_owned(),
            format!("{pin}{version}{version}"),
            format!("{pin}{}", version.replace('1', "3")),
        ] {
            assert!(
                !ServerInfo::parse(&response(&value), true)
                    .unwrap()
                    .fixed_display_lease
            );
        }
        let transitions = response(&format!("{pin}{}", version.replace('1', "2")));
        assert!(
            ServerInfo::parse(&transitions, true)
                .unwrap()
                .fixed_display_transition
        );
        assert!(
            !ServerInfo::parse(&transitions, false)
                .unwrap()
                .fixed_display_transition
        );
    }

    #[test]
    fn serverinfo_only_reports_a_running_app_when_busy() {
        let xml = |state| {
            format!(
                "<root status_code=\"200\"><uniqueid>abc</uniqueid><hostname>主机 &amp; 测试</hostname><appversion>7.1.0</appversion><SunshineVersion>Sunshine v2026.1202.61647.杂鱼</SunshineVersion><state>{state}</state><currentgame>20</currentgame><PairStatus>1</PairStatus></root>"
            )
        };
        let idle = ServerInfo::parse(&xml("SUNSHINE_SERVER_FREE"), false).unwrap();
        assert_eq!(idle.name, "主机 & 测试");
        assert_eq!(idle.app_version, "7.1.0");
        assert_eq!(idle.sunshine_version, "Sunshine v2026.1202.61647.杂鱼");
        assert_eq!(idle.current_app, None);
        assert!(idle.paired);
        assert_eq!(
            ServerInfo::parse(&xml("SUNSHINE_SERVER_BUSY"), false)
                .unwrap()
                .current_app,
            Some(20)
        );
        assert!(matches!(
            ServerInfo::parse("<root status_code=\"401\"/>", false),
            Err(Error::Host { status: 401, .. })
        ));
    }

    #[test]
    fn launch_selects_super_screen_without_changing_normal_display_mode() {
        let mut options = LaunchOptions {
            app_id: 20,
            width: 3840,
            height: 2160,
            fps: 144,
            ..LaunchOptions::default()
        };
        let ordinary: BTreeMap<_, _> =
            launch_query(LaunchRequest::Start, &options, &[0x5a; 16], -10)
                .unwrap()
                .into_iter()
                .collect();
        assert_eq!(ordinary["mode"], "3840x2160x144");
        assert_eq!(ordinary["rikeyid"], "-10");
        assert_eq!(ordinary["surroundAudioInfo"], "196610");
        assert!(!ordinary.contains_key("customScreenMode"));

        options.display = DisplayTarget::VirtualSecondary;
        for request in [LaunchRequest::Start, LaunchRequest::Resume] {
            let extended: BTreeMap<_, _> = launch_query(request, &options, &[0x5a; 16], -10)
                .unwrap()
                .into_iter()
                .collect();
            assert_eq!(extended["useVdd"], "1");
            assert_eq!(extended["customScreenMode"], "4");
            assert_eq!(extended["mode"], "3840x2160x144");
            assert!(!extended.contains_key("physicalScreenMode"));
            assert!(!extended.contains_key("display_name"));
        }

        options.display = DisplayTarget::SuperScreen;
        let super_screen: BTreeMap<_, _> =
            launch_query(LaunchRequest::Start, &options, &[0x5a; 16], -10)
                .unwrap()
                .into_iter()
                .collect();
        assert_eq!(super_screen["useVdd"], "1");
        assert_eq!(super_screen["customScreenMode"], "3");
        assert!(!super_screen.contains_key("display_name"));

        options.display = DisplayTarget::Named("{physical-1}".into());
        let named: BTreeMap<_, _> = launch_query(LaunchRequest::Start, &options, &[0x5a; 16], -10)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(named["display_name"], "{physical-1}");
        assert_eq!(named["customScreenMode"], "0");
    }

    #[test]
    fn physical_restore_resumes_with_zero_http_mode_and_valid_stream_dimensions() {
        let mut options = LaunchOptions {
            app_id: 20,
            width: 1920,
            height: 1080,
            fps: 60,
            display: DisplayTarget::Named("{physical-1}".into()),
            ..LaunchOptions::default()
        };
        let preserve = LaunchRequest::ResumePreservingDisplayMode;
        let ordinary: BTreeMap<_, _> =
            launch_query(LaunchRequest::Resume, &options, &[0x5a; 16], -10)
                .unwrap()
                .into_iter()
                .collect();
        let restore: BTreeMap<_, _> = launch_query(preserve, &options, &[0x5a; 16], -10)
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(preserve.endpoint(), "resume");
        assert_eq!(restore["mode"], "0x0x0");
        assert_eq!(ordinary["mode"], "1920x1080x60");
        assert_eq!(restore["display_name"], "{physical-1}");
        assert_eq!(restore["customScreenMode"], "0");
        assert_eq!(restore["useVdd"], "0");

        let invalid_mode = LaunchOptions {
            height: 0,
            ..options.clone()
        };
        assert!(launch_query(preserve, &invalid_mode, &[0x5a; 16], -10).is_err());
        for target in [
            DisplayTarget::Default,
            DisplayTarget::VirtualSecondary,
            DisplayTarget::SuperScreen,
            DisplayTarget::Only("{virtual-1}".into()),
            DisplayTarget::Named(String::new()),
            DisplayTarget::Named(" \t".into()),
        ] {
            options.display = target;
            assert!(launch_query(preserve, &options, &[0x5a; 16], -10).is_err());
        }
    }

    #[test]
    fn following_remote_preserves_the_mode_on_ordinary_desktop_resume() {
        let mut options = LaunchOptions {
            app_id: 20,
            ..LaunchOptions::default()
        };
        let request = LaunchRequest::ResumeFollowingDisplayMode;
        let query = |request, options: &LaunchOptions| {
            launch_query(request, options, &[0; 16], 1)
                .map(|items| items.into_iter().collect::<BTreeMap<_, _>>())
        };
        assert_eq!(request.endpoint(), "resume");
        let automatic = query(request, &options).unwrap();
        assert_eq!(automatic["mode"], "0x0x0");
        assert!(!automatic.contains_key("display_name"));
        assert_eq!(
            query(LaunchRequest::Start, &options).unwrap()["mode"],
            "1920x1080x60"
        );

        options.display = DisplayTarget::Named("monitor-id".into());
        let named = query(request, &options).unwrap();
        assert_eq!(named["mode"], "0x0x0");
        assert_eq!(named["display_name"], "monitor-id");
        for target in [
            DisplayTarget::VirtualSecondary,
            DisplayTarget::SuperScreen,
            DisplayTarget::Only("virtual".into()),
            DisplayTarget::Named("  ".into()),
        ] {
            options.display = target;
            assert!(query(request, &options).is_err());
        }
    }

    #[test]
    fn sends_hdr_metadata_only_when_the_display_and_codec_allow_hdr10() {
        let mut sdr = Vec::new();
        add_dynamic_range(&mut sdr, DynamicRange::Sdr);
        assert!(sdr.is_empty());
        let mut hdr = Vec::new();
        add_dynamic_range(&mut hdr, DynamicRange::Hdr10);
        assert!(hdr.contains(&("hdrMode", "1".into())));
        assert!(hdr.contains(&("clientHdrCapMetaDataId", "NV_STATIC_METADATA_TYPE_1".into())));
    }
}
