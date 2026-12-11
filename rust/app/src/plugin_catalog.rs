mod distribution;
mod github;
mod network;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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

use distribution::{Entry, OFFICIAL_ORIGIN, Resource, Snapshot, plugin_id, sha256, text};
use network::MarketTransport;

const SOURCE_LIMIT: u64 = 128 * 1024;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Request {
    Sources,
    AddSource {
        name: String,
        address: String,
    },
    UpdateSource {
        id: String,
        name: String,
        enabled: bool,
    },
    RemoveSource {
        id: String,
        disable_plugins: bool,
    },
    Catalog {
        source_id: Option<String>,
    },
    Readme {
        id: String,
        selection_token: String,
        source_id: Option<String>,
    },
    ReadmeImages {
        id: String,
        selection_token: String,
        source_id: Option<String>,
    },
    BrandIcon {
        id: String,
        selection_token: String,
        source_id: Option<String>,
    },
    Install {
        id: String,
        selection_token: String,
        source_id: Option<String>,
        accepted_source_id: Option<String>,
    },
    Author {
        request: Author,
    },
    GithubPrepare {
        repository: String,
    },
    GithubInstall {
        token: String,
    },
    GithubDiscard {
        token: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Author {
    Catalog {
        plugin_id: String,
        selection_token: String,
        source_id: Option<String>,
    },
    Installed {
        plugin_id: String,
    },
}

#[derive(Default)]
pub(crate) struct Outcome {
    pub value: Value,
    pub changed_source: Option<String>,
    pub disabled_plugins: Vec<String>,
}

impl From<Value> for Outcome {
    fn from(value: Value) -> Self {
        Self {
            value,
            ..Self::default()
        }
    }
}

pub(crate) struct PluginCatalog {
    source_file: PathBuf,
    state: Mutex<State>,
    github: github::Github,
    image_decode: tokio::sync::Semaphore,
}

#[derive(Clone, Deserialize, Serialize)]
struct Source {
    #[serde(flatten)]
    identity: PluginSource,
    enabled: bool,
}

struct CatalogSelection<'a> {
    plugin_id: &'a str,
    token: &'a str,
    source_id: &'a str,
}

struct State {
    sources: Vec<Source>,
    snapshots: HashMap<String, Snapshot>,
    published: HashMap<String, Vec<String>>,
    refreshing: HashMap<String, Arc<tokio::sync::Mutex<Option<bool>>>>,
    installing: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

impl PluginCatalog {
    pub(crate) fn open(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let source_file = root.join("rust-market-sources-v1.json");
        let sources = read_sources(&source_file)?;
        let mut snapshots = HashMap::new();
        snapshots.insert("official".into(), Snapshot::builtin(&official().identity)?);
        Ok(Self {
            source_file,
            state: Mutex::new(State {
                sources,
                snapshots,
                published: HashMap::new(),
                refreshing: HashMap::new(),
                installing: HashMap::new(),
            }),
            github: github::Github::default(),
            image_decode: tokio::sync::Semaphore::new(2),
        })
    }

    pub(crate) fn close_owner(&self, owner: &str) {
        self.github.close_owner(owner);
    }

    pub(crate) async fn dispatch(
        &self,
        owner: &str,
        request: Request,
        store: &PackageStore,
        proxy: &NetworkProxy,
        temp: &TempDirs,
    ) -> Result<Outcome, String> {
        let result = match request {
            Request::Sources => {
                let state = self.lock()?;
                json!(
                    std::iter::once(official())
                        .chain(state.sources.iter().cloned())
                        .collect::<Vec<_>>()
                )
            }
            Request::AddSource { name, address } => return self.add_source(&name, &address),
            Request::UpdateSource { id, name, enabled } => {
                return self.update_source(&id, &name, enabled);
            }
            Request::RemoveSource {
                id,
                disable_plugins,
            } => return self.remove_source(&id, disable_plugins, store),
            Request::Catalog { source_id } => {
                let id = source_id.as_deref().unwrap_or("official");
                self.refresh(id, proxy).await?;
                let mut state = self.lock()?;
                let snapshot = state
                    .snapshots
                    .get(id)
                    .ok_or("Plugin catalog unavailable")?
                    .clone();
                let changed = publish(&mut state, id, &snapshot);
                return Ok(Outcome {
                    value: snapshot.response(),
                    changed_source: changed,
                    ..Outcome::default()
                });
            }
            Request::Readme {
                id,
                selection_token,
                source_id,
            } => {
                let (source, entry) = self.selected(source_id.as_deref(), &id, &selection_token)?;
                let readme = entry.resource("readme").ok_or("No published README snapshot is available. Refresh the catalog or open its source link.")?;
                let transport = transport(&source, proxy)?;
                let bytes = transport.verified(&readme).await?;
                self.selected(source_id.as_deref(), &id, &selection_token)?;
                json!(String::from_utf8_lossy(&bytes))
            }
            Request::ReadmeImages {
                id,
                selection_token,
                source_id,
            } => {
                let (source, entry) = self.selected(source_id.as_deref(), &id, &selection_token)?;
                let transport = transport(&source, proxy)?;
                let mut images = serde_json::Map::new();
                for image in entry.images() {
                    let key = image.path.clone();
                    if let Ok(value) = self.image(&transport, image, 1024, false).await {
                        images.insert(key, json!(value));
                    }
                }
                self.selected(source_id.as_deref(), &id, &selection_token)?;
                Value::Object(images)
            }
            Request::BrandIcon {
                id,
                selection_token,
                source_id,
            } => {
                let (source, entry) = self.selected(source_id.as_deref(), &id, &selection_token)?;
                let transport = transport(&source, proxy)?;
                let (light, dark) = tokio::join!(
                    self.optional_image(&transport, entry.resource("iconLight"), 128, true),
                    self.optional_image(&transport, entry.resource("iconDark"), 128, true),
                );
                self.selected(source_id.as_deref(), &id, &selection_token)?;
                json!({"light": light, "dark": dark})
            }
            Request::Install {
                id,
                selection_token,
                source_id,
                accepted_source_id,
            } => {
                return self
                    .install(
                        CatalogSelection {
                            plugin_id: &id,
                            token: &selection_token,
                            source_id: source_id.as_deref().unwrap_or("official"),
                        },
                        accepted_source_id.as_deref(),
                        store,
                        proxy,
                        temp,
                    )
                    .await;
            }
            Request::Author { request } => self.author(request, store, proxy).await?,
            Request::GithubPrepare { repository } => {
                self.github
                    .prepare(owner, &repository, store, proxy, temp)
                    .await?
            }
            Request::GithubInstall { token } => {
                let token = Uuid::parse_str(&token)
                    .map_err(|_| "GitHub package preview expired. Download and review it again")?;
                let value = self.github.install(owner, token, store)?;
                let id = text(&value["id"]).to_owned();
                return Ok(Outcome {
                    value,
                    disabled_plugins: vec![id],
                    ..Outcome::default()
                });
            }
            Request::GithubDiscard { token } => {
                match token {
                    None => self.github.discard(owner, None),
                    Some(token) => {
                        if let Ok(token) = Uuid::parse_str(&token) {
                            self.github.discard(owner, Some(token));
                        }
                    }
                }
                Value::Null
            }
        };
        Ok(result.into())
    }

    fn add_source(&self, name: &str, address: &str) -> Result<Outcome, String> {
        let source = Source {
            identity: third_party(name, address)?,
            enabled: true,
        };
        let mut state = self.lock()?;
        if state
            .sources
            .iter()
            .any(|item| item.identity.id == source.identity.id)
        {
            return Err("This market source already exists".into());
        }
        if state.sources.len() >= 32 {
            return Err("At most 32 third-party sources are supported".into());
        }
        let mut next = state.sources.clone();
        next.push(source.clone());
        self.persist_sources(&mut state, next)?;
        Ok(json!(source).into())
    }

    fn update_source(&self, id: &str, name: &str, enabled: bool) -> Result<Outcome, String> {
        let mut state = self.lock()?;
        let mut next = state.sources.clone();
        let entry = next
            .iter_mut()
            .find(|entry| entry.identity.id == id)
            .ok_or("Third-party source does not exist")?;
        entry.identity = third_party(name, entry.identity.origin.as_deref().unwrap_or_default())?;
        entry.enabled = enabled;
        let view = json!(entry);
        self.persist_sources(&mut state, next)?;
        Ok(Outcome {
            value: view,
            changed_source: Some(id.into()),
            ..Outcome::default()
        })
    }

    fn remove_source(
        &self,
        id: &str,
        disable_plugins: bool,
        store: &PackageStore,
    ) -> Result<Outcome, String> {
        let mut state = self.lock()?;
        let next: Vec<_> = state
            .sources
            .iter()
            .filter(|entry| entry.identity.id != id)
            .cloned()
            .collect();
        if next.len() == state.sources.len() {
            return Err("Third-party source does not exist".into());
        }
        self.persist_sources(&mut state, next)?;
        state.snapshots.remove(id);
        state.published.remove(id);
        state.refreshing.remove(id);
        state.installing.remove(id);
        let disabled_plugins = if disable_plugins {
            store.disable_source(id)?
        } else {
            Vec::new()
        };
        Ok(Outcome {
            value: Value::Null,
            changed_source: Some(id.into()),
            disabled_plugins,
        })
    }

    fn persist_sources(&self, state: &mut State, next: Vec<Source>) -> Result<(), String> {
        let parent = self
            .source_file
            .parent()
            .ok_or("Plugin sources directory unavailable")?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
        serde_json::to_writer(&mut temporary, &next).map_err(|error| error.to_string())?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| error.to_string())?;
        temporary
            .persist(&self.source_file)
            .map_err(|error| error.error.to_string())?;
        state.sources = next;
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, String> {
        self.state
            .lock()
            .map_err(|_| "Plugin catalog unavailable".into())
    }

    async fn refresh(&self, id: &str, proxy: &NetworkProxy) -> Result<bool, String> {
        let gate = {
            let mut state = self.lock()?;
            state.source(id)?;
            state.refreshing.entry(id.into()).or_default().clone()
        };
        let mut refreshing = match gate.try_lock() {
            Ok(refreshing) => refreshing,
            Err(_) => {
                let refreshing = gate.lock().await;
                self.lock()?.source(id)?;
                if let Some(success) = *refreshing {
                    return Ok(success);
                }
                refreshing
            }
        };
        *refreshing = None;
        let source = self.lock()?.source(id)?;
        let next = match transport(&source, proxy) {
            Ok(transport) => distribution::fetch(&source, &transport).await,
            Err(error) => Err(error),
        };
        let mut state = self.lock()?;
        state.source(id)?;
        if state
            .refreshing
            .get(id)
            .is_none_or(|expected| !Arc::ptr_eq(expected, &gate))
        {
            return Err("This market source was removed; refresh it again".into());
        }
        match next {
            Ok(snapshot) => {
                state.snapshots.insert(id.into(), snapshot);
                *refreshing = Some(true);
                Ok(true)
            }
            Err(error) => {
                let snapshot = match state.snapshots.entry(id.into()) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(Snapshot::builtin(&source)?)
                    }
                };
                if snapshot.status == "registry" {
                    snapshot.status = "cached";
                }
                snapshot.error = Some(error.chars().take(1024).collect());
                *refreshing = Some(false);
                Ok(false)
            }
        }
    }

    fn selected(
        &self,
        source_id: Option<&str>,
        id: &str,
        token: &str,
    ) -> Result<(PluginSource, Entry), String> {
        let source_id = source_id.unwrap_or("official");
        let state = self.lock()?;
        let source = state.source(source_id)?;
        let entry = state
            .snapshots
            .get(source_id)
            .ok_or("Plugin is not in the curated catalog")?
            .selected(id, token)?;
        Ok((source, entry))
    }

    async fn install(
        &self,
        selection: CatalogSelection<'_>,
        accepted: Option<&str>,
        store: &PackageStore,
        proxy: &NetworkProxy,
        temp: &TempDirs,
    ) -> Result<Outcome, String> {
        let CatalogSelection {
            plugin_id: id,
            token,
            source_id,
        } = selection;
        if source_id != "official" && accepted != Some(source_id) {
            return Err("Review and confirm this third-party source before installing".into());
        }
        self.selected(Some(source_id), id, token)?;
        let install_gate = self
            .lock()?
            .installing
            .entry(source_id.into())
            .or_default()
            .clone();
        let _installing = install_gate
            .try_lock()
            .map_err(|_| "A catalog installation is already in progress")?;
        if !self.refresh(source_id, proxy).await? {
            return Err(
                "Registry refresh failed. Cached catalogs are browse-only; retry when online."
                    .into(),
            );
        }
        let (source, entry) = self.selected(Some(source_id), id, token)?;
        let reference = entry
            .resource("artifact")
            .ok_or("This source example has no published package; build and import locally")?;
        let directory = temp
            .workspace("plugin-catalog")
            .map_err(|error| error.to_string())?;
        let archive = directory.path().join("package.ncpkg");
        transport(&source, proxy)?
            .download(&reference, &archive)
            .await?;
        let mut state = self.lock()?;
        let source = state.source(source_id)?;
        let snapshot = state
            .snapshots
            .get(source_id)
            .ok_or("Plugin catalog unavailable")?
            .clone();
        snapshot.selected(id, token)?;
        let plugin = store.install(
            &archive,
            InstallOptions {
                enable: Some(false),
                source,
                expected_package: Some(ExpectedPackage {
                    sha256: reference.sha256,
                    manifest: entry.value["manifest"].clone(),
                }),
            },
        )?;
        Ok(Outcome {
            value: json!(plugin),
            changed_source: publish(&mut state, source_id, &snapshot),
            disabled_plugins: vec![id.into()],
        })
    }

    async fn author(
        &self,
        request: Author,
        store: &PackageStore,
        proxy: &NetworkProxy,
    ) -> Result<Value, String> {
        match request {
            Author::Catalog {
                plugin_id: id,
                selection_token: token,
                source_id,
            } => {
                if !plugin_id(&id) {
                    return Err("Invalid plugin author request".into());
                }
                self.catalog_author(source_id.as_deref(), &id, &token, proxy)
                    .await
            }
            Author::Installed { plugin_id: id } => {
                if !plugin_id(&id) {
                    return Err("Invalid installed author request".into());
                }
                let Some(plugin) = store.get(&id)? else {
                    return Ok(Value::Null);
                };
                let source_id = &plugin.source.id;
                let known = {
                    let state = self.lock()?;
                    let catalog = state.snapshots.get(source_id);
                    if plugin.runtime.quarantined_at.is_some() || state.source(source_id).is_err() {
                        None
                    } else {
                        catalog
                            .and_then(|catalog| {
                                catalog.entries.iter().find(|entry| {
                                    entry.id() == id
                                        && entry.value["version"] == plugin.active_version
                                        && entry.value["artifact"]["sha256"]
                                            == plugin.archive_sha256
                                        && entry.value["manifest"] == plugin.manifest
                                })
                            })
                            .cloned()
                    }
                };
                let fallback = || {
                    json!({"author": text(&plugin.manifest["publisher"]), "avatar": null, "officialMaintained": false,
                    "sourceId": source_id, "version": plugin.active_version, "archiveSha256": plugin.archive_sha256})
                };
                if let Some(entry) = known {
                    let author = self
                        .catalog_author(Some(source_id), &id, &entry.token, proxy)
                        .await
                        .unwrap_or_else(|_| fallback());
                    if store.get(&id)?.is_none_or(|current| {
                        current.archive_sha256 != plugin.archive_sha256
                            || current.source != plugin.source
                    }) {
                        return Err("Installed plugin changed while loading its author".into());
                    }
                    return Ok(author);
                }
                Ok(fallback())
            }
        }
    }

    async fn catalog_author(
        &self,
        source_id: Option<&str>,
        id: &str,
        token: &str,
        proxy: &NetworkProxy,
    ) -> Result<Value, String> {
        let (source, entry) = self.selected(source_id, id, token)?;
        let avatar = match entry.resource("avatar") {
            Some(resource) => {
                self.optional_image(&transport(&source, proxy)?, Some(resource), 64, false)
                    .await
            }
            None => None,
        };
        self.selected(source_id, id, token)?;
        let entry = entry.value;
        let maintained = source.id == "official"
            && source.origin.as_deref() == Some(OFFICIAL_ORIGIN)
            && (id.starts_with("com.binaricat.") || id.starts_with("com.netcatty."))
            && text(&entry["repository"])
                .split_once('/')
                .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case("binaricat"))
            && matches!(
                text(&entry["manifest"]["publisher"])
                    .to_ascii_lowercase()
                    .as_str(),
                "binaricat" | "netcatty"
            );
        Ok(
            json!({"author": entry["author"], "avatar": avatar, "officialMaintained": maintained, "sourceId": source.id,
            "version": entry["version"], "archiveSha256": entry["artifact"]["sha256"]}),
        )
    }

    async fn optional_image(
        &self,
        transport: &MarketTransport,
        resource: Option<Resource>,
        edge: u32,
        brand: bool,
    ) -> Option<String> {
        self.image(transport, resource?, edge, brand).await.ok()
    }

    async fn image(
        &self,
        transport: &MarketTransport,
        resource: Resource,
        edge: u32,
        brand: bool,
    ) -> Result<String, String> {
        let _decode = self
            .image_decode
            .acquire()
            .await
            .map_err(|_| "Plugin image decoder unavailable")?;
        let bytes = transport.verified(&resource).await?;
        tokio::task::spawn_blocking(move || png_data(&bytes, &resource.path, edge, brand))
            .await
            .map_err(|error| error.to_string())?
    }
}

