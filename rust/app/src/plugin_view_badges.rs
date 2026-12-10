use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use icu_collator::Collator;
use serde_json::{Value, json};

use crate::plugins::store::InstalledPlugin;

#[derive(Debug)]
pub(crate) struct BadgeError {
    pub code: i32,
    pub message: String,
}

impl BadgeError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: -32003,
            message: message.into(),
        }
    }
}

struct Entry {
    runtime: String,
    badge: Value,
    updated_at: u128,
}

#[derive(Default)]
pub(crate) struct ViewBadges(Mutex<BTreeMap<(String, String), Entry>>);

impl ViewBadges {
    pub(crate) fn set(
        &self,
        plugin: &InstalledPlugin,
        runtime_id: &str,
        params: &Value,
        locked: bool,
    ) -> Result<bool, BadgeError> {
        self.set_with_clock(plugin, runtime_id, params, locked, || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        })
    }

    fn set_with_clock(
        &self,
        plugin: &InstalledPlugin,
        runtime_id: &str,
        params: &Value,
        locked: bool,
        clock: impl FnOnce() -> u128,
    ) -> Result<bool, BadgeError> {
        if locked {
            return Err(BadgeError {
                code: -32009,
                message: "Application is locked".into(),
            });
        }
        // The host authenticates the runtime and its active package before admission.
        if runtime_id.is_empty() || !plugin.enabled || plugin.runtime.status == "quarantined" {
            return Err(BadgeError {
                code: -32009,
                message: "Plugin runtime is unavailable".into(),
            });
        }

        let (view_id, badge) = normalize(&plugin.id, &plugin.manifest, params)?;
        let key = (plugin.id.clone(), view_id.to_owned());
        let mut entries = self.0.lock().unwrap();
        let existing = entries
            .get(&key)
            .filter(|entry| entry.runtime == runtime_id);
        let Some(badge) = badge else {
            return Ok(existing.is_some() && entries.remove(&key).is_some());
        };
        if existing.is_some_and(|entry| entry.badge == badge) {
            return Ok(false);
        }
        entries.insert(
            key,
            Entry {
                runtime: runtime_id.to_owned(),
                badge,
                updated_at: clock(),
            },
        );
        Ok(true)
    }

    pub(crate) fn list(&self, locked: bool) -> Value {
        if locked {
            return json!([]);
        }
        let entries = self.0.lock().unwrap();
        let mut badges: Vec<_> = entries
            .iter()
            .map(|((_, view), entry)| (view, entry))
            .collect();
        if let Ok(collator) = Collator::try_new(Default::default(), Default::default()) {
            badges.sort_by(|(a, _), (b, _)| collator.compare(a, b));
        }
        Value::Array(
            badges
                .into_iter()
                .map(|(_, entry)| {
                    let mut badge = entry.badge.clone();
                    badge["updatedAt"] = json!(entry.updated_at);
                    badge
                })
                .collect(),
        )
    }

    pub(crate) fn release_runtime(&self, runtime_id: &str) -> bool {
        let mut entries = self.0.lock().unwrap();
        let len = entries.len();
        entries.retain(|_, entry| entry.runtime != runtime_id);
        entries.len() != len
    }

    pub(crate) fn clear_plugin(&self, plugin_id: &str) -> bool {
        let mut entries = self.0.lock().unwrap();
        let len = entries.len();
        entries.retain(|(plugin, _), _| plugin != plugin_id);
        entries.len() != len
    }

    pub(crate) fn clear_all(&self) -> bool {
        let mut entries = self.0.lock().unwrap();
        let changed = !entries.is_empty();
        entries.clear();
        changed
    }
}

