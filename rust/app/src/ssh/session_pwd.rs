use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use super::{SshSessions, exec};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    allow_home_fallback: Option<bool>,
    allow_login_shell_fallback: Option<bool>,
    timeout_ms: Option<f64>,
}

fn failure(error: impl Into<String>) -> Value {
    json!({"success": false, "error": error.into()})
}

#[tauri::command]
pub async fn session_pwd(
    window: WebviewWindow,
    session_id: String,
    options: Option<Options>,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    #[cfg(any(windows, target_os = "macos"))]
    if window
        .state::<crate::terminal::Terminals>()
        .contains(window.label(), &session_id)
    {
        return crate::terminal::local_session_pwd(window, session_id).await;
    }
    let sessions = window.state::<SshSessions>();
    let Some(session) = sessions.get(window.label(), &session_id) else {
        return Ok(failure("Session not found or not connected"));
    };
    if matches!(session.start_command, "start_mosh" | "start_et") {
        return Ok(failure("Session not found or not connected"));
    }
    let Some(transport) = session.transport.get() else {
        return Ok(failure("Session not found or not connected"));
    };
    if transport.single_channel {
        return Ok(failure(
            "Remote SSH server does not support extra exec channels",
        ));
    }
    let _probe = session.cwd_probe.lock().await;
    let pid = session.shell_pid.load(Ordering::Relaxed);
    let shared = sessions
        .sessions
        .lock()
        .map_err(super::message)?
        .values()
        .filter(|candidate| {
            candidate
                .transport
                .get()
                .is_some_and(|candidate| Arc::ptr_eq(transport, candidate))
        })
        .take(2)
        .count()
        > 1;
    if shared && pid == 0 {
        return Ok(failure(
            "Current directory is ambiguous across shared terminal channels",
        ));
    }
    let options = options.unwrap_or_default();
    let timeout = Duration::from_millis(
        options
            .timeout_ms
            .filter(|value| value.is_finite())
            .map_or(5000, |value| value.clamp(100.0, 5000.0) as u64),
    );
    let home = options.allow_home_fallback.unwrap_or(true);
    let login = options.allow_login_shell_fallback.unwrap_or(home);
    let pid_arg = if pid == 0 {
        String::new()
    } else {
        pid.to_string()
    };
    let script = include_str!("session_pwd.sh");
    let probe = format!(
        "sh -c {} sh '{}' {} {}",
        exec::quote_path(script, false),
        pid_arg,
        u8::from(home),
        u8::from(login)
    );
    let command = format!(
        "exec sh -c {}",
        exec::quote_path(&watchdog(&probe, timeout), false)
    );
    let mut stopped = session.stop.subscribe();
    let result = exec::collect_bounded(transport, command, timeout, 256 * 1024, async {
        let _ = stopped.wait_for(|stopping| *stopping).await;
    })
    .await;
    if window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
        .is_err()
        || !sessions
            .get(window.label(), &session_id)
            .is_some_and(|current| Arc::ptr_eq(&session, &current))
    {
        return Ok(failure("Session changed during cwd probe"));
    }
    let output = match result {
        Ok(Some(output)) => output,
        Ok(None) => return Ok(failure("Session changed during cwd probe")),
        Err(_) => return Ok(failure("Could not determine cwd")),
    };
    if let Some(pid) = String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| {
            line.strip_prefix("NETCATTY_LOGIN_PID=")?
                .parse::<u32>()
                .ok()
        })
    {
        session.shell_pid.store(pid, Ordering::Relaxed);
    }
    let output = String::from_utf8_lossy(&output.stdout);
    let path = output
        .strip_suffix("\r\n")
        .or_else(|| output.strip_suffix('\n'))
        .unwrap_or(&output);
    let path = if let Some(encoded) = path.strip_prefix("NETCATTY_LSOF_CWD=") {
        decode_lsof(encoded)
    } else {
        Some(path.to_owned())
    };
    Ok(match path.filter(|path| path.starts_with('/')) {
        Some(path) => json!({"success": true, "cwd": path}),
        None => failure("Could not determine cwd"),
    })
}

fn watchdog(probe: &str, duration: Duration) -> String {
    let seconds = duration.as_millis().div_ceil(1000);
    let descendants = r#"{ pp[$1+0]=$2+0 } END { for (p in pp) { q=p+0; d=0; while (q>0 && d<4096) { if (q==root) { printf "%s ", p+0; break } if (q==self) break; q=pp[q]+0; d++ } } }"#;
    format!(
        r#"export NC_SSHD_PPID=$PPID
( sleep {seconds} && nc_self=$(exec sh -c 'echo $PPID' 2>/dev/null) && nc_tree=$(ps -e -o pid= -o ppid= 2>/dev/null | awk -v root="$$" -v self="$nc_self" '{descendants}') && kill -9 $nc_tree "$$" 2>/dev/null ) </dev/null >/dev/null 2>&1 & nc_watchdog_pid=$!
{probe}
nc_status=$?
nc_kids=$(ps -e -o pid= -o ppid= 2>/dev/null | awk -v root="$nc_watchdog_pid" -v self="-1" '{descendants}')
kill -9 $nc_kids "$nc_watchdog_pid" 2>/dev/null
exit $nc_status"#
    )
}

fn decode_lsof(input: &str) -> Option<String> {
    if input
        .as_bytes()
        .windows(2)
        .any(|pair| pair[0] == b'^' && matches!(pair[1], b'?'..=b'_'))
    {
        return None;
    }
    let mut bytes = Vec::new();
    let mut remaining = input.bytes().peekable();
    while let Some(byte) = remaining.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        bytes.push(match remaining.next()? {
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'\\' => b'\\',
            b'x' => {
                (remaining.next()? as char).to_digit(16)? as u8 * 16
                    + (remaining.next()? as char).to_digit(16)? as u8
            }
            first @ b'0'..=b'7' => {
                let mut octal = first - b'0';
                for _ in 0..2 {
                    let Some(next) = remaining.next_if(|byte| matches!(byte, b'0'..=b'7')) else {
                        break;
                    };
                    octal = octal.wrapping_mul(8).wrapping_add(next - b'0');
                }
                octal
            }
            _ => return None,
        });
    }
    String::from_utf8(bytes).ok()
}
