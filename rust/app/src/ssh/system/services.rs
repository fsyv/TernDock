use std::{collections::HashSet, sync::LazyLock};

use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use super::{MIB, Output, Target, exec, sh};

const LIST: &str = r#"
printf '%s\n' __NC_SERVICES_BEGIN__
if command -v systemctl >/dev/null 2>&1; then
  printf '%s\n' __NC_SYSTEM__
  systemctl list-units --type=service --all --no-pager --no-legend --plain 2>/dev/null || systemctl list-units --type=service --all --no-pager --no-legend 2>/dev/null || true
  printf '%s\n' __NC_USER__
  systemctl --user list-units --type=service --all --no-pager --no-legend --plain 2>/dev/null || systemctl --user list-units --type=service --all --no-pager --no-legend 2>/dev/null || true
fi
printf '%s\n' __NC_SERVICES_END__
"#;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Unit<'a> {
    name: &'a str,
    load_state: &'a str,
    active_state: &'a str,
    sub_state: &'a str,
    description: &'a str,
    scope: &'static str,
}

fn parse(stdout: &str) -> Vec<Unit<'_>> {
    static ROW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\S+)\s+(\S+)\s+(\S+)\s+(\S+)(?:\s+(.*))?$").unwrap());
    let mut scope = None;
    let mut seen = HashSet::new();
    let mut units = Vec::new();
    for line in stdout.lines().map(str::trim) {
        let section = match line {
            "__NC_SYSTEM__" => Some("system"),
            "__NC_USER__" => Some("user"),
            "__NC_SERVICES_END__" => break,
            _ => None,
        };
        if section.is_some() {
            scope = section;
            continue;
        }
        let Some(scope) = scope else { continue };
        let line = line.trim_start_matches('●').trim_start();
        let Some(parts) = ROW.captures(line) else {
            continue;
        };
        let name = parts.get(1).unwrap().as_str();
        if !name.contains('.') || !seen.insert(name) {
            continue;
        }
        let load = parts.get(2).unwrap().as_str();
        let active = parts.get(3).unwrap().as_str();
        units.push(Unit {
            name,
            load_state: match load {
                "loaded" | "not-found" | "bad-setting" | "error" | "masked" => load,
                _ => "unknown",
            },
            active_state: match active {
                "active" | "inactive" | "failed" | "activating" | "deactivating" | "reloading" => {
                    active
                }
                _ => "unknown",
            },
            sub_state: parts.get(4).unwrap().as_str(),
            description: parts.get(5).map_or("", |value| value.as_str().trim()),
            scope,
        });
    }
    units.sort_by(|a, b| {
        (b.active_state == "failed")
            .cmp(&(a.active_state == "failed"))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
    });
    units
}

pub(super) async fn list(target: &Target) -> Result<Value, String> {
    let response = target.run(sh(LIST), 20, 16 * MIB, None).await?;
    Ok(json!({ "success": true, "units": parse(&response.stdout) }))
}

fn permission_denied(result: &Output) -> bool {
    let stderr = result.stderr.to_ascii_lowercase();
    let stdout = result.stdout.to_ascii_lowercase();
    [
        "permission denied",
        "access denied",
        "authentication is required",
        "interactive authentication required",
        "not authorized",
    ]
    .iter()
    .any(|marker| stderr.contains(marker) || stdout.contains(marker))
}

pub(super) async fn action(
    target: &Target,
    unit_name: &str,
    action: &str,
    scope: Option<&str>,
) -> Result<Value, String> {
    let unit_name: String = unit_name.trim().chars().take(256).collect();
    if unit_name.is_empty()
        || !unit_name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":._@-".contains(&byte))
    {
        return Err("Missing sessionId or unitName".into());
    }
    let action = action.to_ascii_lowercase();
    if !matches!(
        action.as_str(),
        "start" | "stop" | "restart" | "enable" | "disable" | "reload"
    ) {
        return Err("Invalid action".into());
    }
    let user = scope == Some("user");
    let user_flag = if user { "--user " } else { "" };
    let command = format!(
        "systemctl {user_flag}{action} -- {}",
        exec::quote_path(&unit_name, false)
    );
    let initial = target.run(sh(&command), 30, 10 * MIB, None).await?;
    if initial.succeeded() {
        return Ok(json!({"success": true}));
    }
    if user || !permission_denied(&initial) {
        return Err(initial.error(&format!("systemctl {action} failed")));
    }
    let fallback = target
        .run(sh(&format!("sudo -n {command}")), 30, 10 * MIB, None)
        .await?;
    if fallback.succeeded() {
        return Ok(json!({"success": true}));
    }
    let result = if let Some(password) = target.sudo_password() {
        target
            .run(
                sh(&format!("sudo -S -p '' {command}")),
                30,
                10 * MIB,
                Some(&format!("{password}\n")),
            )
            .await?
    } else {
        fallback
    };
    if result.succeeded() {
        Ok(json!({"success": true}))
    } else {
        Err(result.error(&format!("sudo systemctl {action} failed")))
    }
}
