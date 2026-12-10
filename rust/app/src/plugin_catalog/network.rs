use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use reqwest::{Client, Response, header};
use ring::digest::{Context, SHA256};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::{http_network_proxy::NetworkProxy, plugins::package};

use super::distribution::{self, Resource, is_hex};

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn client(network: &NetworkProxy) -> Result<Client, String> {
    network
        .routing()?
        .configure(common_client())
        .build()
        .map_err(|error| error.without_url().to_string())
}

fn common_client() -> reqwest::ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
}

pub(super) struct MarketTransport {
    origin: String,
    shared: Option<Client>,
}

impl MarketTransport {
    pub fn new(origin: String, third_party: bool, network: &NetworkProxy) -> Result<Self, String> {
        let shared = if third_party {
            None
        } else {
            Some(client(network)?)
        };
        Ok(Self { origin, shared })
    }

    pub async fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>, String> {
        tokio::time::timeout(TIMEOUT, async {
            let response = self.response(path, limit).await?;
            read_body(response, limit, "Catalog").await
        })
        .await
        .map_err(|_| "Catalog download timed out".to_owned())?
    }

    pub async fn verified(&self, reference: &Resource) -> Result<Vec<u8>, String> {
        let content = self.read(&reference.path, reference.size).await?;
        distribution::verify_bytes(&content, reference)?;
        Ok(content)
    }

    pub async fn download(&self, reference: &Resource, path: &Path) -> Result<(), String> {
        tokio::time::timeout(TIMEOUT, async {
            let response = self.response(&reference.path, reference.size).await?;
            let downloaded = write_body(response, path, reference.size, "Catalog").await?;
            if downloaded.size != reference.size || downloaded.sha256 != reference.sha256 {
                return Err("Catalog package size or SHA-256 mismatch".into());
            }
            Ok(())
        })
        .await
        .map_err(|_| "Catalog download timed out".to_owned())?
    }

    async fn response(&self, path: &str, limit: usize) -> Result<Response, String> {
        let url = market_url(
            &format!("{}{path}", self.origin),
            &self.origin,
            self.shared.is_none(),
        )?;
        let client = match &self.shared {
            Some(client) => client.clone(),
            None => public_client(url.host_str().ok_or("Invalid market source host")?).await?,
        };
        let response = client
            .get(url)
            .header(
                header::ACCEPT,
                "application/json, text/plain, application/octet-stream",
            )
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        let status = response.status();
        if status.is_redirection() {
            return Err("Catalog redirects are not allowed".into());
        }
        if !status.is_success() {
            return Err(format!("Catalog download failed ({})", status.as_u16()));
        }
        content_length(&response, limit, "Catalog")?;
        Ok(response)
    }
}

pub(super) fn market_url(value: &str, origin: &str, limited: bool) -> Result<Url, String> {
    let invalid = "Catalog download URL is not an approved HTTPS static distribution source";
    if value
        .bytes()
        .any(|c| c <= 32 || c == 127 || b"\\%?#".contains(&c))
    {
        return Err(invalid.into());
    }
    let url = Url::parse(value).map_err(|_| invalid)?;
    if url.scheme() != "https"
        || url.origin().ascii_serialization() != origin
        || url.as_str() != value
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(invalid.into());
    }
    if limited && !static_path(url.path()) {
        return Err("Source resource is outside its static origin or protocol paths".into());
    }
    Ok(url)
}

fn static_path(path: &str) -> bool {
    if path == "/v1/snapshot.json" {
        return true;
    }
    if let Some((digest, name)) = path
        .strip_prefix("/snapshots/")
        .and_then(|part| part.split_once('/'))
    {
        return is_hex(digest, 64)
            && matches!(name, "catalog.json" | "index.json" | "delivery.json");
    }
    if let Some((digest, extension)) = path
        .strip_prefix("/assets/")
        .and_then(|part| part.split_once('.'))
    {
        return is_hex(digest, 64) && matches!(extension, "md" | "png" | "webp" | "ncpkg");
    }
    false
}

async fn public_client(host: &str) -> Result<Client, String> {
    let addresses: Vec<_> = tokio::net::lookup_host((host, 443))
        .await
        .map_err(|error| error.to_string())?
        .filter(|address| address.is_ipv4())
        .collect();
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| matches!(address, SocketAddr::V4(addr) if !public_v4(*addr.ip())))
    {
        return Err("Source DNS resolves to a non-public address".into());
    }
    // Use the checked IP for the connection and the original name for TLS/SNI.
    common_client()
        .no_proxy()
        .resolve(host, addresses[0])
        .build()
        .map_err(|error| error.without_url().to_string())
}

fn public_v4(address: Ipv4Addr) -> bool {
    !matches!(
        address.octets(),
        [0 | 10 | 127, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            | [224..=255, ..]
    )
}

pub(super) fn content_length(response: &Response, limit: usize, label: &str) -> Result<(), String> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(format!("{label} download exceeds size limit"));
    }
    Ok(())
}

pub(super) async fn read_body(
    mut response: Response,
    limit: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| error.without_url().to_string())?
    {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(format!("{label} download exceeds size limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(super) struct Downloaded {
    pub size: usize,
    pub sha256: String,
    pub zip: bool,
}

pub(super) async fn write_body(
    mut response: Response,
    path: &Path,
    limit: usize,
    label: &str,
) -> Result<Downloaded, String> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(|error| error.to_string())?;
    let mut digest = Context::new(&SHA256);
    let mut size = 0;
    let mut signature = [0u8; 4];
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| error.without_url().to_string())?
    {
        if chunk.len() > limit.saturating_sub(size) {
            return Err(format!("{label} download exceeds size limit"));
        }
        if size < signature.len() {
            let count = chunk.len().min(signature.len() - size);
            signature[size..size + count].copy_from_slice(&chunk[..count]);
        }
        digest.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|error| error.to_string())?;
        size += chunk.len();
    }
    file.sync_all().await.map_err(|error| error.to_string())?;
    Ok(Downloaded {
        size,
        sha256: package::hex(digest.finish().as_ref()),
        zip: signature == *b"PK\x03\x04",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_sources_are_same_origin_public_ipv4_and_static_paths() {
        for address in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
        ] {
            assert!(!public_v4(address.parse().unwrap()));
        }
        assert!(public_v4("8.8.8.8".parse().unwrap()));
        let origin = "https://catalog.example.org";
        assert!(market_url(&format!("{origin}/v1/snapshot.json"), origin, true).is_ok());
        assert!(market_url(&format!("{origin}/another.json"), origin, true).is_err());
        assert!(market_url("https://other.example.org/v1/snapshot.json", origin, true).is_err());
    }
}
