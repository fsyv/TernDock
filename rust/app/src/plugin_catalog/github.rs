use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Response, StatusCode, header};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::{
    http_network_proxy::NetworkProxy,
    plugins::{
        package,
        store::{ExpectedPackage, InstallOptions, PackageStore, PluginSource, canonical_source},
    },
    temp_dirs::TempDirs,
};

use super::{
    distribution::{self, items, text},
    network,
};

const JSON_LIMIT: usize = 2 * 1024 * 1024;
const ARCHIVE_LIMIT: usize = 100 * 1024 * 1024;
const PREVIEW_TTL: Duration = Duration::from_secs(10 * 60);
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

#[derive(Clone, Default)]
pub(super) struct Github(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    active: HashMap<String, Operation>,
    previews: HashMap<String, Pending>,
}

struct Operation {
    id: Uuid,
    cancellation: CancellationToken,
}

struct Pending {
    preview: Preview,
    directory: tempfile::TempDir,
}

struct Preview {
    token: Uuid,
    source: PluginSource,
    manifest: Value,
    archive_sha256: String,
    asset_name: String,
    size: usize,
}

struct Active {
    registry: Github,
    owner: String,
    id: Uuid,
    cancellation: CancellationToken,
}

impl Drop for Active {
    fn drop(&mut self) {
        let mut state = self.registry.0.lock().unwrap();
        if state
            .active
            .get(&self.owner)
            .is_some_and(|active| active.id == self.id)
        {
            state.active.remove(&self.owner);
        }
    }
}

impl Github {
    pub fn close_owner(&self, owner: &str) {
        let pending = {
            let mut state = self.0.lock().unwrap();
            if let Some(active) = state.active.remove(owner) {
                active.cancellation.cancel();
            }
            state.previews.remove(owner)
        };
        drop(pending);
    }

    pub fn discard(&self, owner: &str, token: Option<Uuid>) {
        let pending = {
            let mut state = self.0.lock().unwrap();
            if state
                .previews
                .get(owner)
                .is_some_and(|pending| token.is_none_or(|token| token == pending.preview.token))
            {
                state.previews.remove(owner)
            } else {
                None
            }
        };
        drop(pending);
    }

    fn begin(&self, owner: &str, state: &mut State) -> Result<Active, String> {
        if state.active.contains_key(owner) {
            return Err(
                "A GitHub plugin operation is already active. Close the preview and try again"
                    .into(),
            );
        }
        let id = Uuid::new_v4();
        let cancellation = CancellationToken::new();
        state.active.insert(
            owner.into(),
            Operation {
                id,
                cancellation: cancellation.clone(),
            },
        );
        Ok(Active {
            registry: self.clone(),
            owner: owner.into(),
            id,
            cancellation,
        })
    }

    pub async fn prepare(
        &self,
        owner: &str,
        input: &str,
        store: &PackageStore,
        proxy: &NetworkProxy,
        temp_dirs: &TempDirs,
    ) -> Result<Value, String> {
        let repository = repository(input)?;
        let active = {
            let mut state = self.0.lock().unwrap();
            if state.active.len() + state.previews.len() >= 8 {
                return Err(
                    "A GitHub plugin operation is already active. Close the preview and try again"
                        .into(),
                );
            }
            self.begin(owner, &mut state)?
        };
        self.discard(owner, None);
        let client = network::client(proxy)?;
        let pending = tokio::select! {
            _ = active.cancellation.cancelled() => return Err("Plugin management window closed".into()),
            result = tokio::time::timeout(Duration::from_secs(90), prepare(&client, repository, store, temp_dirs)) => {
                result.map_err(|_| "GitHub download timed out".to_owned())??
            }
        };
        let token = pending.preview.token;
        let view = json!({"token": token.to_string(), "source": pending.preview.source,
            "manifest": pending.preview.manifest, "archiveSha256": pending.preview.archive_sha256,
            "assetName": pending.preview.asset_name, "size": pending.preview.size});
        {
            let mut state = self.0.lock().unwrap();
            if state
                .active
                .get(owner)
                .is_none_or(|operation| operation.id != active.id)
            {
                return Err("Plugin management window closed".into());
            }
            state.previews.insert(owner.into(), pending);
        }
        let github = self.clone();
        let owner = owner.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(PREVIEW_TTL).await;
            github.discard(&owner, Some(token));
        });
        Ok(view)
    }

    pub fn install(&self, owner: &str, token: Uuid, store: &PackageStore) -> Result<Value, String> {
        let (_active, pending) = {
            let mut state = self.0.lock().unwrap();
            if state
                .previews
                .get(owner)
                .is_none_or(|pending| pending.preview.token != token)
            {
                return Err("GitHub package preview expired. Download and review it again".into());
            }
            let active = self.begin(owner, &mut state)?;
            (active, state.previews.remove(owner).unwrap())
        };
        let plugin = store.install(
            &pending.directory.path().join("package.ncpkg"),
            InstallOptions {
                enable: Some(false),
                source: pending.preview.source,
                expected_package: Some(ExpectedPackage {
                    sha256: pending.preview.archive_sha256,
                    manifest: pending.preview.manifest,
                }),
            },
        )?;
        Ok(json!(plugin))
    }
}

