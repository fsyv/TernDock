use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::Value;
use tauri::{Emitter, Manager, WebviewWindow};
use url::Url;
use uuid::Uuid;

use super::icons::valid_image_data_url;
use super::panel::{self, Panels};
use super::site_icons::SiteIcons;

const MAX_BOOKMARKS: usize = 1000;
const CHANGE_EVENT: &str = "netcatty:host-browser:bookmarks-changed";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bookmark {
    id: String,
    title: String,
    url: String,
    scope: &'static str,
    host_id: Option<String>,
    icon: String,
    icon_mode: &'static str,
    icon_data_url: Option<String>,
    color: String,
    order: i64,
    created_at: i64,
    updated_at: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PanelBookmark {
    #[serde(flatten)]
    bookmark: Bookmark,
    site_icon_data_url: Option<String>,
    site_icon_glyph: Option<String>,
    site_icon_color: Option<String>,
}

fn truncate(value: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, ch) in value.char_indices() {
        units += ch.len_utf16();
        if units > limit {
            return &value[..index];
        }
    }
    value
}

fn nonempty(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn safe_integer(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

fn normalize(raw: &Value) -> Result<Bookmark, String> {
    let raw = raw.as_object().ok_or("Invalid bookmark")?;
    let url =
        Url::parse(nonempty(raw.get("url")).unwrap_or_default()).map_err(|_| "Invalid URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Bookmarks require an HTTP or HTTPS address without credentials".into());
    }
    let hostname = url.host_str().unwrap_or_default();
    let (scope, host_id) = if nonempty(raw.get("scope")) == Some("all-hosts") {
        ("all-hosts", None)
    } else {
        let host_id = nonempty(raw.get("hostId")).ok_or("Host bookmark is missing its host")?;
        ("host", Some(truncate(host_id, 256).to_owned()))
    };
    let title = truncate(nonempty(raw.get("title")).unwrap_or(hostname).trim(), 120);
    let initial = title.chars().next().map(String::from);
    let icon = truncate(
        nonempty(raw.get("icon"))
            .or(initial.as_deref())
            .unwrap_or("◇")
            .trim(),
        4,
    );
    let color = nonempty(raw.get("color"))
        .filter(|value| {
            value.len() == 7
                && value.starts_with('#')
                && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .unwrap_or("#247969");
    let now = chrono::Utc::now().timestamp_millis();
    Ok(Bookmark {
        id: nonempty(raw.get("id"))
            .filter(|id| !id.trim().is_empty() && id.encode_utf16().count() <= 128)
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        title: if title.is_empty() { hostname } else { title }.to_owned(),
        url: url.to_string(),
        scope,
        host_id,
        icon: if icon.is_empty() { "◇" } else { icon }.to_owned(),
        icon_mode: if nonempty(raw.get("iconMode")) == Some("custom") {
            "custom"
        } else {
            "auto"
        },
        icon_data_url: nonempty(raw.get("iconDataUrl"))
            .filter(|url| valid_image_data_url(url))
            .map(str::to_owned),
        color: color.to_owned(),
        order: safe_integer(raw.get("order")).unwrap_or(0),
        created_at: safe_integer(raw.get("createdAt"))
            .filter(|value| *value > 0)
            .unwrap_or(now),
        updated_at: safe_integer(raw.get("updatedAt"))
            .filter(|value| *value > 0)
            .unwrap_or(now),
    })
}

pub(crate) struct Bookmarks {
    path: PathBuf,
    items: Mutex<Vec<Bookmark>>,
}

impl Bookmarks {
    pub(crate) fn load(path: PathBuf) -> Self {
        let items = fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice::<Vec<Value>>(&data).ok())
            .filter(|entries| entries.len() <= MAX_BOOKMARKS)
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| normalize(entry).ok())
            .collect();
        Self {
            path,
            items: Mutex::new(items),
        }
    }

    fn list(&self) -> Result<Vec<Bookmark>, String> {
        self.items
            .lock()
            .map(|items| items.clone())
            .map_err(|error| error.to_string())
    }

    fn apply(&self, raw: Value) -> Result<(), String> {
        let items = raw
            .as_array()
            .filter(|items| items.len() <= MAX_BOOKMARKS)
            .ok_or("Invalid bookmark list")?;
        let next = items.iter().map(normalize).collect::<Result<Vec<_>, _>>()?;
        let ids: HashSet<_> = next.iter().map(|item| &item.id).collect();
        if ids.len() != next.len() {
            return Err("Duplicate bookmark ID".into());
        }
        let mut current = self.items.lock().map_err(|error| error.to_string())?;
        self.persist(&next).map_err(|error| error.to_string())?;
        *current = next;
        Ok(())
    }

    fn upsert(&self, host_id: &str, mut raw: Value) -> Result<Bookmark, String> {
        let map = raw.as_object_mut().ok_or("Invalid bookmark")?;
        let mut items = self.items.lock().map_err(|error| error.to_string())?;
        let index =
            nonempty(map.get("id")).and_then(|id| items.iter().position(|item| item.id == id));
        let previous = index.map(|index| &items[index]);
        if previous.is_some_and(|item| !visible_to(item, host_id)) {
            return Err("Bookmark belongs to another host".into());
        }
        if previous.is_none() && items.len() >= MAX_BOOKMARKS {
            return Err("Bookmark limit reached".into());
        }
        map.insert("hostId".into(), host_id.into());
        let mut bookmark = normalize(&raw)?;
        if let Some(previous) = previous {
            bookmark.id.clone_from(&previous.id);
            bookmark.created_at = previous.created_at;
            bookmark.updated_at = chrono::Utc::now().timestamp_millis();
            bookmark.order = safe_integer(raw.get("order")).unwrap_or(previous.order);
            if bookmark.icon_data_url.is_none()
                && !raw.get("iconDataUrl").is_some_and(Value::is_null)
            {
                bookmark.icon_data_url.clone_from(&previous.icon_data_url);
            }
        }
        let mut next = items.clone();
        if let Some(index) = index {
            next[index] = bookmark.clone();
        } else {
            next.push(bookmark.clone());
        }
        self.persist(&next).map_err(|error| error.to_string())?;
        *items = next;
        Ok(bookmark)
    }

    fn remove(&self, host_id: &str, id: &str) -> Result<bool, String> {
        let mut items = self.items.lock().map_err(|error| error.to_string())?;
        if !items
            .iter()
            .any(|item| item.id == id && visible_to(item, host_id))
        {
            return Ok(false);
        }
        let next: Vec<_> = items.iter().filter(|item| item.id != id).cloned().collect();
        self.persist(&next).map_err(|error| error.to_string())?;
        *items = next;
        Ok(true)
    }

    fn persist(&self, items: &[Bookmark]) -> Result<(), Box<dyn std::error::Error>> {
        let parent = self
            .path
            .parent()
            .ok_or("Bookmark storage has no parent directory")?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, items)?;
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        Ok(())
    }
}