impl State {
    fn source(&self, id: &str) -> Result<PluginSource, String> {
        if id == "official" {
            return Ok(official().identity);
        }
        self.sources
            .iter()
            .find(|item| item.identity.id == id && item.enabled)
            .map(|entry| entry.identity.clone())
            .ok_or_else(|| {
                "This market source was removed or disabled; no alternate source will be used"
                    .into()
            })
    }
}

fn publish(state: &mut State, id: &str, snapshot: &Snapshot) -> Option<String> {
    let identity: Vec<_> = snapshot
        .entries
        .iter()
        .map(|entry| entry.token.clone())
        .collect();
    if state.published.get(id) == Some(&identity) {
        return None;
    }
    state.published.insert(id.into(), identity);
    Some(id.into())
}

fn transport(source: &PluginSource, proxy: &NetworkProxy) -> Result<MarketTransport, String> {
    MarketTransport::new(
        source
            .origin
            .clone()
            .ok_or("Invalid market source origin")?,
        source.kind == "third-party",
        proxy,
    )
}

fn official() -> Source {
    Source {
        identity: PluginSource {
            id: "official".into(),
            kind: "official".into(),
            name: "Netcatty marketplace".into(),
            origin: Some(OFFICIAL_ORIGIN.into()),
            ..PluginSource::default()
        },
        enabled: true,
    }
}