async fn prepare(
    client: &Client,
    repository: String,
    store: &PackageStore,
    temp: &TempDirs,
) -> Result<Pending, String> {
    let api = format!("https://api.github.com/repos/{repository}");
    let repo = metadata(client, &api, None).await?;
    if repo["private"] != false || !text(&repo["full_name"]).eq_ignore_ascii_case(&repository) {
        return Err("GitHub did not return the selected public repository".into());
    }
    let release = metadata(client, &format!("{api}/releases/latest"), Some("This repository has no published stable release. Ask the author to publish a release with a .ncpkg asset, or import a built package locally")).await?;
    let tag = text(&release["tag_name"]);
    if release["draft"] == true
        || release["prerelease"] == true
        || tag.is_empty()
        || tag.encode_utf16().count() > 256
        || tag.bytes().any(|c| c < 32 || c == 127)
    {
        return Err("Publish a stable GitHub release with a tag and a .ncpkg asset first".into());
    }
    let mut assets = items(&release["assets"]).filter(|asset| {
        text(&asset["name"])
            .to_ascii_lowercase()
            .ends_with(".ncpkg")
    });
    let asset = assets.next().ok_or("Release has no .ncpkg asset. Ask the author to build and attach one; source repositories cannot be built by Netcatty")?;
    if assets.next().is_some() {
        return Err(
            "Release contains multiple .ncpkg assets. Import the intended package locally".into(),
        );
    }
    let name = text(&asset["name"]);
    let id = asset["id"]
        .as_u64()
        .filter(|id| (1..=9_007_199_254_740_991).contains(id));
    if name.len() > 200
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || name.len() <= ".ncpkg".len()
        || name
            .bytes()
            .any(|c| !c.is_ascii_alphanumeric() && !b"._-".contains(&c))
        || id.is_none()
        || asset["state"] != "uploaded"
    {
        return Err("Invalid GitHub plugin artifact name or identity".into());
    }
    let tag_component = utf8_percent_encode(tag, COMPONENT);
    let prefix = format!("/{repository}/");
    let download = git_url(text(&asset["browser_download_url"]), false)
        .map_err(|_| "GitHub release asset has no valid download URL".to_owned())?;
    if download.host_str() != Some("github.com")
        || download.query().is_some()
        || !download
            .path()
            .get(..prefix.len())
            .is_some_and(|value| value.eq_ignore_ascii_case(&prefix))
        || download.path().get(prefix.len()..)
            != Some(format!("releases/download/{tag_component}/{name}").as_str())
    {
        return Err("GitHub asset does not belong to the selected repository and release".into());
    }
    let commit = metadata(
        client,
        &format!("{api}/commits/{tag_component}"),
        Some("The release tag has no accessible commit. Ask the author to repair the release tag"),
    )
    .await?;
    let origin = format!("https://github.com/{repository}");
    let source = canonical_source(PluginSource {
        id: format!("github:{}", distribution::sha256(origin.as_bytes())),
        kind: "github".into(),
        name: repository,
        origin: Some(origin),
        tag: Some(tag.into()),
        commit: commit["sha"].as_str().map(str::to_owned),
        asset_id: id,
    })?;
    let expected = asset["size"]
        .as_u64()
        .filter(|size| (1..=ARCHIVE_LIMIT as u64).contains(size))
        .ok_or("GitHub package size is invalid or exceeds size limit")? as usize;
    let directory = temp
        .workspace("plugin-github")
        .map_err(|error| error.to_string())?;
    let archive = directory.path().join("package.ncpkg");
    let response = response(client, download, false, expected, None).await?;
    let downloaded = network::write_body(response, &archive, expected, "GitHub").await?;
    if downloaded.size != expected {
        return Err("GitHub package size mismatch".into());
    }
    if !downloaded.zip {
        return Err(
            "Expected a .ncpkg ZIP package; GitHub returned another file (possibly HTML/XML)"
                .into(),
        );
    }
    if !asset["digest"].is_null() && asset["digest"] != format!("sha256:{}", downloaded.sha256) {
        return Err("GitHub package SHA-256 mismatch".into());
    }
    let verified = tokio::task::spawn_blocking(move || package::inspect(&archive))
        .await
        .map_err(|error| error.to_string())??;
    if verified.inspection.archive_sha256 != downloaded.sha256 {
        return Err("GitHub package SHA-256 mismatch".into());
    }
    let manifest = verified.inspection.manifest;
    store.supports(&manifest)?;
    if store
        .source_binding(text(&manifest["id"]))?
        .is_some_and(|previous| previous.id != source.id)
    {
        return Err("Plugin source differs. Uninstall and explicitly clear the old source's private data before reinstalling.".into());
    }
    Ok(Pending {
        preview: Preview {
            token: Uuid::new_v4(),
            source,
            manifest,
            archive_sha256: downloaded.sha256,
            asset_name: name.into(),
            size: downloaded.size,
        },
        directory,
    })
}

