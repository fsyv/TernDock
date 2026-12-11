use std::net::{IpAddr, SocketAddr, UdpSocket};

use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1;
use hyper::header::{ACCEPT, CONNECTION, HOST, LOCATION, USER_AGENT};
use hyper::{Method, Response};
use hyper_util::rt::TokioIo;
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::io::BufReader;
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;
use tokio_native_tls::{TlsConnector, native_tls};
use url::{Host, Url};

use super::{FETCH_IDLE, MAX_BODY, Request};
use crate::app_lock::AppLock;
use crate::http_network_proxy::NetworkProxy;
use crate::ssh::proxy::{self, Stream};

const BLOCKED_HOST: &str = "URL host is not in the allowed list";
const BAD_REDIRECT: &str = "Redirect target is not allowed";
const ACCEPT_WEB: &str =
    "text/html,application/xhtml+xml,application/xml;q=0.9,text/plain;q=0.8,*/*;q=0.7";

fn validate_url(url: Url) -> Result<Url, String> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(BLOCKED_HOST.into());
    }
    let allowed = match url.host() {
        Some(Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host.contains('.')
                && ![".localhost", ".local", ".internal", ".home.arpa"]
                    .iter()
                    .any(|suffix| host.ends_with(suffix))
        }
        Some(Host::Ipv4(ip)) => is_public(ip.into()),
        Some(Host::Ipv6(ip)) => is_public(ip.into()),
        None => false,
    };
    allowed.then_some(url).ok_or_else(|| BLOCKED_HOST.into())
}

fn is_public(ip: IpAddr) -> bool {
    // Keep private and special-purpose ranges out of the public webpage transport.
    match ip.to_canonical() {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127, ..]
                | [100, 64..=127, ..]
                | [168, 63, 129, 16]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [224..=255, ..]
        ),
        IpAddr::V6(ip) => {
            matches!(ip.segments()[0], 0x2000..=0x3fff)
                && !matches!(
                    ip.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0x0fff, ..]
                )
        }
    }
}

async fn resolve(target: &Url) -> Result<Vec<SocketAddr>, String> {
    let host = proxy::unbracket(target.host_str().ok_or(BLOCKED_HOST)?);
    let port = target.port_or_known_default().ok_or(BLOCKED_HOST)?;
    let addresses: Vec<_> = lookup_host((host, port))
        .await
        .map_err(|_| "Could not resolve the webpage host")?
        .map(|address| SocketAddr::new(address.ip().to_canonical(), address.port()))
        .take(65)
        .collect();
    if addresses.is_empty()
        || addresses.len() > 64
        || addresses
            .iter()
            .any(|address| !is_public(address.ip()) || UdpSocket::bind((address.ip(), 0)).is_ok())
    {
        return Err(BLOCKED_HOST.into());
    }
    Ok(addresses)
}

async fn connect_proxy(
    proxy_url: &Url,
    address: SocketAddr,
    tls: &TlsConnector,
) -> Result<Box<dyn Stream>, String> {
    let host = proxy::unbracket(proxy_url.host_str().ok_or("Invalid HTTP network proxy")?);
    let port = proxy_url.port_or_known_default().unwrap_or(1080);
    let socket = proxy::direct(host, port).await?;
    let socket: Box<dyn Stream> = if proxy_url.scheme() == "https" {
        Box::new(
            tls.connect(host, socket)
                .await
                .map_err(|error| error.to_string())?,
        )
    } else {
        Box::new(socket)
    };
    let mut stream = BufReader::new(socket);
    let user = percent_decode_str(proxy_url.username()).decode_utf8_lossy();
    let password = percent_decode_str(proxy_url.password().unwrap_or_default()).decode_utf8_lossy();
    let credentials = (!user.is_empty() || proxy_url.password().is_some())
        .then_some((user.as_ref(), password.as_ref()));
    // Tunnel to the validated address and keep the original hostname for TLS and HTTP.
    let ip = address.ip().to_string();
    match proxy_url.scheme() {
        "http" | "https" => proxy::http(&mut stream, &ip, address.port(), credentials).await?,
        "socks5" | "socks5h" => {
            proxy::socks5(&mut stream, &ip, address.port(), credentials).await?
        }
        "socks4" | "socks4a" => proxy::socks4(&mut stream, &ip, address.port()).await?,
        _ => return Err("Unsupported HTTP network proxy".into()),
    }
    Ok(Box::new(stream))
}