fn normalize<'a>(
    plugin_id: &str,
    manifest: &Value,
    params: &'a Value,
) -> Result<(&'a str, Option<Value>), BadgeError> {
    let params = params
        .as_object()
        .ok_or_else(|| BadgeError::invalid("Plugin view badge parameters must be an object"))?;
    let unknown_key = params
        .keys()
        .filter(|key| {
            !matches!(
                key.as_str(),
                "viewId" | "count" | "text" | "dot" | "tone" | "tooltip"
            )
        })
        // JavaScript enumerates array-index property names before other properties.
        .min_by_key(|key| {
            key.parse::<u32>()
                .ok()
                .filter(|index| index.to_string() == key.as_str())
                .unwrap_or(u32::MAX)
        });
    if let Some(key) = unknown_key {
        return Err(BadgeError::invalid(format!(
            "Unknown plugin view badge parameter: {key}"
        )));
    }
    let view_id = params
        .get("viewId")
        .and_then(Value::as_str)
        .filter(|id| {
            id.strip_prefix(plugin_id)
                .is_some_and(|suffix| suffix.starts_with('.'))
                && id.encode_utf16().count() <= 256
        })
        .ok_or_else(|| {
            BadgeError::invalid("Plugin view ID is invalid or belongs to another plugin")
        })?;
    let view = manifest["contributes"]["views"]
        .as_array()
        .and_then(|views| views.iter().find(|view| view["id"] == view_id))
        .ok_or_else(|| BadgeError {
            code: -32005,
            message: format!("Plugin view contribution was not found: {view_id}"),
        })?;
    if !matches!(
        view["location"].as_str(),
        Some("vault-page" | "terminal-sidebar")
    ) {
        return Err(BadgeError::invalid(format!(
            "Plugin view badges are only supported on vault-page and terminal-sidebar views: {view_id}"
        )));
    }

    let count = match params.get("count") {
        None | Some(Value::Null) => 0,
        Some(value) => {
            let number = value
                .as_f64()
                .filter(|&number| {
                    (0.0..=9_007_199_254_740_991.0).contains(&number) && number.fract() == 0.0
                })
                .ok_or_else(|| {
                    BadgeError::invalid(
                        "Plugin view badge count must be a non-negative integer or null",
                    )
                })?;
            number.min(999.0) as u16
        }
    };
    let text = trimmed_badge_string(params.get("text"), "text")?;
    if text.len() > 4 || !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        return Err(BadgeError::invalid(
            "Plugin view badge text must be at most 4 printable ASCII characters",
        ));
    }
    let dot = match params.get("dot") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| BadgeError::invalid("Plugin view badge dot must be a boolean"))?,
    };
    let tone = match params.get("tone") {
        None => "default",
        Some(value) => value
            .as_str()
            .filter(|tone| matches!(*tone, "default" | "info" | "warning" | "danger"))
            .ok_or_else(|| {
                BadgeError::invalid(
                    "Plugin view badge tone must be default, info, warning, or danger",
                )
            })?,
    };
    let tooltip = trimmed_badge_string(params.get("tooltip"), "tooltip")?;
    if tooltip.encode_utf16().count() > 160 {
        return Err(BadgeError::invalid(
            "Plugin view badge tooltip must be at most 160 characters",
        ));
    }

    let mut badge = json!({"pluginId": plugin_id, "viewId": view_id});
    if count > 0 {
        badge["count"] = json!(count);
    } else if !text.is_empty() {
        badge["text"] = json!(text);
    } else if dot {
        badge["dot"] = Value::Bool(true);
    } else {
        return Ok((view_id, None));
    }
    badge["tone"] = json!(tone);
    if !tooltip.is_empty() {
        badge["tooltip"] = json!(tooltip);
    }
    Ok((view_id, Some(badge)))
}