fn read_sources(path: &std::path::Path) -> Result<Vec<Source>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut raw = Vec::new();
    file.take(SOURCE_LIMIT + 1)
        .read_to_end(&mut raw)
        .map_err(|error| error.to_string())?;
    if raw.len() as u64 > SOURCE_LIMIT {
        return Err("Invalid saved plugin sources".into());
    }
    let mut sources: Vec<Source> =
        serde_json::from_slice(&raw).map_err(|error| error.to_string())?;
    let mut seen = HashSet::new();
    if sources.len() > 32 {
        return Err("Invalid saved plugin sources".into());
    }
    for item in &mut sources {
        item.identity = canonical_source(item.identity.clone())?;
        if item.identity.kind != "third-party" || !seen.insert(item.identity.id.clone()) {
            return Err("Invalid saved plugin source".into());
        }
    }
    Ok(sources)
}

fn third_party(name: &str, address: &str) -> Result<PluginSource, String> {
    let invalid = "Use a public HTTPS origin without credentials, query or fragment";
    if address.encode_utf16().count() > 2048
        || address.contains(char::is_whitespace)
        || address.bytes().any(|c| b"\\%?#".contains(&c))
    {
        return Err(invalid.into());
    }
    let (prefix, rest) = address.split_once("://").ok_or(invalid)?;
    let authority = rest.split('/').next().unwrap_or_default();
    let path = &rest[authority.len()..];
    let url = Url::parse(address).map_err(|_| invalid)?;
    if !prefix.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains(['@', ':'])
        || !matches!(path, "" | "/" | "/v1/snapshot.json")
    {
        return Err(invalid.into());
    }
    let origin = url.origin().ascii_serialization();
    if origin == OFFICIAL_ORIGIN {
        return Err("The official source is already built in".into());
    }
    canonical_source(PluginSource {
        id: format!("third-party:{}", sha256(origin.as_bytes())),
        kind: "third-party".into(),
        name: name.into(),
        origin: Some(origin),
        ..PluginSource::default()
    })
}

fn png_data(bytes: &[u8], path: &str, edge: u32, brand: bool) -> Result<String, String> {
    if brand {
        package::validate_brand_icon(bytes, path)?;
    }
    let format = if path.ends_with(".png") {
        image::ImageFormat::Png
    } else if path.ends_with(".webp") {
        image::ImageFormat::WebP
    } else {
        return Err("Invalid plugin image format".into());
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|error| error.to_string())?;
    let image = if decoded.width() > edge || decoded.height() > edge {
        decoded.resize(edge, edge, image::imageops::FilterType::Lanczos3)
    } else {
        decoded
    };
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    let output = output.into_inner();
    let size_limit = if edge <= 128 {
        512 * 1024
    } else {
        4 * 1024 * 1024
    };
    if output.len() > size_limit {
        return Err("Plugin image output is too large".into());
    }
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(output)))
}
