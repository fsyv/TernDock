use std::{collections::HashSet, sync::Mutex};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, EventTarget, Manager};

use super::array;

const KINDS: [&str; 4] = ["workspace", "host", "session", "device"];
const EVENT: &str = "netcatty:plugins:scope-catalog-changed";

#[derive(Default)]
pub(super) struct ScopeCatalogs(Mutex<Vec<(String, Value)>>);

impl ScopeCatalogs {
    pub(super) fn current(&self) -> Value {
        let catalogs = self.0.lock().unwrap();
        let mut result = json!({});
        let mut total = 0;
        for kind in KINDS {
            let default = if kind == "device" {
                vec![json!({"id": "device", "label": "This device"})]
            } else {
                Vec::new()
            };
            let mut seen = HashSet::new();
            let entries = catalogs
                .iter()
                .flat_map(|(_, catalog)| array(&catalog[kind]))
                .chain(default.iter())
                .filter(|entry| seen.insert(entry["id"].as_str()))
                .take(4096usize.saturating_sub(total))
                .cloned()
                .collect::<Vec<_>>();
            total += entries.len();
            result[kind] = json!(entries);
        }
        result
    }

    pub(super) fn set(&self, app: &AppHandle, owner: &str, request: &Value) -> Result<(), String> {
        let mut catalog = json!({});
        let mut total = 0;
        for kind in KINDS {
            let mut seen = HashSet::new();
            let mut entries = Vec::new();
            for item in array(&request[kind]) {
                let id = item["id"].as_str().map(str::trim).unwrap_or_default();
                let label = item["label"].as_str().map(str::trim).unwrap_or_default();
                if id.is_empty()
                    || id.contains('\0')
                    || id.encode_utf16().count() > 256
                    || label.is_empty()
                    || label.encode_utf16().count() > 512
                    || !seen.insert(id)
                {
                    continue;
                }
                total += 1;
                if total > 4096 {
                    return Err("Plugin setting scope catalog is too large".into());
                }
                entries.push(json!({"id": id, "label": label}));
            }
            catalog[kind] = json!(entries);
        }
        let mut catalogs = self.0.lock().unwrap();
        if let Some((_, current)) = catalogs.iter_mut().find(|(label, _)| label == owner) {
            *current = catalog;
        } else {
            catalogs.push((owner.into(), catalog));
        }
        drop(catalogs);
        self.publish(app);
        Ok(())
    }

    pub(super) fn close(&self, app: &AppHandle, owner: Option<&str>) {
        let mut catalogs = self.0.lock().unwrap();
        let before = catalogs.len();
        catalogs.retain(|(label, _)| owner.is_some_and(|owner| owner != label));
        let changed = before != catalogs.len();
        drop(catalogs);
        if changed {
            self.publish(app);
        }
    }

    fn publish(&self, app: &AppHandle) {
        let current = self.current();
        for label in app.webview_windows().keys().filter(|label| {
            matches!(label.as_str(), "main" | "settings") || label.starts_with("session-window-")
        }) {
            let _ = app.emit_to(EventTarget::webview_window(label), EVENT, &current);
        }
    }
}

pub(super) fn scope_id<'a>(scope: &str, scope_id: &'a Value) -> Result<&'a str, String> {
    if scope == "application" {
        return Ok("application");
    }
    if scope == "device" && scope_id.is_null() {
        return Ok("device");
    }
    scope_id
        .as_str()
        .filter(|value| !value.contains('\0') && (1..=256).contains(&value.encode_utf16().count()))
        .ok_or_else(|| format!("Plugin {scope} setting requires a valid scope ID"))
}

pub(super) fn storage_key(id: &str, scope: &str, selected: &str) -> String {
    if scope == "application" {
        id.into()
    } else {
        format!("{id}\0{scope}\0{selected}")
    }
}
