mod settings;

pub(crate) use settings::validate_setting_value;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use node_semver::{Range, Version};
use serde::Serialize;
use serde_json::Value;

const SCHEMA: &str =
    include_str!("../../../../../packages/plugin-contract/schema/plugin-contract.schema.json");
pub(crate) const API_VERSION: &str = "0.1.0-internal.1";
const LEGACY_API_VERSION: &str = "0.1.0-internal";

pub(crate) fn contract_schema() -> Result<Value, String> {
    serde_json::from_str(SCHEMA).map_err(|error| error.to_string())
}

struct Contract {
    validator: jsonschema::Validator,
    max_depth: usize,
    max_nodes: usize,
    resource_permissions: HashSet<String>,
}

fn contract() -> Result<&'static Contract, String> {
    static CONTRACT: OnceLock<Result<Contract, String>> = OnceLock::new();
    CONTRACT
        .get_or_init(|| {
            let schema = contract_schema()?;
            let defs = &schema["$defs"];
            let limits = &defs["JsonValueLimits"]["const"];
            let limit = |key| {
                limits[key]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .map(|n| n as usize)
                    .ok_or_else(|| "Plugin contract JSON value limits are invalid".to_owned())
            };
            let resource_permissions = strings(&defs["ResourceScopedPermission"]["enum"])
                .map(str::to_owned)
                .collect();
            let validator = jsonschema::draft202012::options()
                .offline()
                .should_validate_formats(true)
                .build(&schema)
                .map_err(|error| error.to_string())?;
            Ok(Contract {
                validator,
                max_depth: limit("maxDepth")?,
                max_nodes: limit("maxNodes")?,
                resource_permissions,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn validate_shape(value: &Value) -> Result<(), String> {
    let contract = contract()?;
    validate_structure(value, contract)?;
    contract
        .validator
        .validate(value)
        .map_err(|error| format!("{} {error}", error.instance_path()))
}

pub(super) fn parse(contents: &[u8]) -> Result<Value, String> {
    let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(contents);
    let value = serde_json::from_slice(contents)
        .map_err(|error| format!("Plugin manifest is not valid UTF-8 JSON: {error}"))?;
    let contract = contract()?;
    validate_structure(&value, contract)?;
    for declaration in items(&value["permissions"]["required"]) {
        let permission = permission(declaration);
        if contract.resource_permissions.contains(permission) {
            if declaration.is_string() {
                return Err(format!(
                    "Plugin manifest is invalid:\n- Required permission {permission} must declare explicit resources"
                ));
            }
            if strings(&declaration["resources"]).any(|resource| resource == "*") {
                return Err(format!(
                    "Plugin manifest is invalid:\n- Required permission {permission} must not use the wildcard resource"
                ));
            }
        }
    }
    if let Err(error) = contract.validator.validate(&value) {
        return Err(format!(
            "Plugin manifest is invalid:\n- {} {error}",
            error.instance_path()
        ));
    }
    validate_semantics(&value)
        .map_err(|error| format!("Plugin manifest is invalid:\n- {error}"))?;
    Ok(value)
}

fn validate_structure(value: &Value, contract: &Contract) -> Result<(), String> {
    let mut stack = vec![(value, 0)];
    let mut count = 0;
    while let Some((value, depth)) = stack.pop() {
        if depth > contract.max_depth {
            return Err(format!(
                "JSON values must not exceed {} levels of nesting",
                contract.max_depth
            ));
        }
        count += 1;
        if count > contract.max_nodes {
            return Err(format!(
                "JSON values must not contain more than {} nodes",
                contract.max_nodes
            ));
        }
        match value {
            Value::Array(items) => stack.extend(items.iter().map(|v| (v, depth + 1))),
            Value::Object(items) => stack.extend(items.values().map(|v| (v, depth + 1))),
            _ => {}
        }
    }
    Ok(())
}

fn validate_semantics(manifest: &Value) -> Result<(), String> {
    let contributions = &manifest["contributes"];
    let groups = [
        ("settings", &contributions["settings"]),
        ("commands", &contributions["commands"]),
        ("views", &contributions["views"]),
        ("themes", &contributions["themes"]),
        ("providers", &contributions["providers"]),
        ("companionExecutables", &manifest["companionExecutables"]),
    ];
    let prefix = format!("{}.", text(&manifest["id"]));
    let mut ids = HashMap::new();
    for (group, values) in groups {
        for value in items(values) {
            let id = text(&value["id"]);
            if let Some(previous) = ids.insert(id, group) {
                return Err(format!(
                    "Duplicate contribution id across {previous} and {group}: {id}"
                ));
            }
            if !id.starts_with(&prefix) {
                return Err(format!(
                    "{group} id must start with the owning plugin id '{prefix}': {id}"
                ));
            }
        }
    }
    if Version::parse(text(&manifest["version"])).is_err() {
        return Err(format!(
            "Invalid plugin semantic version: {}",
            manifest["version"]
        ));
    }
    for (engine, range) in manifest["engines"].as_object().unwrap() {
        if Range::parse(text(range)).is_err() {
            return Err(format!(
                "Invalid {engine} engine semver range: {}",
                text(range)
            ));
        }
    }
    let required = read_permissions(manifest, "required")?;
    let optional = read_permissions(manifest, "optional")?;
    if let Some(name) = optional.intersection(&required).next() {
        return Err(format!(
            "Permission cannot be both required and optional: {name}"
        ));
    }
    let permissions: HashSet<_> = required.union(&optional).copied().collect();
    validate_features(manifest, &permissions, &optional)?;
    validate_permissions(manifest, &permissions)?;
    let mut companion_paths = HashSet::new();
    for companion in items(&manifest["companionExecutables"]) {
        let mut platforms = HashSet::new();
        for variant in items(&companion["variants"]) {
            let path = text(&variant["path"]);
            if !companion_paths.insert(path) {
                return Err(format!("Duplicate companion executable path: {path}"));
            }
            if let Some(platform) = strings(&variant["platforms"]).find(|p| !platforms.insert(*p)) {
                return Err(format!(
                    "Duplicate companion platform for {}: {platform}",
                    text(&companion["id"])
                ));
            }
        }
    }
    for menu in items(&contributions["menus"]) {
        for command in ["command", "alt"]
            .into_iter()
            .filter_map(|field| menu[field].as_str())
        {
            if ids.get(command) != Some(&"commands") {
                return Err(format!("Menu references an undeclared command: {command}"));
            }
        }
    }
    for keybinding in items(&contributions["keybindings"]) {
        let command = text(&keybinding["command"]);
        if ids.get(command) != Some(&"commands") {
            return Err(format!(
                "Keybinding references an undeclared command: {command}"
            ));
        }
    }
    for event in strings(&manifest["activationEvents"]) {
        for (prefix, kind) in [
            ("onCommand:", "commands"),
            ("onView:", "views"),
            ("onProvider:", "providers"),
        ] {
            if let Some(id) = event.strip_prefix(prefix)
                && ids.get(id) != Some(&kind)
            {
                return Err(format!(
                    "Activation event references an undeclared contribution: {id}"
                ));
            }
        }
    }
    for setting in items(&contributions["settings"]) {
        settings::validate_setting(setting).map_err(|error| {
            format!(
                "{} setting {error}: {}",
                text(&setting["control"]),
                text(&setting["id"])
            )
        })?;
    }
    Ok(())
}

fn read_permissions<'a>(manifest: &'a Value, set: &str) -> Result<HashSet<&'a str>, String> {
    let mut result = HashSet::new();
    for declaration in items(&manifest["permissions"][set]) {
        let name = permission(declaration);
        if !result.insert(name) {
            return Err(format!("Duplicate {set} permission: {name}"));
        }
        let limit = match name {
            "filesystem.read" | "filesystem.write" => 8_192,
            "companion.execute" => 192,
            _ => 2_048,
        };
        if strings(&declaration["resources"])
            .any(|resource| resource.encode_utf16().count() > limit)
        {
            return Err(format!(
                "Permission resource for {name} exceeds {limit} characters"
            ));
        }
    }
    Ok(result)
}

fn validate_features(
    manifest: &Value,
    permissions: &HashSet<&str>,
    optional: &HashSet<&str>,
) -> Result<(), String> {
    let required_features: HashSet<_> = strings(&manifest["features"]["required"]).collect();
    let optional_features: HashSet<_> = strings(&manifest["features"]["optional"]).collect();
    let contributions = &manifest["contributes"];
    let views = &contributions["views"];
    let needs = [
        (
            permissions.contains("network.stream"),
            "network.byte-streams",
        ),
        (permissions.contains("ai.invoke"), "ai.model-invocation"),
        (
            permissions.contains("context.selected.list")
                || permissions.contains("context.selected.read"),
            "context.selected-read",
        ),
        (
            manifest["main"]["data"].is_string()
                || items(&contributions["themes"]).next().is_some(),
            "appearance.theme-packs",
        ),
        (
            items(views).any(|v| v["location"] == "terminal-sidebar"),
            "views.terminal-sidebar",
        ),
        (
            items(views).any(|v| v["location"] == "vault-page"),
            "views.vault-pages",
        ),
        (
            items(&contributions["commands"]).any(|v| v["interactive"] == true),
            "commands.interactive",
        ),
        (!manifest["icon"].is_null(), "metadata.brand-icon"),
    ];
    for (uses_feature, feature) in needs {
        if uses_feature && !required_features.contains(feature) {
            return Err(format!("Plugin requires feature {feature}"));
        }
    }
    for (permission, feature) in [
        ("terminal.selection.read", "terminal.selection-sharing"),
        ("terminal.input.propose", "terminal.input-drafts"),
    ] {
        if optional.contains(permission)
            && !required_features.contains(feature)
            && !optional_features.contains(feature)
        {
            return Err(format!("{permission} requires {feature}"));
        }
    }
    if let Some(feature) = required_features.intersection(&optional_features).next() {
        return Err(format!(
            "Feature cannot be both required and optional: {feature}"
        ));
    }
    if items(&contributions["themes"]).any(|theme| !text(&theme["entry"]).ends_with(".json")) {
        return Err("Theme palette entry must be JSON".into());
    }
    if !manifest["icon"].is_null() {
        let api = text(&manifest["engines"]["api"]);
        if !satisfies(API_VERSION, api) || satisfies(LEGACY_API_VERSION, api) {
            return Err(
                "Brand icons require API >=0.1.0-internal.1 excluding the legacy revision".into(),
            );
        }
        if icon_paths(&manifest["icon"])
            .any(|path| !path.ends_with(".png") && !path.ends_with(".webp"))
        {
            return Err("Brand icons require PNG or WebP paths".into());
        }
    }
    Ok(())
}

fn validate_permissions(manifest: &Value, permissions: &HashSet<&str>) -> Result<(), String> {
    let contributions = &manifest["contributes"];
    for (group, required) in [
        ("settings", "settings.read"),
        ("commands", "commands"),
        ("menus", "menus"),
        ("views", "views"),
    ] {
        if items(&contributions[group]).next().is_some() && !permissions.contains(required) {
            return Err(format!(
                "{group} contributions require declared permission: {required}"
            ));
        }
    }
    let node_entry = manifest["main"]["node"].is_string();
    if node_entry && !permissions.contains("runtime.advanced") {
        return Err(
            "Node utility entrypoints require declared permission: runtime.advanced".into(),
        );
    }
    for companion in items(&manifest["companionExecutables"]) {
        if !node_entry
            || !permissions.contains("companion.execute")
            || !permissions.contains("runtime.advanced")
        {
            return Err("Companion executables require a Node entrypoint and declared companion.execute and runtime.advanced permissions".into());
        }
        if let Some(missing) =
            strings(&companion["permissions"]).find(|permission| !permissions.contains(permission))
        {
            return Err(format!(
                "Companion executable {} requires declared permission: {missing}",
                text(&companion["id"])
            ));
        }
    }
    for provider in items(&contributions["providers"]) {
        let id = text(&provider["id"]);
        let kind = text(&provider["kind"]);
        let required: &[&str] = match kind {
            "terminal.completion" => &["provider.terminal", "terminal.complete"],
            "terminal.decoration"
            | "terminal.link"
            | "terminal.hover"
            | "terminal.matcher"
            | "terminal.prompt" => &["provider.terminal", "terminal.output", "terminal.decorate"],
            "terminal.semantic" => &["provider.terminal", "terminal.input", "terminal.decorate"],
            "terminal.background" | "terminal.theme" => &["provider.terminal", "terminal.decorate"],
            "terminal.interceptor.input" => &[
                "provider.terminal",
                "terminal.intercept.input",
                "runtime.advanced",
            ],
            "terminal.interceptor.output" => &[
                "provider.terminal",
                "terminal.intercept.output",
                "runtime.advanced",
            ],
            "connection" => &["provider.connection"],
            "authentication" => &["provider.authentication"],
            "sync" => &["provider.sync"],
            "importer" => &["provider.importer"],
            _ => &["provider.terminal"],
        };
        if let Some(missing) = required
            .iter()
            .copied()
            .find(|permission| !permissions.contains(permission))
        {
            return Err(format!(
                "Provider {id} requires declared permission: {missing}"
            ));
        }
        if kind.starts_with("terminal.interceptor.") && !node_entry {
            return Err(format!("Provider {id} requires a Node utility entrypoint"));
        }
        if let Some(schema) = provider.get("configurationSchema") {
            settings::validate_restricted(schema, None)
                .map_err(|error| format!("Provider {id} configurationSchema {error}"))?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Compatibility {
    pub compatible: bool,
    pub api_version: &'static str,
    pub enabled_features: Vec<String>,
    pub missing_required_features: Vec<String>,
    pub errors: Vec<String>,
}

pub(crate) fn check_compatibility(
    manifest: &Value,
    netcatty_version: &str,
    supported_features: &[String],
) -> Compatibility {
    let engines = &manifest["engines"];
    let api_range = text(&engines["api"]);
    let api_version = if manifest["icon"].is_null()
        && !satisfies(API_VERSION, api_range)
        && satisfies(LEGACY_API_VERSION, api_range)
    {
        LEGACY_API_VERSION
    } else {
        API_VERSION
    };
    let mut errors = Vec::new();
    for (label, version, range) in [
        ("Netcatty", netcatty_version, text(&engines["netcatty"])),
        ("plugin API", api_version, api_range),
    ] {
        if Version::parse(version).is_err() {
            errors.push(format!(
                "Host {label} version is not valid semver: {version}"
            ));
        } else if Range::parse(range).is_err() {
            errors.push(format!("Plugin {label} range is not valid semver: {range}"));
        } else if !satisfies(version, range) {
            errors.push(format!(
                "Host {label} version {version} does not satisfy {range}"
            ));
        }
    }
    let supported: HashSet<_> = supported_features.iter().map(String::as_str).collect();
    let features = &manifest["features"];
    let missing_required_features: Vec<_> = strings(&features["required"])
        .filter(|v| !supported.contains(v))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let enabled_features = strings(&features["required"])
        .chain(strings(&features["optional"]))
        .filter(|v| supported.contains(v))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !missing_required_features.is_empty() {
        errors.push(format!(
            "Missing required features: {}",
            missing_required_features.join(", ")
        ));
    }
    Compatibility {
        compatible: errors.is_empty(),
        api_version,
        enabled_features,
        missing_required_features,
        errors,
    }
}

fn satisfies(version: &str, range: &str) -> bool {
    Version::parse(version)
        .ok()
        .zip(Range::parse(range).ok())
        .is_some_and(|(version, range)| version.satisfies(&range))
}

pub(crate) fn runtime_kind(manifest: &Value) -> Result<&'static str, String> {
    let main = &manifest["main"];
    let permissions = &manifest["permissions"];
    let contributions = &manifest["contributes"];
    let no_companions = items(&manifest["companionExecutables"]).next().is_none();
    if let Some(native) = main.get("native") {
        let target = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("windows", "x86_64") => "windows-x86_64",
            ("macos", "x86_64") => "macos-x86_64",
            ("macos", "aarch64") => "macos-aarch64",
            _ => return Err("当前系统不支持此桌面扩展".into()),
        };
        let host = native["kind"] == "host";
        if native["platform"] != target {
            return Err(format!("当前系统需要 {target} 版本的扩展"));
        }
        if main.as_object().is_none_or(|v| v.len() != 1)
            || (!host && native["kind"] != "desktop")
            || native["api"] != 2
            || strings(&native["capabilities"]).any(|f| f == "standby") != (host && cfg!(windows))
            || (host && strings(&native["capabilities"]).any(|f| f == "wake"))
            || !no_companions
            || !permissions.is_null()
            || !contributions.is_null()
            || items(&manifest["activationEvents"]).next().is_some()
            || !strings(&manifest["features"]["required"]).any(|f| f == "desktop.native")
            || !strings(&native["capabilities"]).any(|f| f == "lan")
        {
            return Err("Invalid native desktop extension declaration".into());
        }
        return Ok("native");
    }
    if main["data"] == "theme"
        && main.as_object().is_some_and(|main| main.len() == 1)
        && contributions
            .as_object()
            .is_some_and(|items| items.len() == 1)
        && items(&contributions["themes"]).next().is_some()
        && permissions.as_object().is_none_or(|p| p.is_empty())
        && items(&manifest["activationEvents"]).next().is_none()
        && no_companions
        && strings(&manifest["features"]["required"]).any(|f| f == "appearance.theme-packs")
    {
        return Ok("data");
    }
    let advanced = items(&permissions["required"])
        .chain(items(&permissions["optional"]))
        .map(permission)
        .any(|p| {
            matches!(
                p,
                "runtime.advanced"
                    | "companion.execute"
                    | "terminal.intercept.input"
                    | "terminal.intercept.output"
            )
        });
    let interceptor = items(&contributions["providers"])
        .any(|v| text(&v["kind"]).starts_with("terminal.interceptor."));
    if main["browser"].is_string()
        && main["node"].is_null()
        && main["data"].is_null()
        && no_companions
        && !advanced
        && !interceptor
    {
        return Ok("browser");
    }
    Err("This package requires advanced developer mode; normal plugin management accepts browser-only packages".into())
}

pub(super) fn icon_paths(icon: &Value) -> impl Iterator<Item = &str> {
    ["light", "dark"].into_iter().filter_map(|key| {
        (icon["kind"] == "package")
            .then(|| icon[key].as_str())
            .flatten()
    })
}

pub(super) fn resource_paths(manifest: &Value) -> Vec<&str> {
    let contributions = &manifest["contributes"];
    let mut result: Vec<_> = icon_paths(&manifest["icon"]).collect();
    for key in ["browser", "node"] {
        result.extend(manifest["main"][key].as_str());
    }
    result.extend(items(&contributions["themes"]).filter_map(|theme| theme["entry"].as_str()));
    for key in ["commands", "menus", "views"] {
        result.extend(items(&contributions[key]).flat_map(|value| icon_paths(&value["icon"])));
    }
    result
}

pub(super) fn companions(manifest: &Value) -> BTreeMap<&str, &str> {
    items(&manifest["companionExecutables"])
        .flat_map(|companion| items(&companion["variants"]))
        .map(|variant| (text(&variant["path"]), text(&variant["sha256"])))
        .collect()
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn strings(v: &Value) -> impl Iterator<Item = &str> {
    items(v).filter_map(Value::as_str)
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn permission(v: &Value) -> &str {
    v.as_str().unwrap_or_else(|| text(&v["permission"]))
}

#[cfg(all(test, any(target_os = "macos", all(windows, target_arch = "x86_64"))))]
mod host_platform_tests {
    use super::runtime_kind;
    use serde_json::json;

    #[test]
    fn host_has_a_platform_specific_service_contract() {
        let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        let mut package = json!({
            "features": {"required":["desktop.native"]},
            "main":{"native":{"platform":platform,"api":2,"kind":"host","capabilities":["lan","input"]}}
        });
        let capabilities = &["lan", "input", "standby"];
        assert_eq!(runtime_kind(&package).is_ok(), cfg!(target_os = "macos"));
        package["main"]["native"]["capabilities"] = json!(capabilities);
        assert_eq!(runtime_kind(&package).is_ok(), cfg!(windows));
        package["main"]["native"]["kind"] = json!("desktop");
        assert!(runtime_kind(&package).is_err());
        package["main"]["native"]["capabilities"] = json!(["lan"]);
        assert_eq!(runtime_kind(&package).unwrap(), "native");
        package["main"]["native"]["platform"] = json!("other-platform");
        assert!(runtime_kind(&package).is_err());
    }
}