fn visible_to(bookmark: &Bookmark, host_id: &str) -> bool {
    bookmark.scope == "all-hosts" || bookmark.host_id.as_deref() == Some(host_id)
}

fn notify(window: &WebviewWindow) {
    let _ = window.app_handle().emit(CHANGE_EVENT, ());
    window.state::<Panels>().bookmarks_changed();
}

#[tauri::command]
pub(crate) async fn get_host_browser_bookmarks(
    window: WebviewWindow,
) -> Result<Vec<Bookmark>, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    window.state::<Bookmarks>().list()
}

#[tauri::command]
pub(crate) async fn apply_host_browser_bookmarks(
    window: WebviewWindow,
    items: Value,
) -> Result<bool, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || app.state::<Bookmarks>().apply(items))
        .await
        .map_err(|error| error.to_string())??;
    notify(&window);
    Ok(true)
}

#[tauri::command]
pub(crate) async fn list_host_browser_panel_bookmarks(
    window: WebviewWindow,
    browser_id: String,
) -> Result<Vec<PanelBookmark>, String> {
    let host_id = panel::owned_host(&window, &browser_id)?;
    let icons = window.state::<SiteIcons>();
    Ok(window
        .state::<Bookmarks>()
        .list()?
        .into_iter()
        .filter(|bookmark| visible_to(bookmark, &host_id))
        .map(|bookmark| {
            let icon = Url::parse(&bookmark.url)
                .ok()
                .and_then(|url| icons.get(&host_id, &url));
            PanelBookmark {
                bookmark,
                site_icon_data_url: icon.as_ref().and_then(|icon| icon.data_url.clone()),
                site_icon_glyph: icon
                    .as_ref()
                    .and_then(|icon| icon.glyph())
                    .map(str::to_owned),
                site_icon_color: icon.map(|icon| icon.color),
            }
        })
        .collect())
}

#[tauri::command]
pub(crate) async fn save_host_browser_panel_bookmark(
    window: WebviewWindow,
    browser_id: String,
    bookmark: Value,
) -> Result<Bookmark, String> {
    let host_id = panel::owned_host(&window, &browser_id)?;
    let app = window.app_handle().clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        app.state::<Bookmarks>().upsert(&host_id, bookmark)
    })
    .await
    .map_err(|error| error.to_string())??;
    notify(&window);
    Ok(result)
}

#[tauri::command]
pub(crate) async fn remove_host_browser_panel_bookmark(
    window: WebviewWindow,
    browser_id: String,
    id: String,
) -> Result<bool, String> {
    let host_id = panel::owned_host(&window, &browser_id)?;
    let app = window.app_handle().clone();
    let removed = tauri::async_runtime::spawn_blocking(move || {
        app.state::<Bookmarks>().remove(&host_id, &id)
    })
    .await
    .map_err(|error| error.to_string())??;
    if removed {
        notify(&window);
    }
    Ok(removed)
}
