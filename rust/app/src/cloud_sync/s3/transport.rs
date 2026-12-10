use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};

use aws_sdk_s3::config::{RuntimeComponents, SharedHttpClient};
use aws_smithy_http_client::{Connector, hyper_014::HyperClientBuilder, proxy::ProxyConfig, tls};
use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
    http_client_fn,
};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper_legacy::client::connect::{Connected, Connection};
use hyper_legacy::service::Service;
use hyper_util::client::proxy::matcher::Matcher;
use tokio::io::{AsyncRead, AsyncWrite, BufReader, ReadBuf};
use tokio_native_tls::{TlsConnector, native_tls};
use url::Url;

use crate::http_network_proxy::Routing;
use crate::ssh::proxy;

#[derive(Clone, Eq, Hash, PartialEq)]
struct Hop {
    uri: http::Uri,
    credentials: Option<(String, String)>,
}

struct Route {
    routing: Routing,
    system: Option<Matcher>,
    allow_insecure: bool,
    connections: Mutex<HashMap<Option<Hop>, SharedHttpConnector>>,
}

impl Route {
    fn hop(&self, uri: &str) -> Option<Hop> {
        match &self.routing {
            Routing::System => {
                #[cfg(windows)]
                if let Some(route) =
                    crate::http_network_proxy::system_pac_route(&Url::parse(uri).ok()?)
                {
                    return route.and_then(|url| {
                        Some(Hop {
                            uri: url.as_str().parse().ok()?,
                            credentials: None,
                        })
                    });
                }
                let uri = uri.parse().ok()?;
                let hop = self.system.as_ref()?.intercept(&uri)?;
                let credentials = hop
                    .raw_auth()
                    .map(|(user, password)| (user.to_owned(), password.to_owned()))
                    .or_else(|| {
                        let basic = hop.basic_auth()?.to_str().ok()?.strip_prefix("Basic ")?;
                        let decoded = String::from_utf8(STANDARD.decode(basic).ok()?).ok()?;
                        let (user, password) = decoded.split_once(':')?;
                        Some((user.to_owned(), password.to_owned()))
                    });
                Some(Hop {
                    uri: hop.uri().clone(),
                    credentials,
                })
            }
            Routing::Direct => None,
            #[cfg(windows)]
            Routing::ResolvedProxy(url) => Some(Hop {
                uri: url.as_str().parse().ok()?,
                credentials: None,
            }),
            Routing::Custom { url, bypass } => {
                let target = Url::parse(uri).ok()?;
                if bypass.matches(&target) {
                    return None;
                }
                Some(Hop {
                    uri: url.as_str().parse().ok()?,
                    credentials: None,
                })
            }
        }
    }
}

pub(super) fn client(routing: Routing, allow_insecure: bool) -> SharedHttpClient {
    let system = matches!(routing, Routing::System).then(Matcher::from_system);
    let route = Arc::new(Route {
        routing,
        system,
        allow_insecure,
        connections: Mutex::default(),
    });
    http_client_fn(move |settings, runtime| {
        SharedHttpConnector::new(RoutedConnector {
            route: Arc::clone(&route),
            settings: settings.clone(),
            runtime: runtime.clone(),
        })
    })
}

struct RoutedConnector {
    route: Arc<Route>,
    settings: HttpConnectorSettings,
    runtime: RuntimeComponents,
}

impl std::fmt::Debug for RoutedConnector {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("S3 HTTP connector")
    }
}

impl RoutedConnector {
    fn build(&self, hop: Option<Hop>) -> Result<SharedHttpConnector, String> {
        let allow_insecure = self.route.allow_insecure;
        let needs_tunnel = hop
            .as_ref()
            .is_some_and(|hop| !matches!(hop.uri.scheme_str(), Some("http" | "https")));
        if allow_insecure || needs_tunnel {
            let connector = hyper_tls_legacy::HttpsConnector::from((
                Tunnel { hop },
                native_tls_connector(allow_insecure)?,
            ));
            let client = HyperClientBuilder::new().build(connector);
            return Ok(client.http_connector(&self.settings, &self.runtime));
        }
        let proxy = if let Some(hop) = hop {
            let mut proxy =
                ProxyConfig::all(hop.uri).map_err(|_| "Invalid HTTP network proxy address")?;
            if let Some((user, password)) = hop.credentials {
                proxy = proxy.with_basic_auth(user, password);
            }
            proxy
        } else {
            ProxyConfig::disabled()
        };
        Ok(SharedHttpConnector::new(
            Connector::builder()
                .connector_settings(self.settings.clone())
                .proxy_config(proxy)
                .tls_provider(tls::Provider::Rustls(
                    tls::rustls_provider::CryptoMode::Ring,
                ))
                .build(),
        ))
    }