fn trimmed_badge_string<'a>(value: Option<&'a Value>, field: &str) -> Result<&'a str, BadgeError> {
    let value = match value {
        None | Some(Value::Null) => return Ok(""),
        Some(value) => value.as_str().ok_or_else(|| {
            BadgeError::invalid(format!(
                "Plugin view badge {field} must be a string or null"
            ))
        })?,
    };
    if value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(BadgeError::invalid(format!(
            "Plugin view badge {field} must not contain control characters"
        )));
    }
    Ok(value.trim_matches(|character| {
        matches!(
            character,
            ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "com.netcatty.hello-world-v2";
    const VAULT: &str = "com.netcatty.hello-world-v2.vault";
    const SIDEBAR: &str = "com.netcatty.hello-world-v2.sidebar";
    const TAB: &str = "com.netcatty.hello-world-v2.tab";

    fn hello() -> InstalledPlugin {
        let manifest = serde_json::from_str(include_str!(
            "../../../examples/plugins/hello-world-v2/netcatty.plugin.json"
        ))
        .unwrap();
        InstalledPlugin {
            id: ID.into(),
            enabled: true,
            active_version: "1.0.0".into(),
            source: Default::default(),
            installed_at: 0,
            updated_at: 0,
            manifest,
            archive_sha256: String::new(),
            package_relative_path: String::new(),
            runtime: Default::default(),
        }
    }

    #[test]
    fn hello_views_keep_original_badge_precedence_dedupe_and_sort() {
        let plugin = hello();
        let badges = ViewBadges::default();
        let update = json!({
            "viewId": VAULT, "count": 4200.0, "text": "NEW", "dot": true,
            "tone": "warning", "tooltip": " 近期 😀 "
        });
        assert!(
            badges
                .set_with_clock(&plugin, "one", &update, false, || 1_001)
                .unwrap()
        );
        assert!(
            !badges
                .set_with_clock(&plugin, "one", &update, false, || panic!())
                .unwrap()
        );
        assert!(badges.set_with_clock(&plugin, "one", &json!({
            "viewId": SIDEBAR, "count": 0, "text": " \u{feff} NEW ", "dot": true, "tooltip": null
        }), false, || 1_002).unwrap());
        assert_eq!(
            badges.list(false),
            json!([
                {"pluginId": ID, "viewId": SIDEBAR, "text": "NEW", "tone": "default", "updatedAt": 1_002},
                {"pluginId": ID, "viewId": VAULT, "count": 999, "tone": "warning", "tooltip": "近期 😀", "updatedAt": 1_001}
            ])
        );
        assert!(
            badges
                .set(&plugin, "one", &json!({"viewId": SIDEBAR}), false)
                .unwrap()
        );
        assert_eq!(badges.list(false).as_array().unwrap().len(), 1);
    }

    #[test]
    fn validates_scope_and_js_lengths_and_expires_by_runtime_or_lock() {
        let mut plugin = hello();
        let badges = ViewBadges::default();
        for (params, code) in [
            (json!([]), -32003),
            (json!({"viewId": "com.other.plugin.vault"}), -32003),
            (json!({"viewId": format!("{ID}.unknown")}), -32005),
            (json!({"viewId": TAB, "count": 1}), -32003),
            (
                json!({"viewId": VAULT, "count": 9_007_199_254_740_992_u64}),
                -32003,
            ),
            (json!({"viewId": VAULT, "count": 1, "text": "a\nb"}), -32003),
            (json!({"viewId": VAULT, "text": "中文"}), -32003),
            (json!({"viewId": VAULT, "dot": null}), -32003),
            (json!({"viewId": VAULT, "tone": null}), -32003),
            (json!({"viewId": VAULT, "tooltip": "😀".repeat(81)}), -32003),
        ] {
            assert_eq!(
                badges.set(&plugin, "one", &params, false).unwrap_err().code,
                code
            );
        }
        assert_eq!(
            badges
                .set(
                    &plugin,
                    "one",
                    &json!({"unexpected": true, "10": true, "2": true}),
                    false
                )
                .unwrap_err()
                .message,
            "Unknown plugin view badge parameter: 2"
        );
        let badge = json!({"viewId": VAULT, "dot": true, "tooltip": "😀".repeat(80)});
        assert!(badges.set(&plugin, "one", &badge, false).unwrap());
        assert!(badges.set(&plugin, "two", &badge, false).unwrap());
        assert!(!badges.release_runtime("one"));
        assert!(
            !badges
                .set(&plugin, "one", &json!({"viewId": VAULT}), false)
                .unwrap()
        );
        assert_eq!(badges.list(false).as_array().unwrap().len(), 1);
        assert!(badges.release_runtime("two"));
        assert!(badges.set(&plugin, "two", &badge, false).unwrap());
        assert!(badges.clear_plugin(ID));
        assert!(badges.set(&plugin, "two", &badge, false).unwrap());
        assert_eq!(badges.list(true), json!([]));
        assert_eq!(
            badges
                .set(&plugin, "two", &Value::Null, true)
                .unwrap_err()
                .code,
            -32009
        );
        assert!(badges.clear_all());
        assert_eq!(badges.list(false), json!([]));
        plugin.enabled = false;
        assert_eq!(
            badges.set(&plugin, "two", &badge, false).unwrap_err().code,
            -32009
        );
    }
}
