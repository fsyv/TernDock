use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::plugins::{package, store::PluginSource};

use super::network::MarketTransport;

pub(super) const OFFICIAL_ORIGIN: &str = "https://plugins.netcatty.app";
pub(super) const CATALOG_LIMIT: usize = 2 * 1024 * 1024;
const POINTER_LIMIT: usize = 16 * 1024;
const IMAGE_LIMIT: usize = 256 * 1024;
const PACKAGE_LIMIT: usize = 16 * 1024 * 1024;
const BUILTIN: &str = include_str!("../../../../runtime/plugins/catalog.json");
const INDEX_SCHEMA: &str =
    include_str!("../../../../runtime/plugins/distribution/index.schema.json");
const DELIVERY_V1_SCHEMA: &str =
    include_str!("../../../../runtime/plugins/distribution/delivery.schema.json");
const DELIVERY_V2_SCHEMA: &str =
    include_str!("../../../../runtime/plugins/distribution/delivery-v2.schema.json");

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Resource {
    pub path: String,
    pub sha256: String,
    pub size: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pointer {
    schema_version: u16,
    registry_commit: String,
    snapshot_id: String,
    catalog: Resource,
    index: Resource,
    delivery: Resource,
}

#[derive(Clone)]
pub(super) struct Entry {
    pub value: Value,
    pub resources: Option<Value>,
    pub token: String,
}

impl Entry {
    pub fn resource(&self, kind: &str) -> Option<Resource> {
        serde_json::from_value(self.resources.as_ref()?.get(kind)?.clone()).ok()
    }

    pub fn images(&self) -> Vec<Resource> {
        self.resources
            .as_ref()
            .and_then(|content| content.get("readmeImages"))
            .and_then(|images| serde_json::from_value(images.clone()).ok())
            .unwrap_or_default()
    }

    pub fn id(&self) -> &str {
        text(&self.value["id"])
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub entries: Vec<Entry>,
    pub status: &'static str,
    pub error: Option<String>,
}

impl Snapshot {
    fn new(
        source: &PluginSource,
        catalog: Vec<Value>,
        mut resources: HashMap<String, Value>,
        status: &'static str,
    ) -> Result<Self, String> {
        let entries = catalog
            .into_iter()
            .map(|entry| {
                let resource = resources.remove(text(&entry["id"]));
                let token = serde_json::to_vec(&(&source.id, &entry, &resource))
                    .map_err(|err| err.to_string())?;
                Ok(Entry {
                    value: entry,
                    resources: resource,
                    token: sha256(&token),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self {
            entries,
            status,
            error: None,
        })
    }

    pub fn builtin(source: &PluginSource) -> Result<Self, String> {
        let catalog = if source.id == "official" {
            validate_catalog(parse(BUILTIN.as_bytes(), CATALOG_LIMIT)?, OFFICIAL_ORIGIN)?
        } else {
            Vec::new()
        };
        Self::new(source, catalog, HashMap::new(), "builtin")
    }

    pub fn selected(&self, id: &str, token: &str) -> Result<Entry, String> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.id() == id)
            .ok_or("Plugin is not in the curated catalog")?;
        if token != entry.token {
            return Err(
                "Catalog entry changed. Refresh and review this version before continuing.".into(),
            );
        }
        Ok(entry.clone())
    }

    pub fn response(&self) -> Value {
        let entries: Vec<_> = self
            .entries
            .iter()
            .map(|entry| {
                let mut value = entry.value.clone();
                value["selectionToken"] = json!(entry.token);
                value
            })
            .collect();
        json!({"entries": entries, "source": self.status, "error": self.error})
    }
}

pub(super) async fn fetch(
    source: &PluginSource,
    transport: &MarketTransport,
) -> Result<Snapshot, String> {
    let bytes = transport.read("/v1/snapshot.json", POINTER_LIMIT).await?;
    let pointer = parse_pointer(&bytes)?;
    let (catalog, index, delivery) = tokio::try_join!(
        transport.read(&pointer.catalog.path, pointer.catalog.size),
        transport.read(&pointer.index.path, pointer.index.size),
        transport.read(&pointer.delivery.path, pointer.delivery.size),
    )?;
    verified_snapshot(source, &pointer, &catalog, &index, &delivery)
}

fn parse_pointer(bytes: &[u8]) -> Result<Pointer, String> {
    let pointer: Pointer = serde_json::from_value(parse(bytes, POINTER_LIMIT)?)
        .map_err(|_| "Invalid static snapshot pointer".to_owned())?;
    if pointer.schema_version != 1
        || !is_hex(&pointer.registry_commit, 40)
        || !is_hex(&pointer.snapshot_id, 64)
        || pointer.snapshot_id != pointer.delivery.sha256
    {
        return Err("Invalid static snapshot pointer".into());
    }
    for (kind, reference) in [
        ("catalog", &pointer.catalog),
        ("index", &pointer.index),
        ("delivery", &pointer.delivery),
    ] {
        assert_reference(
            reference,
            &format!("/snapshots/{}/{kind}.json", pointer.snapshot_id),
            CATALOG_LIMIT,
        )?;
    }
    Ok(pointer)
}

fn verified_snapshot(
    source: &PluginSource,
    pointer: &Pointer,
    catalog: &[u8],
    index: &[u8],
    delivery: &[u8],
) -> Result<Snapshot, String> {
    let origin = source
        .origin
        .as_deref()
        .ok_or("Market source has no origin")?;
    verify_bytes(catalog, &pointer.catalog)?;
    verify_bytes(index, &pointer.index)?;
    verify_bytes(delivery, &pointer.delivery)?;
    let catalog = validate_catalog(parse(catalog, CATALOG_LIMIT)?, origin)?;
    let index = parse(index, CATALOG_LIMIT)?;
    let delivery = parse(delivery, CATALOG_LIMIT)?;
    let resources = validate_set(pointer, &catalog, &index, &delivery, origin)?;
    Snapshot::new(source, catalog, resources, "registry")
}

fn validate_catalog(value: Value, origin: &str) -> Result<Vec<Value>, String> {
    let entries = value
        .as_array()
        .filter(|list| list.len() <= 1_000)
        .ok_or("Invalid plugin catalog")?;
    let required = [
        "id",
        "version",
        "name",
        "description",
        "author",
        "repository",
        "commit",
        "license",
        "readme",
    ];
    let mut ids = HashSet::new();
    for entry in entries {
        let fields = entry.as_object().ok_or("Invalid plugin catalog")?;
        let id = text(&entry["id"]);
        let repo = text(&entry["repository"]);
        let readme = text(&entry["readme"]);
        if fields.keys().any(|key| {
            !required.contains(&key.as_str()) && !matches!(key.as_str(), "artifact" | "manifest")
        }) || required.iter().any(|key| {
            entry[key]
                .as_str()
                .is_none_or(|v| v.encode_utf16().count() > 4_096)
        }) || !plugin_id(id)
            || !ids.insert(id)
            || !is_hex(text(&entry["commit"]), 40)
            || ["license", "author", "name"]
                .iter()
                .any(|key| text(&entry[key]).is_empty())
            || !valid_repository(repo)
            || !valid_readme(readme)
        {
            return Err("Invalid or unpinned plugin catalog entry".into());
        }
        let manifest = &entry["manifest"];
        package::validate_shape(manifest)
            .map_err(|error| format!("Catalog manifest is invalid: {error}"))?;
        if manifest["id"] != entry["id"] || manifest["version"] != entry["version"] {
            return Err("Catalog package identity/version mismatch".into());
        }
        package::runtime_kind(manifest)?;
        if manifest["license"] != entry["license"] {
            return Err("Catalog package license mismatch".into());
        }
        if let Some(artifact) = entry.get("artifact") {
            let artifact = artifact
                .as_object()
                .filter(|value| value.len() == 2)
                .ok_or("Invalid catalog artifact metadata")?;
            let url = artifact
                .get("url")
                .and_then(Value::as_str)
                .ok_or("Invalid catalog artifact metadata")?;
            super::network::market_url(url, origin, false)?;
            if !artifact
                .get("sha256")
                .and_then(Value::as_str)
                .is_some_and(|v| is_hex(v, 64))
            {
                return Err("Catalog artifact requires SHA-256".into());
            }
        }
    }
    Ok(entries.clone())
}

fn valid_repository(repository: &str) -> bool {
    let Some((owner, name)) = repository.split_once('/') else {
        return false;
    };
    [owner, name].iter().all(|segment| {
        !matches!(*segment, "" | "." | "..")
            && segment
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    })
}

fn valid_readme(path: &str) -> bool {
    path.ends_with(".md")
        && !path
            .bytes()
            .any(|c| c < 32 || c == 127 || b"\\%?#".contains(&c))
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

fn validator<'a>(
    schema: &str,
    slot: &'a OnceLock<Result<jsonschema::Validator, String>>,
) -> Result<&'a jsonschema::Validator, String> {
    slot.get_or_init(|| {
        let schema = serde_json::from_str(schema)
            .map_err(|error| format!("Invalid pinned distribution schema: {error}"))?;
        jsonschema::draft202012::options()
            .offline()
            .should_validate_formats(true)
            .build(&schema)
            .map_err(|error| error.to_string())
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn validate_set(
    pointer: &Pointer,
    catalog: &[Value],
    index: &Value,
    delivery: &Value,
    origin: &str,
) -> Result<HashMap<String, Value>, String> {
    static INDEX: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    static DELIVERY_V1: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    static DELIVERY_V2: OnceLock<Result<jsonschema::Validator, String>> = OnceLock::new();
    validator(INDEX_SCHEMA, &INDEX)?
        .validate(index)
        .map_err(|error| format!("Invalid distribution index: {error}"))?;
    let v2 = delivery["schemaVersion"] == 2;
    let delivery_schema = if v2 {
        validator(DELIVERY_V2_SCHEMA, &DELIVERY_V2)
    } else {
        validator(DELIVERY_V1_SCHEMA, &DELIVERY_V1)
    }?;
    delivery_schema
        .validate(delivery)
        .map_err(|error| format!("Invalid static delivery: {error}"))?;
    if delivery["registryCommit"] != pointer.registry_commit
        || delivery["catalogSha256"] != pointer.catalog.sha256
        || delivery["indexSha256"] != pointer.index.sha256
    {
        return Err("Static snapshot documents do not match".into());
    }
    if !v2 && catalog.iter().any(|entry| entry.get("artifact").is_some()) {
        return Err("Static delivery v1 is source-only".into());
    }
    let mut current = HashMap::new();
    let mut index_ids = HashSet::new();
    for plugin in items(&index["plugins"]) {
        let id = text(&plugin["id"]);
        if !index_ids.insert(id) {
            return Err("Duplicate distribution index plugin".into());
        }
        let mut versions = HashMap::new();
        for version in items(&plugin["versions"]) {
            if version["entry"]["id"] != id
                || versions
                    .insert(text(&version["entry"]["version"]), version)
                    .is_some()
            {
                return Err("Invalid distribution version identity".into());
            }
        }
        if let Some(current_version) = plugin["current"].as_str() {
            let version = versions
                .get(current_version)
                .ok_or("Current distribution version is missing or withdrawn")?;
            let distribution = if version["entry"].get("artifact").is_some() {
                "release"
            } else {
                "source-only"
            };
            if !version["withdrawal"].is_null() || version["distribution"] != distribution {
                return Err("Current distribution version is missing or withdrawn".into());
            }
            current.insert(id, &version["entry"]);
        }
    }
    if current.len() != catalog.len()
        || catalog
            .iter()
            .any(|entry| current.get(text(&entry["id"])).copied() != Some(entry))
    {
        return Err("Catalog does not match the current non-withdrawn index".into());
    }
    let mut resources = HashMap::new();
    for item in items(&delivery["plugins"]) {
        let id = text(&item["id"]);
        let entry = current
            .get(id)
            .filter(|entry| {
                ["version", "repository", "commit"]
                    .iter()
                    .all(|key| entry[key] == item[key])
            })
            .ok_or("Delivery identity does not match catalog tuple")?;
        assert_asset(&item["readme"], &["md"])?;
        let mut images = HashSet::new();
        for image in items(&item["readmeImages"]) {
            let image = assert_asset(image, &["png", "webp"])?;
            if image.size == 0 || !images.insert(image.path) {
                return Err("Invalid or duplicate README image".into());
            }
        }
        for key in ["iconLight", "iconDark", "avatar"] {
            if !item[key].is_null() {
                assert_asset(&item[key], &["png", "webp"])?;
            }
        }
        if item["artifact"].is_null() {
            if entry.get("artifact").is_some() {
                return Err("Catalog package has no delivery resource".into());
            }
        } else {
            let artifact = parse_ref(&item["artifact"])?;
            assert_reference(
                &artifact,
                &format!("/assets/{}.ncpkg", artifact.sha256),
                PACKAGE_LIMIT,
            )?;
            if entry["artifact"]["sha256"] != artifact.sha256
                || entry["artifact"]["url"] != format!("{origin}{}", artifact.path)
            {
                return Err("Package delivery does not match catalog hash and source".into());
            }
        }
        if resources.insert(id.to_owned(), item.clone()).is_some() {
            return Err("Delivery identity does not match catalog tuple".into());
        }
    }
    if resources.len() != catalog.len() {
        return Err("Missing delivery entry for catalog plugin".into());
    }
    Ok(resources)
}

fn parse_ref(value: &Value) -> Result<Resource, String> {
    serde_json::from_value(value.clone())
        .map_err(|_| "Invalid static snapshot resource reference".into())
}

fn assert_asset(value: &Value, extensions: &[&str]) -> Result<Resource, String> {
    let resource = parse_ref(value)?;
    if !extensions
        .iter()
        .any(|extension| resource.path == format!("/assets/{}.{extension}", resource.sha256))
    {
        return Err("Invalid static asset path or format".into());
    }
    assert_reference(&resource, &resource.path, IMAGE_LIMIT)?;
    Ok(resource)
}

fn assert_reference(resource: &Resource, expected: &str, max: usize) -> Result<(), String> {
    if resource.path != expected || !is_hex(&resource.sha256, 64) || resource.size > max {
        return Err("Invalid static snapshot resource reference".into());
    }
    Ok(())
}

fn parse(bytes: &[u8], limit: usize) -> Result<Value, String> {
    if bytes.len() > limit {
        return Err("Static JSON exceeds size limit".into());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    let mut stack = vec![&value];
    let mut nodes = 0;
    while let Some(item) = stack.pop() {
        nodes += 1;
        if nodes > 100_000 {
            return Err("Static JSON exceeds supported structure".into());
        }
        match item {
            Value::Array(items) => stack.extend(items),
            Value::Object(items) => stack.extend(items.values()),
            _ => {}
        }
    }
    Ok(value)
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, bytes);
    package::hex(hash.as_ref())
}

pub(super) fn verify_bytes(bytes: &[u8], reference: &Resource) -> Result<(), String> {
    if bytes.len() != reference.size || sha256(bytes) != reference.sha256 {
        return Err("Static resource size or SHA-256 mismatch".into());
    }
    Ok(())
}

pub(super) fn plugin_id(value: &str) -> bool {
    (2..=128).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b".-".contains(&c))
}

pub(super) fn is_hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub(super) fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

pub(super) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const POINTER: &[u8] =
        include_bytes!("../../../../test-support/plugins/fixtures/static-distribution/snapshot.json");
    const CATALOG: &[u8] =
        include_bytes!("../../../../test-support/plugins/fixtures/static-distribution/catalog.json");
    const INDEX: &[u8] =
        include_bytes!("../../../../test-support/plugins/fixtures/static-distribution/index.json");
    const DELIVERY: &[u8] =
        include_bytes!("../../../../test-support/plugins/fixtures/static-distribution/delivery.json");

    #[test]
    fn verifies_the_pinned_publisher_snapshot_and_refuses_modified_bytes() {
        let pointer = parse_pointer(POINTER).unwrap();
        let source = super::super::official().identity;
        // A Windows checkout may translate these text fixtures to CRLF. Restore
        // the publisher's pinned LF bytes at the fixture boundary only.
        let lf = |bytes: &[u8]| {
            std::str::from_utf8(bytes)
                .unwrap()
                .replace("\r\n", "\n")
                .into_bytes()
        };
        let (catalog, index, delivery) = (lf(CATALOG), lf(INDEX), lf(DELIVERY));
        let snapshot = verified_snapshot(&source, &pointer, &catalog, &index, &delivery).unwrap();
        assert_eq!(snapshot.entries.len(), 2);
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-support/plugins/fixtures/static-distribution");
        for entry in &snapshot.entries {
            assert!(snapshot.selected(entry.id(), &entry.token).is_ok());
            let readme = entry.resource("readme").unwrap();
            let bytes = std::fs::read(fixture.join(readme.path.trim_start_matches('/'))).unwrap();
            verify_bytes(&lf(&bytes), &readme).unwrap();
            for kind in ["iconLight", "iconDark"] {
                if let Some(icon) = entry.resource(kind) {
                    let bytes =
                        std::fs::read(fixture.join(icon.path.trim_start_matches('/'))).unwrap();
                    verify_bytes(&bytes, &icon).unwrap();
                    let png = super::super::png_data(&bytes, &icon.path, 128, true).unwrap();
                    assert!(png.starts_with("data:image/png;base64,"));
                }
            }
            assert!(entry.resource("artifact").is_none());
            assert!(
                snapshot
                    .selected(entry.id(), "reviewed-a-different-snapshot")
                    .is_err()
            );
        }
        let mut altered = delivery;
        altered.push(b' ');
        assert!(verified_snapshot(&source, &pointer, &catalog, &index, &altered).is_err());
    }
}
