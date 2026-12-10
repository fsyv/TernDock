use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use url::Url;

use super::icons::valid_image_data_url;

const MAX_ICONS: usize = 1000;
const MAX_ICON_FILE: u64 = 96 * 1024 * 1024;
const DEFAULT_COLOR: &str = "#247969";

type Key = (String, String);

pub(crate) struct SiteIcons {
    file: PathBuf,
    icons: Mutex<IndexMap<Key, Icon>>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Icon {
    host_id: String,
    origin: String,
    mode: Mode,
    pub(super) data_url: Option<String>,
    glyph: String,
    pub(super) color: String,
}

impl Icon {
    pub(super) fn glyph(&self) -> Option<&str> {
        (!self.glyph.is_empty()).then_some(self.glyph.as_str())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Mode {
    #[default]
    Auto,
    Custom,
}

fn origin(url: &Url) -> Option<String> {
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .then(|| url.origin().ascii_serialization())
}

fn key(host: &str, url: &Url) -> Option<Key> {
    if host.is_empty() {
        return None;
    }
    Some((host.to_owned(), origin(url)?))
}

fn normalize_icon(
    (host_id, origin): Key,
    mode: Mode,
    data_url: Option<String>,
    glyph: &str,
    color: Option<&str>,
) -> Option<Icon> {
    let data_url = data_url.filter(|value| valid_image_data_url(value));
    let glyph = glyph.trim();
    let mut start = 0;
    let mut units = 0;
    for char in glyph.chars() {
        units += char.len_utf16();
        if units > 4 {
            break;
        }
        start += char.len_utf8();
    }
    let glyph = glyph[..start].to_owned();
    if data_url.is_none() && glyph.is_empty() {
        return None;
    }
    let color = color
        .filter(|value| {
            value.len() == 7
                && value.starts_with('#')
                && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .unwrap_or(DEFAULT_COLOR)
        .into();
    Some(Icon {
        host_id,
        origin,
        mode,
        data_url,
        glyph,
        color,
    })
}

impl SiteIcons {
    pub(crate) fn load(file: PathBuf) -> Self {
        let icons = read_records(&file)
            .unwrap_or_default()
            .into_iter()
            .take(MAX_ICONS)
            .filter_map(|raw| {
                let url = Url::parse(raw["origin"].as_str()?).ok()?;
                let host_id = raw["hostId"].as_str()?;
                let host_id: String = host_id.chars().take(256).collect();
                let key = key(&host_id, &url)?;
                let mode = if raw["mode"] == "custom" {
                    Mode::Custom
                } else {
                    Mode::Auto
                };
                let icon = normalize_icon(
                    key.clone(),
                    mode,
                    raw["dataUrl"].as_str().map(str::to_owned),
                    raw["glyph"].as_str().unwrap_or_default(),
                    raw["color"].as_str(),
                )?;
                Some((key, icon))
            })
            .collect();
        Self {
            file,
            icons: Mutex::new(icons),
        }
    }

    pub(super) fn get(&self, host: &str, url: &Url) -> Option<Icon> {
        self.icons.lock().unwrap().get(&key(host, url)?).cloned()
    }

    pub(super) fn custom(
        &self,
        host: &str,
        url: &Url,
        data: Option<String>,
        glyph: &str,
        color: Option<&str>,
    ) -> Result<bool, String> {
        self.set(host, url, Mode::Custom, data, glyph, color)
    }

    #[cfg(windows)]
    pub(super) fn auto(&self, host: &str, url: &Url, data: String) -> Result<bool, String> {
        self.set(host, url, Mode::Auto, Some(data), "", None)
    }

    fn set(
        &self,
        host: &str,
        url: &Url,
        mode: Mode,
        data: Option<String>,
        glyph: &str,
        color: Option<&str>,
    ) -> Result<bool, String> {
        let key = key(host, url).ok_or("Invalid website address")?;
        let mut icons = self.icons.lock().unwrap();
        let previous = icons.get(&key);
        if mode == Mode::Auto && previous.is_some_and(|icon| icon.mode == Mode::Custom) {
            return Ok(false);
        }
        if previous.is_none() && icons.len() >= MAX_ICONS {
            return Err("Website icon limit reached".into());
        }
        let next =
            normalize_icon(key.clone(), mode, data, glyph, color).ok_or("Website icon is empty")?;
        if previous == Some(&next) {
            return Ok(false);
        }
        let old = icons.insert(key.clone(), next);
        if let Err(error) = self.persist(&icons) {
            if let Some(old) = old {
                icons.insert(key, old);
            } else {
                icons.shift_remove(&key);
            }
            return Err(error.to_string());
        }
        Ok(true)
    }

    pub(super) fn reset(&self, host: &str, url: &Url) -> Result<bool, String> {
        let key = key(host, url).ok_or("Invalid website address")?;
        let mut icons = self.icons.lock().unwrap();
        let Some((index, key, icon)) = icons.shift_remove_full(&key) else {
            return Ok(false);
        };
        if let Err(error) = self.persist(&icons) {
            icons.shift_insert(index, key, icon);
            return Err(error.to_string());
        }
        Ok(true)
    }

    fn persist(&self, icons: &IndexMap<Key, Icon>) -> io::Result<()> {
        let directory = self
            .file
            .parent()
            .ok_or_else(|| io::Error::other("Website icon directory is unavailable"))?;
        fs::create_dir_all(directory)?;
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut staged, &icons.values().collect::<Vec<_>>())?;
        staged.as_file().sync_data()?;
        staged.persist(&self.file).map_err(|error| error.error)?;
        Ok(())
    }
}

fn read_records(path: &Path) -> io::Result<Vec<serde_json::Value>> {
    let file = fs::File::open(path)?;
    if file.metadata()?.len() > MAX_ICON_FILE {
        return Err(io::Error::other(
            "Website icon store exceeds its size limit",
        ));
    }
    Ok(serde_json::from_reader(file.take(MAX_ICON_FILE + 1))?)
}
