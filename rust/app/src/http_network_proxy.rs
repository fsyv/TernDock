use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Duration;

use ipnet::IpNet;
use regex::Regex;
use reqwest::{Client, ClientBuilder, Proxy};
use serde::Serialize;
use serde_json::{Value, json};
use tauri::State;
use url::Url;

const DEFAULT_BYPASS: &str = "<local>";

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    #[default]
    System,
    Direct,
    Custom,
}

#[derive(Clone, Eq, PartialEq, Serialize)]
struct Settings {
    mode: Mode,
    url: String,
    bypass: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::System,
            url: String::new(),
            bypass: DEFAULT_BYPASS.into(),
        }
    }
}

fn strip_userinfo(value: &str) -> String {
    let (scheme, rest) = value
        .split_once("://")
        .map_or(("", value), |(prefix, rest)| {
            (&value[..prefix.len() + 3], rest)
        });
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let Some((_, host)) = rest[..authority_end].rsplit_once('@') else {
        return value.into();
    };
    format!("{scheme}{host}{}", &rest[authority_end..])
}

impl Settings {
    fn normalize(raw: &Value) -> Self {
        let string = |key| raw.get(key).and_then(Value::as_str).unwrap_or("").trim();
        match string("mode") {
            "direct" => Self {
                mode: Mode::Direct,
                ..Self::default()
            },
            "custom" => Self {
                mode: Mode::Custom,
                url: strip_userinfo(string("url")),
                bypass: match string("bypass") {
                    "" => DEFAULT_BYPASS.into(),
                    list => list.into(),
                },
            },
            _ => Self::default(),
        }
    }

    fn effective_mode(&self) -> Mode {
        if self.mode == Mode::Custom && self.url.is_empty() {
            Mode::System
        } else {
            self.mode
        }
    }

    fn electron_config(&self) -> Value {
        match self.effective_mode() {
            Mode::System => json!({ "mode": "system" }),
            Mode::Direct => json!({ "mode": "direct" }),
            Mode::Custom => json!({
                "mode": "fixed_servers",
                "proxyRules": self.url,
                "proxyBypassRules": self.bypass,
            }),
        }
    }