async fn open(
    target: &Url,
    proxy: Option<&Url>,
    tls: &TlsConnector,
) -> Result<Response<Incoming>, String> {
    let addresses = resolve(target).await?;
    let stream: Box<dyn Stream> = if let Some(proxy) = proxy {
        let mut result = Err("Could not connect to the webpage through the proxy".into());
        for address in addresses {
            if address.is_ipv6() && matches!(proxy.scheme(), "socks4" | "socks4a") {
                continue;
            }
            result = connect_proxy(proxy, address, tls).await;
            if result.is_ok() {
                break;
            }
        }
        result?
    } else {
        Box::new(
            TcpStream::connect(addresses.as_slice())
                .await
                .map_err(|error| error.to_string())?,
        )
    };
    let host = target.host_str().ok_or(BLOCKED_HOST)?;
    let stream = tls
        .connect(proxy::unbracket(host.trim_end_matches('.')), stream)
        .await
        .map_err(|error| error.to_string())?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| error.to_string())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });

    let authority = target
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
    let path = target.query().map_or_else(
        || target.path().to_owned(),
        |query| format!("{}?{query}", target.path()),
    );
    let request = hyper::Request::get(path)
        .header(HOST, authority)
        .header(USER_AGENT, "Netcatty-AI/1.0")
        .header(ACCEPT, ACCEPT_WEB)
        .header(CONNECTION, "close")
        .body(Empty::<Bytes>::new())
        .map_err(|error| error.to_string())?;
    sender
        .send_request(request)
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn fetch(
    window: &WebviewWindow,
    input: Request,
    method: Method,
) -> Result<Value, String> {
    if method != Method::GET
        || input.body.is_some()
        || input.provider_id.is_some()
        || input.skip_tls
    {
        return Err("Public webpage fetch requires a GET request with TLS verification".into());
    }
    let mut target = validate_url(super::parse_url(&input.url)?)?;
    let routing = window.state::<NetworkProxy>().routing()?;
    let tls =
        TlsConnector::from(native_tls::TlsConnector::new().map_err(|error| error.to_string())?);
    let mut redirects = if input.follow_redirects { 5 } else { 0 };
    loop {
        let proxy = timeout(
            FETCH_IDLE,
            tokio::task::spawn_blocking({
                let route = routing.clone();
                let target = target.clone();
                move || route.proxy_for(&target)
            }),
        )
        .await
        .map_err(|_| "Request timeout")?
        .map_err(|_| "Could not resolve the HTTP network proxy")?;
        window.state::<AppLock>().require_unlocked()?;
        let mut response = timeout(FETCH_IDLE, open(&target, proxy.as_ref(), &tls))
            .await
            .map_err(|_| "Request timeout")??;
        let status = response.status();
        if redirects > 0
            && status.is_redirection()
            && let Some(location) = response.headers().get(LOCATION)
        {
            target = location
                .to_str()
                .ok()
                .and_then(|location| target.join(location).ok())
                .and_then(|url| validate_url(url).ok())
                .ok_or(BAD_REDIRECT)?;
            redirects -= 1;
            continue;
        }
        let mut body = Vec::new();
        while let Some(frame) = timeout(FETCH_IDLE, response.body_mut().frame())
            .await
            .map_err(|_| "Request timeout")?
        {
            let frame = frame.map_err(|error| error.to_string())?;
            if let Ok(data) = frame.into_data() {
                if body.len() + data.len() > MAX_BODY {
                    return Err("Response body exceeded maximum size (10MB)".into());
                }
                body.extend_from_slice(&data);
            }
        }
        let data = String::from_utf8_lossy(&body);
        return Ok(json!({ "ok": status.is_success(), "status": status.as_u16(), "data": data }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webpage_target_requires_public_https() {
        for raw in [
            "http://example.com",
            "https://localhost",
            "https://service.internal.",
            "https://user@example.com",
            "https://192.168.1.42",
            "https://[::ffff:127.0.0.1]",
            "https://[fe80::1]",
            "https://[2001:db8::1]",
        ] {
            assert!(validate_url(Url::parse(raw).unwrap()).is_err(), "{raw}");
        }
        assert!(validate_url(Url::parse("https://example.com/").unwrap()).is_ok());
        assert!(validate_url(Url::parse("https://[2606:4700:4700::1111]/").unwrap()).is_ok());
    }
}
