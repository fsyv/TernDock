use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    sync::Mutex,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const FRESH_FOR: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_ENTRIES: usize = 32;
const MAX_MODELS: usize = 200;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
static IO: Mutex<()> = Mutex::new(());

#[derive(Default, Deserialize, Serialize)]
struct Store {
    version: u8,
    entries: BTreeMap<String, Entry>,
    aliases: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Entry {
    fetched_at: i64,
    models: Vec<Value>,
    current_model_id: Option<String>,
}

impl Entry {
    pub(super) fn fresh(&self) -> bool {
        let age = chrono::Utc::now()
            .timestamp_millis()
            .saturating_sub(self.fetched_at);
        (0..FRESH_FOR.as_millis() as i64).contains(&age)
    }

    pub(super) fn value(&self) -> Value {
        let current = self.current_model_id.as_deref().and_then(|id| {
            if self.models.iter().any(|row| matches_model(row, id)) {
                Some(id)
            } else {
                self.models.first().and_then(|row| row["id"].as_str())
            }
        });
        json!({"ok":true, "currentModelId":current, "models":self.models,
            "source":"last-known-good", "fetchedAt":timestamp(self.fetched_at)})
    }
}

pub(super) fn timestamp(milliseconds: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(milliseconds)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

pub(super) fn lookup(path: &Path, alias: &str, exact: Option<&str>) -> Option<Entry> {
    let _guard = IO.lock().ok()?;
    let mut store = read(path);
    let key = exact.or_else(|| store.aliases.get(alias).map(String::as_str))?;
    store
        .entries
        .remove(key)
        .filter(|entry| !entry.models.is_empty() && entry.models.len() <= MAX_MODELS)
}

pub(super) fn save(path: &Path, alias: String, exact: String, value: &Value, fetched_at: i64) {
    let Some(rows) = value["models"].as_array().filter(|rows| !rows.is_empty()) else {
        return;
    };
    let rows = || {
        rows.iter()
            .filter(|row| row["id"].as_str().is_some_and(|id| !id.is_empty()))
    };
    let mut models: Vec<_> = rows().take(MAX_MODELS).cloned().collect();
    if models.is_empty() {
        return;
    }
    let current_model_id = value["currentModelId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    if let Some(id) = &current_model_id
        && !models.iter().any(|row| matches_model(row, id))
        && let Some(current) = rows().find(|row| matches_model(row, id))
    {
        if models.len() == MAX_MODELS {
            models.pop();
        }
        models.push(current.clone());
    }
    let Ok(_guard) = IO.lock() else {
        return;
    };
    let mut store = read(path);
    store.version = 1;
    store.entries.insert(
        exact.clone(),
        Entry {
            fetched_at,
            models,
            current_model_id,
        },
    );
    store.aliases.insert(alias, exact);
    if store.entries.len() > MAX_ENTRIES {
        let mut order: Vec<_> = store
            .entries
            .iter()
            .map(|(key, entry)| (entry.fetched_at, key.clone()))
            .collect();
        order.sort_unstable();
        for (_, key) in order.into_iter().take(store.entries.len() - MAX_ENTRIES) {
            store.entries.remove(&key);
        }
    }
    store
        .aliases
        .retain(|_, key| store.entries.contains_key(key));
    while store.aliases.len() > MAX_ENTRIES {
        store.aliases.pop_first();
    }
    let _ = write(path, &store);
}

fn matches_model(row: &Value, id: &str) -> bool {
    row["id"] == id
        || id.rsplit_once('/').is_some_and(|(model, effort)| {
            row["id"] == model
                && row["thinkingLevels"]
                    .as_array()
                    .is_some_and(|levels| levels.iter().any(|level| level == effort))
        })
}

fn read(path: &Path) -> Store {
    let load = || {
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let store: Store = serde_json::from_slice(&bytes).ok()?;
        (store.version == 1
            && store.entries.len() <= MAX_ENTRIES
            && store.aliases.len() <= MAX_ENTRIES)
            .then_some(store)
    };
    load().unwrap_or_default()
}

fn write(path: &Path, store: &Store) -> Result<(), Box<dyn std::error::Error>> {
    let directory = path.parent().ok_or("Model catalog requires a directory")?;
    let data = serde_json::to_vec(store)?;
    if data.len() as u64 > MAX_BYTES {
        return Err("Model catalog cache limit exceeded".into());
    }
    fs::create_dir_all(directory)?;
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(&data)?;
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_the_current_model_and_uses_aliases_only_without_a_resolved_binary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.json");
        let mut models: Vec<_> = (0..=MAX_MODELS)
            .map(|number| json!({"id":number.to_string()}))
            .collect();
        models[MAX_MODELS]["thinkingLevels"] = json!(["high"]);
        let current = format!("{MAX_MODELS}/high");
        save(
            &path,
            "profile".into(),
            "first-binary".into(),
            &json!({"models":models,"currentModelId":current}),
            1,
        );
        assert!(lookup(&path, "profile", Some("second-binary")).is_none());
        let saved = lookup(&path, "profile", None).unwrap();
        assert!(!saved.fresh());
        assert_eq!(saved.models.len(), MAX_MODELS);
        assert_eq!(saved.value()["source"], "last-known-good");
        assert_eq!(saved.value()["currentModelId"], current);
    }
}
