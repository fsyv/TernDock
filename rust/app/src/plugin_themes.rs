mod contrast;

use std::sync::OnceLock;

use serde_json::{Value, json};

use crate::plugins::{package, store::PackageStore};

struct Contract {
    palette: jsonschema::Validator,
    selection: jsonschema::Validator,
    apply: jsonschema::Validator,
    max_entries: usize,
    max_bytes: usize,
}

fn contract() -> Result<&'static Contract, String> {
    static CONTRACT: OnceLock<Result<Contract, String>> = OnceLock::new();
    CONTRACT
        .get_or_init(|| {
            let schema = package::contract_schema()?;
            let limits = &schema["$defs"]["ThemePackLimits"]["const"];
            let limit = |name| {
                limits[name]
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
                    .ok_or_else(|| "Plugin theme limits are invalid".to_owned())
            };
            let build = |definition| {
                let mut schema = schema.clone();
                schema["$ref"] = json!(format!("#/$defs/{definition}"));
                jsonschema::draft202012::options()
                    .offline()
                    .should_validate_formats(true)
                    .build(&schema)
                    .map_err(|error| error.to_string())
            };
            Ok(Contract {
                palette: build("ThemePackPalette")?,
                selection: build("ThemePackSelection")?,
                apply: build("ThemePackApplyRequest")?,
                max_entries: limit("catalogEntries")?,
                max_bytes: limit("jsonBytes")?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn catalog(store: &PackageStore) -> Result<Value, String> {
    let contract = contract()?;
    for _ in 0..2 {
        let (generation, selection, plugins) = store.theme_snapshot()?;
        let mut entries = Vec::new();
        let mut diagnostics = Vec::new();
        for plugin in plugins {
            let Some(themes) = plugin.manifest["contributes"]["themes"].as_array() else {
                continue;
            };
            let mut archive = None;
            for theme in themes {
                if entries.len() >= contract.max_entries {
                    if diagnostics.len() < 256 {
                        diagnostics.push(json!({"pluginId": plugin.id, "code": "capacity"}));
                    }
                    break;
                }
                let reference = json!({"pluginId": plugin.id, "themeId": theme["id"], "version": plugin.active_version,
                    "digest": plugin.archive_sha256, "variant": theme["variant"]});
                let package = archive.get_or_insert_with(|| store.open_active(&plugin.id));
                let palette = package.as_ref().map_err(Clone::clone).and_then(|package| {
                    if package.inspection.archive_sha256 != plugin.archive_sha256
                        || package.inspection.manifest["version"] != plugin.active_version
                    {
                        return Err("Theme package changed".into());
                    }
                    let path = theme["entry"]
                        .as_str()
                        .filter(|path| path.ends_with(".json"))
                        .ok_or("Invalid palette path")?;
                    let bytes = package.read_file(path, contract.max_bytes)?;
                    parse_palette(&bytes, &theme["variant"], contract)
                });
                match palette {
                    Ok(palette) => entries.push(json!({"ref": reference,
                        "label": label(&theme["label"]), "pluginName": plugin.manifest["name"],
                        "dataOnly": plugin.manifest["main"]["data"] == "theme", "palette": palette})),
                    Err(_) if diagnostics.len() < 256 => diagnostics.push(json!({"pluginId": plugin.id, "themeId": theme["id"], "code": "invalid"})),
                    Err(_) => {}
                }
            }
        }
        if store.generation()? == generation {
            if !contract.selection.is_valid(&selection) {
                return Err("Invalid saved theme selection".into());
            }
            return Ok(
                json!({"selection": selection, "entries": entries, "diagnostics": diagnostics}),
            );
        }
    }
    Err("Theme packages changed; refresh again".into())
}

pub(crate) fn apply(store: &PackageStore, request: &Value) -> Result<Value, String> {
    if !contract()?.apply.is_valid(request) {
        return Err("Invalid theme selection request".into());
    }
    let expected = request["expectedRevision"]
        .as_f64()
        .ok_or("Invalid theme selection request")? as u64;
    let mode = request["mode"]
        .as_str()
        .ok_or("Invalid theme selection request")?;
    let choice = &request["choice"];
    let active = catalog(store)?;
    if active["selection"]["revision"].as_u64() != Some(expected) {
        return Err("Theme selection changed; refresh before applying".into());
    }
    if !choice.is_null()
        && !active["entries"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["ref"] == choice["ref"] && entry["palette"]["base"] == mode)
        })
    {
        return Err("Theme is no longer available".into());
    }
    store.commit_theme(expected, mode, choice)?;
    catalog(store)
}

fn parse_palette(bytes: &[u8], variant: &Value, contract: &Contract) -> Result<Value, String> {
    if bytes.len() > contract.max_bytes {
        return Err("Invalid theme size".into());
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let palette: Value = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if !contract.palette.is_valid(&palette) || palette["base"] != *variant {
        return Err("Invalid theme palette".into());
    }
    contrast::validate(&palette)?;
    Ok(palette)
}

fn label(value: &Value) -> &str {
    value
        .as_str()
        .or_else(|| value["en"].as_str())
        .or_else(|| value["default"].as_str())
        .or_else(|| value.as_object()?.values().next()?.as_str())
        .unwrap_or_default()
}