async fn metadata(client: &Client, url: &str, missing: Option<&str>) -> Result<Value, String> {
    let response = response(client, git_url(url, true)?, true, JSON_LIMIT, missing).await?;
    let bytes = network::read_body(response, JSON_LIMIT, "GitHub").await?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "GitHub returned invalid release metadata (expected JSON object)")?;
    if !value.is_object() {
        return Err("GitHub returned invalid release metadata (expected JSON object)".into());
    }
    Ok(value)
}

async fn response(
    client: &Client,
    mut url: Url,
    api: bool,
    limit: usize,
    missing: Option<&str>,
) -> Result<Response, String> {
    for redirects in 0..=3 {
        git_url(url.as_str(), api)?;
        let response = client
            .get(url.clone())
            .header(header::USER_AGENT, "Netcatty-Plugin-Installer")
            .header(
                header::ACCEPT,
                if api {
                    "application/vnd.github+json"
                } else {
                    "application/octet-stream"
                },
            )
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    "GitHub download timed out"
                } else {
                    "Cannot reach GitHub. Check your network connection and try again"
                }
            })?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            if api {
                return Err("GitHub repository moved. Enter its current repository URL".into());
            }
            if redirects == 3 {
                return Err("Too many GitHub download redirects".into());
            }
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("GitHub download redirect has no destination")?;
            if location.bytes().any(invalid_url_char) {
                return Err("GitHub download redirected outside approved HTTPS hosts".into());
            }
            url = url
                .join(location)
                .map_err(|_| "GitHub download redirect has no destination")?;
            continue;
        }
        if !status.is_success() {
            if status == StatusCode::TOO_MANY_REQUESTS
                || (status == StatusCode::FORBIDDEN
                    && response
                        .headers()
                        .get("x-ratelimit-remaining")
                        .is_some_and(|n| n == "0"))
            {
                return Err("GitHub API rate limit reached. Try again later".into());
            }
            return Err(match status {
                StatusCode::NOT_FOUND => missing.unwrap_or("GitHub repository or asset not found. Only accessible public repositories are supported; private repositories require local import").into(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "GitHub access denied. Private repositories and login are not supported".into(),
                _ => format!("GitHub download failed (HTTP {})", status.as_u16()),
            });
        }
        network::content_length(&response, limit, "GitHub")?;
        if let Some(content_type) = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
        {
            let kind = content_type
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if kind == "text/html"
                || kind == "text/xml"
                || kind == "application/xml"
                || kind.ends_with("+xml")
            {
                return Err(
                    "GitHub returned HTML/XML instead of a plugin package or release metadata"
                        .into(),
                );
            }
        }
        return Ok(response);
    }
    Err("Too many GitHub download redirects".into())
}