    fn routing(&self) -> Result<Routing, String> {
        match self.effective_mode() {
            Mode::System => Ok(Routing::System),
            Mode::Direct => Ok(Routing::Direct),
            Mode::Custom => {
                let mut url = if self.url.contains("://") {
                    Url::parse(&self.url)
                } else {
                    Url::parse(&format!("http://{}", self.url))
                }
                .map_err(|_| "Invalid HTTP network proxy address")?;
                if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
                    || url.host_str().is_none()
                    || !matches!(url.path(), "" | "/")
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err("Invalid HTTP network proxy address".into());
                }
                if url.scheme() == "socks5" {
                    let _ = url.set_scheme("socks5h");
                }
                Ok(Routing::Custom {
                    url,
                    bypass: Bypass::parse(&self.bypass),
                })
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Routing {
    System,
    Direct,
    Custom { url: Url, bypass: Bypass },
    #[cfg(windows)]
    ResolvedProxy(Url),
}

impl Routing {
    pub(crate) fn proxy_for(&self, target: &Url) -> Option<Url> {
        match self {
            Self::Direct => None,
            Self::Custom { url, bypass } => (!bypass.matches(target)).then(|| url.clone()),
            #[cfg(windows)]
            Self::ResolvedProxy(url) => Some(url.clone()),
            Self::System => {
                #[cfg(windows)]
                if let Some(route) = system_pac_route(target) {
                    return route;
                }
                let matcher = hyper_util::client::proxy::matcher::Matcher::from_system();
                system_proxy_url(&matcher, target)
            }
        }
    }

    pub(crate) async fn for_url(self, url: &Url) -> Self {
        #[cfg(windows)]
        if matches!(self, Self::System) && url.scheme() == "http" && !Bypass(Vec::new()).matches(url) {
            let url = url.clone();
            if let Ok(Some(route)) = tokio::task::spawn_blocking(move || system_pac_route(&url)).await
            {
                return route.map_or(Self::Direct, Self::ResolvedProxy);
            }
        }
        #[cfg(not(windows))]
        let _ = url;
        self
    }

    pub(crate) fn configure(&self, builder: ClientBuilder) -> ClientBuilder {
        match self {
            #[cfg(windows)]
            Self::System => {
                let fallback = hyper_util::client::proxy::matcher::Matcher::from_system();
                builder.proxy(Proxy::custom(move |target| {
                    system_pac_route(target).unwrap_or_else(|| system_proxy_url(&fallback, target))
                }))
            }
            #[cfg(not(windows))]
            Self::System => builder,
            Self::Direct => builder.no_proxy(),
            #[cfg(windows)]
            Self::ResolvedProxy(url) => {
                let url = url.clone();
                builder.proxy(Proxy::custom(move |_| Some(url.clone())))
            }
            Self::Custom { url, bypass } => {
                let url = url.clone();
                let bypass = bypass.clone();
                builder.proxy(Proxy::custom(move |request| {
                    (!bypass.matches(request)).then(|| url.clone())
                }))
            }
        }
    }
}

#[cfg(windows)]
pub(crate) fn system_pac_route(target: &Url) -> Option<Option<Url>> {
    use netcatty_windows_webview::proxy::{Route, resolve_system};

    if Bypass(Vec::new()).matches(target) {
        return Some(None);
    }
    let mut url = target.clone();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    if url.scheme() == "https" {
        url.set_path("/");
        url.set_query(None);
    }
    let resolve = || {
        #[cfg(debug_assertions)]
        if let Ok(script) = std::env::var("NETCATTY_TEST_PAC_URL") {
            return netcatty_windows_webview::proxy::resolve_script(url.as_str(), &script);
        }
        resolve_system(url.as_str())
    };
    let route = if tokio::runtime::Handle::try_current().is_ok_and(|handle| {
        handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
    }) {
        tokio::task::block_in_place(resolve)
    } else {
        resolve()
    };
    match route? {
        Route::Direct => Some(None),
        Route::Proxy { scheme, host, port } => {
            let host = url::Host::parse(&host)
                .or_else(|_| url::Host::parse(&format!("[{host}]")))
                .ok()?;
            let mut proxy = Url::parse(&format!("{scheme}://{host}")).ok()?;
            proxy.set_port((port != 0).then_some(port)).ok()?;
            Some(Some(proxy))
        }
    }
}

fn system_proxy_url(
    matcher: &hyper_util::client::proxy::matcher::Matcher,
    target: &Url,
) -> Option<Url> {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let hop = matcher.intercept(&target.as_str().parse().ok()?)?;
    let mut url = Url::parse(&hop.uri().to_string()).ok()?;
    if let Some((user, pass)) = hop.raw_auth() {
        url.set_username(user).ok()?;
        url.set_password(Some(pass)).ok()?;
    } else if let Some(value) = hop.basic_auth() {
        let credentials = value.to_str().ok()?.strip_prefix("Basic ")?;
        let decoded = String::from_utf8(STANDARD.decode(credentials).ok()?).ok()?;
        let (user, pass) = decoded.split_once(':')?;
        url.set_username(user).ok()?;
        url.set_password(Some(pass)).ok()?;
    }
    Some(url)
}

#[derive(Clone, Debug)]
pub struct Bypass(Vec<Rule>);

#[derive(Clone, Debug)]
enum Rule {
    SubtractLoopback,
    Local,
    Network(IpNet),
    Host {
        pattern: Regex,
        scheme: Option<String>,
        port: Option<u16>,
    },
}

impl Rule {
    fn parse(value: &str) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "" => return None,
            "<-loopback>" => return Some(Self::SubtractLoopback),
            DEFAULT_BYPASS => return Some(Self::Local),
            _ => {}
        }
        if let Ok(network) = value.parse() {
            return Some(Self::Network(network));
        }
        let (scheme, host_port) = value
            .split_once("://")
            .map_or((None, value.as_str()), |(scheme, host_port)| {
                (Some(scheme.to_owned()), host_port)
            });
        let (host, port) = if let Some(ipv6) = host_port.strip_prefix('[') {
            let (host, suffix) = ipv6.split_once(']')?;
            let port = if suffix.is_empty() {
                None
            } else {
                Some(suffix.strip_prefix(':')?.parse().ok()?)
            };
            (host, port)
        } else if host_port.matches(':').count() == 1 {
            let (host, port) = host_port.rsplit_once(':')?;
            (host, Some(port.parse().ok()?))
        } else {
            (host_port, None)
        };
        if host.is_empty() {
            return None;
        }
        let host = host
            .parse::<IpAddr>()
            .map_or_else(|_| host.to_owned(), |ip| ip.to_string());
        let wildcard = if host.starts_with('.') {
            format!("*{host}")
        } else {
            host
        };
        let pattern = Regex::new(&format!(
            "^{}$",
            regex::escape(&wildcard).replace("\\*", ".*")
        ))
        .ok()?;
        Some(Self::Host {
            pattern,
            scheme,
            port,
        })
    }
}

fn is_implicit(host: &str, ip: Option<IpAddr>) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost")
        || host.ends_with(".localhost")
        || (cfg!(windows) && host == "loopback")
        || ip.is_some_and(|ip| {
            ip.is_loopback()
                || ip.is_unspecified()
                || match ip {
                    IpAddr::V4(ip) => ip.is_link_local(),
                    IpAddr::V6(ip) => {
                        ip.is_unicast_link_local()
                            || ip.to_ipv4_mapped().is_some_and(|ip| {
                                ip.is_loopback() || ip.is_unspecified() || ip.is_link_local()
                            })
                    }
                }
        })
}

