use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use super::{SshSessions, exec};

// The original login shell can be fish or zsh. Run the existing history probe
// in POSIX sh, passing only bounded numeric arguments.
const PROBE: &str = r#"
SH="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f7)"; [ -n "$SH" ] || SH="$SHELL"
FISH="${XDG_DATA_HOME:-$HOME/.local/share}/fish/fish_history"; [ -f "$FISH" ] || FISH="$HOME/.config/fish/fish_history"
case "$SH" in
  *zsh) printf '%s\n' '__NC_SHELL__zsh' '__NC_ZSH__'; tail -n "$1" "${HISTFILE:-$HOME/.zsh_history}" 2>/dev/null || true ;;
  *bash) printf '%s\n' '__NC_SHELL__bash' '__NC_BASH__'; tail -n "$1" "${HISTFILE:-$HOME/.bash_history}" 2>/dev/null || true ;;
  *fish) printf '%s\n' '__NC_SHELL__fish' '__NC_FISH__'; tail -n "$2" "$FISH" 2>/dev/null || true ;;
  *) printf '%s\n' '__NC_SHELL__unknown' '__NC_BASH__'; tail -n "$1" "$HOME/.bash_history" 2>/dev/null || true;
     printf '%s\n' '__NC_ZSH__'; tail -n "$1" "$HOME/.zsh_history" 2>/dev/null || true;
     printf '%s\n' '__NC_FISH__'; tail -n "$2" "$FISH" 2>/dev/null || true ;;
esac"#;

#[tauri::command]
pub async fn read_remote_history(
    window: WebviewWindow,
    session_id: String,
    limit: Option<f64>,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let failure = |message: &str| json!({"success": false, "error": message});
    let sessions = window.state::<SshSessions>();
    let Some(session) = sessions.get(window.label(), &session_id) else {
        return Ok(failure("Session not found"));
    };
    let Some(transport) = session.transport.get() else {
        return Ok(if session.start_command == "start_mosh" {
            json!({"success": false, "pending": true, "error": "Mosh handshake in progress"})
        } else {
            failure("Session not found or not connected")
        });
    };
    if transport.single_channel {
        return Ok(failure(
            "Remote SSH server does not support extra exec channels",
        ));
    }
    let limit = limit
        .filter(|limit| *limit > 0.0 && *limit <= 10_000.0)
        .map_or(1000, |limit| limit as u32);
    let command = format!(
        "exec sh -c {} sh {limit} {}",
        exec::quote_path(PROBE, false),
        limit * 3
    );
    let mut stopping = session.stop.subscribe();
    let result = exec::collect_bounded(
        transport,
        command,
        Duration::from_secs(8),
        10 * 1024 * 1024,
        async {
            let _ = stopping.wait_for(|value| *value).await;
        },
    )
    .await;
    if window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
        .is_err()
        || !sessions
            .get(window.label(), &session_id)
            .is_some_and(|current| Arc::ptr_eq(&current, &session))
    {
        return Ok(failure("Session closed"));
    }
    Ok(match result {
        Ok(Some(output)) => parse(&String::from_utf8_lossy(&output.stdout)),
        Ok(None) => failure("Session closed"),
        Err(error) => failure(&error),
    })
}

fn parse(output: &str) -> Value {
    const MARKERS: [&str; 3] = ["__NC_BASH__", "__NC_ZSH__", "__NC_FISH__"];
    let shell = output
        .split_once("__NC_SHELL__")
        .and_then(|(_, tail)| tail.lines().next())
        .map(str::trim)
        .filter(|shell| !shell.is_empty())
        .unwrap_or("unknown");
    let section = |marker: &str| {
        let Some((_, tail)) = output.split_once(marker) else {
            return "";
        };
        let end = MARKERS
            .iter()
            .filter_map(|marker| tail.find(marker))
            .min()
            .unwrap_or(tail.len());
        let text = &tail[..end];
        let text = text
            .strip_prefix("\r\n")
            .or_else(|| text.strip_prefix('\n'))
            .unwrap_or(text);
        let trailing = text.trim_end();
        if text[trailing.len()..].contains('\n') {
            let after_last_line = &text[trailing.len()..];
            let index = after_last_line.find('\n').unwrap() + trailing.len();
            text[..index].strip_suffix('\r').unwrap_or(&text[..index])
        } else {
            text
        }
    };
    json!({"success": true, "shell": shell, "bash": section(MARKERS[0]), "zsh": section(MARKERS[1]), "fish": section(MARKERS[2])})
}