fn invalid_url_char(byte: u8) -> bool {
    byte <= 32 || byte == 127 || byte == b'\\'
}

fn git_url(url: &str, api: bool) -> Result<Url, String> {
    let error = "GitHub download redirected outside approved HTTPS hosts";
    if url.bytes().any(invalid_url_char) {
        return Err(error.into());
    }
    let url = Url::parse(url).map_err(|_| error)?;
    let allowed = if api {
        url.host_str() == Some("api.github.com")
    } else {
        matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
    };
    if url.scheme() != "https"
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !allowed
    {
        return Err(error.into());
    }
    Ok(url)
}

fn repository(input: &str) -> Result<String, String> {
    let error = "Use https://github.com/owner/repo, github.com/owner/repo or owner/repo (repository only; no credentials, query, fragment or extra paths)";
    if input.encode_utf16().count() > 512 {
        return Err(error.into());
    }
    let value = input.trim().to_ascii_lowercase();
    let repository = ["https://github.com/", "http://github.com/", "github.com/"]
        .iter()
        .find_map(|prefix| value.strip_prefix(prefix))
        .unwrap_or(&value);
    let repository = repository.strip_suffix('/').unwrap_or(repository);
    let (owner, repo) = repository.split_once('/').ok_or(error)?;
    if owner.is_empty()
        || owner.len() > 39
        || owner.starts_with('-')
        || owner.ends_with('-')
        || owner.contains("--")
        || owner
            .bytes()
            .any(|c| !c.is_ascii_alphanumeric() && c != b'-')
        || repo.len() > 100
        || repo
            .bytes()
            .any(|c| !c.is_ascii_alphanumeric() && !b"._-".contains(&c))
    {
        return Err(error.into());
    }
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if matches!(repo, "" | "." | "..") || repo.ends_with(".git") {
        return Err(error.into());
    }
    Ok(format!("{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_preview_stays_with_the_window_that_reviewed_it() {
        let github = Github::default();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().to_owned();
        let store_directory = tempfile::tempdir().unwrap();
        let store =
            PackageStore::open(store_directory.path().into(), "1.2.2".into(), Vec::new()).unwrap();
        let token = Uuid::new_v4();
        github.0.lock().unwrap().previews.insert(
            "settings".into(),
            Pending {
                directory,
                preview: Preview {
                    token,
                    source: PluginSource::default(),
                    manifest: json!({}),
                    archive_sha256: "a".repeat(64),
                    asset_name: "fixture.ncpkg".into(),
                    size: 0,
                },
            },
        );
        assert!(
            github
                .install("main", token, &store)
                .unwrap_err()
                .contains("expired")
        );
        github.discard("settings", Some(Uuid::new_v4()));
        assert!(path.is_dir());
        github.close_owner("settings");
        assert!(!path.exists());
    }

    #[test]
    fn github_repository_and_download_hosts_are_pinned() {
        assert_eq!(
            repository("https://github.com/OWNER/Example.git/").unwrap(),
            "owner/example"
        );
        assert!(repository("https://github.com/owner/repo/releases/latest").is_err());
        assert!(git_url("https://release-assets.githubusercontent.com/object", false).is_ok());
        assert!(git_url("https://release-assets.githubusercontent.com/object", true).is_err());
        assert!(git_url("https://example.org/object", false).is_err());
    }
}