impl Bypass {
    fn parse(value: &str) -> Self {
        Self(value.split([',', ';']).filter_map(Rule::parse).collect())
    }

    pub fn matches(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return true;
        };
        let host = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host);
        let ip = host.parse::<IpAddr>().ok();
        let implicit = is_implicit(host, ip);
        let mut result = implicit;
        for rule in &self.0 {
            match rule {
                Rule::SubtractLoopback if implicit => result = false,
                Rule::Local if ip.is_none() && !host.contains('.') => result = true,
                Rule::Network(net) if ip.is_some_and(|ip| net.contains(&ip)) => result = true,
                Rule::Host {
                    pattern,
                    scheme,
                    port,
                } if scheme
                    .as_deref()
                    .is_none_or(|scheme| scheme == url.scheme())
                    && port.is_none_or(|port| Some(port) == url.port_or_known_default())
                    && pattern.is_match(host) =>
                {
                    result = true;
                }
                _ => {}
            }
        }
        result
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub enum ClientProfile {
    Provider,
    Web { allow_insecure: bool },
    Ai { allow_insecure: bool },
}

#[derive(Default)]
struct NetworkState {
    settings: Settings,
    clients: HashMap<ClientProfile, Client>,
}

#[derive(Default)]
pub struct NetworkProxy(Mutex<NetworkState>);

impl NetworkProxy {
    pub fn client(&self, profile: ClientProfile) -> Result<Client, String> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(client) = state.clients.get(&profile) {
            return Ok(client.clone());
        }
        let client = Self::build_client(profile, &state.settings.routing()?)?;
        state.clients.insert(profile, client.clone());
        Ok(client)
    }

    pub async fn client_for(&self, profile: ClientProfile, url: &Url) -> Result<Client, String> {
        #[cfg(windows)]
        {
            let routing = self.routing()?;
            if matches!(routing, Routing::System) {
                let routing = routing.for_url(url).await;
                if !matches!(routing, Routing::System) {
                    return Self::build_client(profile, &routing);
                }
            }
        }
        #[cfg(not(windows))]
        let _ = url;
        self.client(profile)
    }

    fn build_client(profile: ClientProfile, routing: &Routing) -> Result<Client, String> {
        let mut builder = Client::builder().connect_timeout(Duration::from_secs(30));
        builder = match profile {
            ClientProfile::Provider => builder
                .https_only(true)
                .read_timeout(Duration::from_secs(90)),
            ClientProfile::Web { allow_insecure } => builder
                .tls_danger_accept_invalid_certs(allow_insecure)
                .read_timeout(Duration::from_secs(90)),
            ClientProfile::Ai { allow_insecure } => builder
                .tls_danger_accept_invalid_certs(allow_insecure)
                .redirect(reqwest::redirect::Policy::none()),
        };
        routing
            .configure(builder)
            .build()
            .map_err(|error| error.without_url().to_string())
    }

    pub fn routing(&self) -> Result<Routing, String> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .settings
            .routing()
    }
}

#[tauri::command]
pub fn get_http_network_proxy(proxy: State<'_, NetworkProxy>) -> Value {
    let state = proxy.0.lock().unwrap_or_else(|error| error.into_inner());
    json!({ "settings": state.settings })
}

#[tauri::command]
pub fn set_http_network_proxy(proxy: State<'_, NetworkProxy>, settings: Value) -> Value {
    let mut state = proxy.0.lock().unwrap_or_else(|error| error.into_inner());
    let settings = Settings::normalize(&settings);
    if state.settings != settings {
        state.settings = settings;
        state.clients.clear();
    }
    json!({ "success": true, "settings": state.settings, "electronConfig": state.settings.electron_config() })
}
