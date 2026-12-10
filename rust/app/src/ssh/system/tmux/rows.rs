use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

pub(super) fn strip_ansi(text: &str) -> String {
    static ANSI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x1B(?:\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])").unwrap());
    ANSI.replace_all(text, "").into_owned()
}

fn is_diagnostic(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    [
        "error connecting to",
        "no server running",
        "no current client",
        "can't find",
        "lost server",
        "server exited",
        "failed to connect",
        "protocol version mismatch",
        "open terminal failed",
        "invalid option",
        "usage:",
        "unknown command",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

fn data_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_diagnostic(line))
}

fn fields(line: &str) -> Vec<&str> {
    if line.contains('\t') {
        line.split('\t').collect()
    } else {
        line.split("\\t").collect()
    }
}

#[derive(Serialize, Default)]
pub(super) struct Session<'a> {
    name: &'a str,
    windows: u32,
    attached: bool,
    created: u64,
    activity: &'a str,
    group: &'a str,
}

pub(super) fn sessions(text: &str, names_only: bool) -> Vec<Session<'_>> {
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^([^:]+):\s*(\d+)\s+windows?\b").unwrap());
    static ATTACHED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\battached\b").unwrap());
    data_lines(text)
        .filter_map(|line| {
            if let Some(parts) = PLAIN.captures(line) {
                return Some(Session {
                    name: parts.get(1)?.as_str().trim(),
                    windows: parts[2].parse().ok()?,
                    attached: ATTACHED.is_match(line),
                    ..Session::default()
                });
            }
            let parts = fields(line);
            if let [name, windows, attached, rest @ ..] = parts.as_slice() {
                return Some(Session {
                    name: name.trim(),
                    windows: windows.parse().ok()?,
                    attached: *attached == "1",
                    created: rest
                        .first()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_default(),
                    activity: rest.get(1).copied().unwrap_or_default(),
                    group: rest.get(2).copied().unwrap_or_default(),
                });
            }
            if names_only && parts.len() == 1 && !line.contains(':') {
                return Some(Session {
                    name: line,
                    ..Session::default()
                });
            }
            None
        })
        .collect()
}

#[derive(Serialize)]
pub(super) struct Window<'a> {
    index: u32,
    name: &'a str,
    panes: u32,
    active: bool,
    layout: &'a str,
}

fn plain_window(line: &str) -> Option<Window<'_>> {
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(\d+):\s*(.+?)\s+\((\d+)\s+panes?\)").unwrap());
    let (index, name, panes) = if let Some(parts) = PLAIN.captures(line) {
        (
            parts.get(1)?.as_str(),
            parts.get(2)?.as_str(),
            parts[3].parse().ok()?,
        )
    } else {
        let (index, detail) = line.split_once(':')?;
        (
            index,
            detail.split_once(" [").map_or(detail, |(name, _)| name),
            0,
        )
    };
    let name = name.trim();
    let active = name.ends_with('*');
    Some(Window {
        index: index.parse().ok()?,
        name: name.trim_end_matches('*'),
        panes,
        active,
        layout: "",
    })
}

pub(super) fn windows<'a>(text: &'a str, session: Option<&str>) -> Vec<Window<'a>> {
    let rows: Vec<_> = data_lines(text)
        .filter_map(|line| {
            let parts = fields(line);
            let data = if let Some(name) = session {
                if parts.first()?.trim() != name {
                    return None;
                }
                &parts[1..]
            } else {
                &parts
            };
            let [index, name, panes, active, rest @ ..] = data else {
                return None;
            };
            Some(Window {
                index: index.parse().ok()?,
                name,
                panes: panes.parse().unwrap_or_default(),
                active: *active == "1",
                layout: rest.first().copied().unwrap_or_default(),
            })
        })
        .collect();
    if !rows.is_empty() {
        return rows;
    }
    data_lines(text)
        .filter_map(|line| {
            let detail = if let Some(name) = session {
                let (prefix, detail) = line.split_once(':')?;
                if prefix.trim() != name {
                    return None;
                }
                detail.trim_start()
            } else {
                line
            };
            plain_window(detail)
        })
        .collect()
}

#[derive(Serialize)]
pub(super) struct Pane<'a> {
    index: u32,
    title: &'a str,
    command: &'a str,
    active: bool,
    pid: u32,
    width: u32,
    height: u32,
}

pub(super) fn panes(text: &str) -> Vec<Pane<'_>> {
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d+):\s*\[(\d+)x(\d+)\]").unwrap());
    static ACTIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bactive\b").unwrap());
    let rows: Vec<_> = data_lines(text)
        .filter_map(|line| {
            let parts = fields(line);
            let [index, title, command, active, pid, rest @ ..] = parts.as_slice() else {
                return None;
            };
            let position = parts.len();
            Some(Pane {
                index: index.parse().ok()?,
                title,
                command,
                active: *active == "1" || (position >= 7 && parts[position - 4] == "1"),
                pid: pid
                    .parse()
                    .ok()
                    .filter(|pid| *pid > 0)
                    .or_else(|| {
                        (position >= 7)
                            .then(|| parts[position - 3].parse().ok())
                            .flatten()
                    })
                    .unwrap_or_default(),
                width: if position >= 7 {
                    parts[position - 2].parse().unwrap_or_default()
                } else {
                    rest.first()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_default()
                },
                height: if position >= 7 {
                    parts[position - 1].parse().unwrap_or_default()
                } else {
                    0
                },
            })
        })
        .collect();
    if !rows.is_empty() {
        return rows;
    }
    data_lines(text)
        .filter_map(|line| {
            let parts = PLAIN.captures(line)?;
            Some(Pane {
                index: parts[1].parse().ok()?,
                title: "",
                command: "",
                active: ACTIVE.is_match(line) || line.contains('*'),
                pid: 0,
                width: parts[2].parse().ok()?,
                height: parts[3].parse().ok()?,
            })
        })
        .collect()
}

#[derive(Serialize)]
pub(super) struct Client<'a> {
    name: &'a str,
    tty: &'a str,
    activity: &'a str,
    session: &'a str,
}

pub(super) fn clients<'a>(text: &'a str, expected_session: Option<&str>) -> Vec<Client<'a>> {
    data_lines(text)
        .filter_map(|line| {
            let parts = fields(line);
            let [name, tty, activity, session, ..] = parts.as_slice() else {
                return None;
            };
            if expected_session.is_some_and(|expected| expected != *session) {
                return None;
            }
            Some(Client {
                name,
                tty,
                activity,
                session,
            })
        })
        .collect()
}
