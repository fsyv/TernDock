use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use super::{SshSessions, exec};
use crate::app_lock::AppLock;
use crate::directory_completion::{Entry, Query, failure};

const LIST: &str = include_str!("directory_completion.sh");

fn parse(bytes: &[u8], limit: usize) -> Option<Vec<Entry>> {
    let mut fields = bytes.split_inclusive(|byte| *byte == 0);
    let mut entries = Vec::new();
    while entries.len() < limit {
        let Some(name) = fields.next() else { break };
        let name = String::from_utf8_lossy(name.strip_suffix(&[0])?).into_owned();
        let kind = match fields.next()? {
            b"directory\0" => "directory",
            b"file\0" => "file",
            b"symlink\0" => "symlink",
            _ => return None,
        };
        entries.push(Entry { name, kind });
    }
    Some(entries)
}

#[tauri::command]
pub async fn autocomplete_remote_dir(
    window: WebviewWindow,
    session_id: String,
    query: Query,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let sessions = window.state::<SshSessions>();
    let Some(session) = sessions.get(window.label(), &session_id) else {
        return Ok(failure(Some("Session not found")));
    };
    let Some(transport) = session.transport.get() else {
        return Ok(failure(Some("Session not found")));
    };
    if transport.single_channel {
        return Ok(failure(Some(
            "Remote SSH server does not support extra exec channels",
        )));
    }
    if !query.valid() {
        return Ok(failure(Some("Invalid directory path")));
    }
    let limit = query.limit();
    let pid = session.shell_pid.load(Ordering::Relaxed);
    let command = format!(
        "exec sh -c {} sh {} {} {} {limit} {pid}",
        exec::quote_path(LIST, false),
        exec::quote_path(&query.path, false),
        exec::quote_path(&query.prefix(), false),
        u8::from(query.folders_only),
    );
    let mut stopping = session.stop.subscribe();
    let result = exec::collect_bounded(
        transport,
        command,
        Duration::from_secs(3),
        1024 * 1024,
        async {
            let _ = stopping.wait_for(|value| *value).await;
        },
    )
    .await;
    window.state::<AppLock>().require_unlocked()?;
    if !sessions
        .get(window.label(), &session_id)
        .is_some_and(|current| Arc::ptr_eq(&current, &session))
    {
        return Ok(failure(Some("Session closed")));
    }
    Ok(match result {
        Ok(Some(result)) => match parse(&result.stdout, limit) {
            Some(entries) => json!({"success": true, "entries": entries}),
            None => failure(Some("Invalid directory listing response")),
        },
        Ok(None) => failure(Some("Session closed")),
        Err(error) => failure(Some(&error)),
    })
}