    fn connection(&self, hop: Option<Hop>) -> Result<SharedHttpConnector, String> {
        let mut cache = self
            .route
            .connections
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(connection) = cache.get(&hop) {
            return Ok(connection.clone());
        }
        let connection = self.build(hop.clone())?;
        cache.insert(hop, connection.clone());
        Ok(connection)
    }
}

impl HttpConnector for RoutedConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        match self.connection(self.route.hop(request.uri())) {
            Ok(connection) => connection.call(request),
            Err(error) => HttpConnectorFuture::ready(Err(ConnectorError::user(
                io::Error::other(error).into(),
            ))),
        }
    }
}

fn native_tls_connector(allow_insecure: bool) -> Result<TlsConnector, String> {
    static VERIFIED: OnceLock<Result<TlsConnector, String>> = OnceLock::new();
    static INSECURE: OnceLock<Result<TlsConnector, String>> = OnceLock::new();
    let connector = if allow_insecure { &INSECURE } else { &VERIFIED };
    connector
        .get_or_init(|| {
            native_tls::TlsConnector::builder()
                .danger_accept_invalid_certs(allow_insecure)
                .danger_accept_invalid_hostnames(allow_insecure)
                .build()
                .map(TlsConnector::from)
                .map_err(|error| error.to_string())
        })
        .clone()
}

#[derive(Clone)]
struct Tunnel {
    hop: Option<Hop>,
}

impl Service<hyper_legacy::Uri> for Tunnel {
    type Response = TunnelStream;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<TunnelStream>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, target: hyper_legacy::Uri) -> Self::Future {
        let hop = self.hop.clone();
        Box::pin(async move { connect(target, hop).await.map_err(io::Error::other) })
    }
}

async fn connect(target: hyper_legacy::Uri, hop: Option<Hop>) -> Result<TunnelStream, String> {
    let host = target.host().ok_or("S3 request has no host")?;
    let port = target
        .port_u16()
        .unwrap_or(if target.scheme_str() == Some("https") {
            443
        } else {
            80
        });
    let Some(hop) = hop else {
        return Ok(TunnelStream(BufReader::new(Box::new(
            proxy::direct(host, port).await?,
        ))));
    };
    let proxy_host = hop.uri.host().ok_or("HTTP network proxy has no host")?;
    let scheme = hop.uri.scheme_str().unwrap_or("http");
    let proxy_port = hop.uri.port_u16().unwrap_or(match scheme {
        "https" => 443,
        "socks4" | "socks5" | "socks5h" => 1080,
        _ => 80,
    });
    let socket = proxy::direct(proxy_host, proxy_port).await?;
    let raw: Box<dyn proxy::Stream> = if scheme == "https" {
        let stream = native_tls_connector(false)?
            .connect(proxy::unbracket(proxy_host), socket)
            .await
            .map_err(|error| error.to_string())?;
        Box::new(stream)
    } else {
        Box::new(socket)
    };
    let mut stream = BufReader::new(raw);
    let credentials = hop
        .credentials
        .as_ref()
        .map(|(user, password)| (user.as_str(), password.as_str()));
    match scheme {
        "socks4" => proxy::socks4(&mut stream, host, port).await?,
        "socks5" | "socks5h" => proxy::socks5(&mut stream, host, port, credentials).await?,
        "http" | "https" => proxy::http(&mut stream, host, port, credentials).await?,
        _ => return Err("Unsupported HTTP network proxy protocol".into()),
    }
    Ok(TunnelStream(stream))
}

struct TunnelStream(BufReader<Box<dyn proxy::Stream>>);

impl AsyncRead for TunnelStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(context, buf)
    }
}

impl AsyncWrite for TunnelStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(context, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(context)
    }
}

impl Connection for TunnelStream {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}
