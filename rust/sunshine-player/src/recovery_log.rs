//! A short, local connection timeline. Only static codes cross the boundary:
//! never persist server strings, addresses, keys, input, paths or images.
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: u64 = 128 * 1024;

pub(super) fn record(code: &'static str) {
    if cfg!(test) {
        return;
    }
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::PathBuf::from(base)
        .join("app.terndock.desktop")
        .join("sunshine");
    if !dir.is_dir() {
        return;
    }
    let log = dir.join("recovery.log");
    if let Ok(meta) = log.symlink_metadata() {
        if !meta.is_file() {
            return;
        }
        if meta.len() >= LIMIT && fs::rename(&log, dir.join("recovery.previous.log")).is_err() {
            return;
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log) {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let _ = writeln!(file, "{ms} {} {code}", std::process::id());
    }
}

fn category(message: &str) -> &'static str {
    if message.contains("503") {
        "host-unavailable-503"
    } else if message.contains("主机已中断串流") {
        "stream-terminated"
    } else if message.contains("未收到视频帧") || message.contains("首帧") {
        "frame-timeout"
    } else if message.contains("超时") {
        "timeout"
    } else if message.contains("请求主机失败") {
        "host-request-failed"
    } else if message.contains("屏幕") || message.contains("显示器") || message.contains("采集")
    {
        "display-not-ready"
    } else {
        "connection-failed"
    }
}

pub(super) fn failure(message: &str) {
    record(category(message));
}

pub(super) fn event(event: &Value) {
    match event["type"].as_str() {
        Some("window") => record("player-start"),
        Some("reconnecting") => record("interrupted"),
        Some("ready") => record("first-frame"),
        Some("error") => record("stopped"),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_text_is_never_copied_to_the_timeline() {
        assert_eq!(
            category("请求主机失败（resume）：private"),
            "host-request-failed"
        );
        assert_eq!(category("503 private"), "host-unavailable-503");
        assert_eq!(category("private"), "connection-failed");
    }
}
