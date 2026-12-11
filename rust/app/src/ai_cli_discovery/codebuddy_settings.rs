use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::Environment;

static SETTINGS: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Operation {
    InstallMarketplace {
        name: Option<String>,
        repo: Option<String>,
        auto_update: Option<bool>,
    },
    RemoveMarketplace {
        name: Option<String>,
        remove_plugins: Option<bool>,
    },
    #[serde(alias = "enablePlugin")]
    InstallPlugin {
        name: Option<String>,
        marketplace: Option<String>,
    },
    DisablePlugin {
        name: Option<String>,
        marketplace: Option<String>,
    },
}

pub(super) async fn request(env: &Environment, operation: Operation) -> Value {
    let home = env
        .get("USERPROFILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| env.home());
    let result = tokio::task::spawn_blocking(move || {
        let home = home.ok_or_else(|| "CodeBuddy user directory is unavailable".to_owned())?;
        let _lock = SETTINGS.lock().map_err(|error| error.to_string())?;
        edit(&home.join(".codebuddy"), operation)
    })
    .await;
    match result {
        Ok(Ok(result)) => json!({"ok":true,"result":result}),
        Ok(Err(error)) => json!({"ok":false,"error":error}),
        Err(error) => json!({"ok":false,"error":error.to_string()}),
    }
}

fn edit(root: &Path, operation: Operation) -> Result<Value, String> {
    let invalid = |message: &str| Ok(json!({"success":false,"message":message}));
    let mut settings = JsonFile::read(root.join("settings.json"))?;
    let enable_plugin = matches!(&operation, Operation::InstallPlugin { .. });
    match operation {
        Operation::InstallMarketplace {
            name,
            repo,
            auto_update,
        } => {
            let (Some(name), Some(repo)) = (present(name), present(repo)) else {
                return invalid("Marketplace name and repo are required");
            };
            if !repo.contains('/') {
                return invalid("Repo must be in format \"owner/repo\"");
            }
            let marketplaces = members(&mut settings.data, "extraKnownMarketplaces")?;
            if marketplaces.contains_key(&name) {
                return invalid(&format!("Marketplace \"{name}\" already exists"));
            }
            marketplaces.insert(name.clone(), json!({"source":{"source":"github","repo":repo},"autoUpdate":auto_update.unwrap_or(true)}));
            settings.save()?;
            Ok(success(format!(
                "Marketplace \"{name}\" installed successfully"
            )))
        }
        Operation::RemoveMarketplace {
            name,
            remove_plugins,
        } => {
            let Some(name) = present(name) else {
                return invalid("Marketplace name is required");
            };
            let mut known = JsonFile::read(root.join("plugins").join("known_marketplaces.json"))?;
            let in_settings = settings
                .data
                .get("extraKnownMarketplaces")
                .and_then(Value::as_object)
                .is_some_and(|entries| entries.contains_key(&name));
            let in_known = known.data.remove(&name).is_some();
            if !in_settings && !in_known {
                return invalid(&format!("Marketplace \"{name}\" not found"));
            }
            remove_entries(&mut settings.data, "extraKnownMarketplaces", |key| {
                key == name.as_str()
            })?;
            if remove_plugins.unwrap_or(true) {
                let suffix = format!("@{name}");
                remove_entries(&mut settings.data, "enabledPlugins", |key| {
                    key.ends_with(&suffix)
                })?;
            }
            let applied = settings.save()?;
            if in_known && let Err(error) = known.save() {
                return match replace(&settings.path, Some(&applied), settings.original.as_deref()) {
                    Ok(()) => Err(error),
                    Err(rollback) => Err(format!(
                        "{error}. Could not restore CodeBuddy settings: {rollback}"
                    )),
                };
            }
            Ok(success(format!(
                "Marketplace \"{name}\" removed successfully"
            )))
        }
        Operation::InstallPlugin { name, marketplace }
        | Operation::DisablePlugin { name, marketplace } => {
            let (Some(name), Some(marketplace)) = (present(name), present(marketplace)) else {
                return invalid("Plugin name and marketplace are required");
            };
            let id = format!("{name}@{marketplace}");
            members(&mut settings.data, "enabledPlugins")?.insert(id.clone(), json!(enable_plugin));
            settings.save()?;
            let action = if enable_plugin {
                "installed and enabled"
            } else {
                "disabled"
            };
            Ok(success(format!("Plugin \"{id}\" {action} successfully")))
        }
    }
}

fn present(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

fn success(message: String) -> Value {
    json!({"success":true,"message":message})
}

fn members<'a>(
    data: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    data.entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("Invalid CodeBuddy setting {key}"))
}

fn remove_entries(
    data: &mut Map<String, Value>,
    key: &str,
    remove: impl Fn(&str) -> bool,
) -> Result<(), String> {
    if let Some(value) = data.get_mut(key) {
        let entries = value
            .as_object_mut()
            .ok_or_else(|| format!("Invalid CodeBuddy setting {key}"))?;
        entries.retain(|name, _| !remove(name));
        if entries.is_empty() {
            data.remove(key);
        }
    }
    Ok(())
}

struct JsonFile {
    path: PathBuf,
    original: Option<Vec<u8>>,
    data: Map<String, Value>,
}

impl JsonFile {
    fn read(path: PathBuf) -> Result<Self, String> {
        let original = read_optional(&path).map_err(|error| error.to_string())?;
        let data = match &original {
            Some(bytes) => serde_json::from_slice(bytes)
                .map_err(|_| "CodeBuddy configuration contains invalid JSON")?,
            None => Map::new(),
        };
        Ok(Self {
            path,
            original,
            data,
        })
    }

    fn save(&self) -> Result<Vec<u8>, String> {
        let bytes = serde_json::to_vec_pretty(&self.data).map_err(|error| error.to_string())?;
        replace(&self.path, self.original.as_deref(), Some(&bytes))?;
        Ok(bytes)
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn replace(path: &Path, expected: Option<&[u8]>, bytes: Option<&[u8]>) -> Result<(), String> {
    let current = read_optional(path).map_err(|error| error.to_string())?;
    if current.as_deref() != expected {
        return Err("CodeBuddy configuration changed during the request".into());
    }
    let Some(bytes) = bytes else {
        return fs::remove_file(path).map_err(|error| error.to_string());
    };
    let parent = path
        .parent()
        .ok_or("CodeBuddy configuration directory is unavailable")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut pending = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    pending
        .write_all(bytes)
        .map_err(|error| error.to_string())?;
    pending
        .persist(path)
        .map(|_| ())
        .map_err(|error| error.to_string())
}
