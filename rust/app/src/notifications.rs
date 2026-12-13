use serde::Deserialize;

#[cfg(target_os = "macos")]
pub(crate) mod macos;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct NotificationRequest {
    pub(crate) title: Option<String>,
    pub(crate) body: Option<String>,
    pub(crate) session_id: Option<String>,
    pub(crate) dedupe_key: Option<String>,
    pub(crate) when_unfocused: bool,
}

pub(crate) fn js_whitespace(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub(crate) fn sanitize_notification(input: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let cleaned: String = input
        .chars()
        .filter(
            |c| !matches!(c, '\0'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'),
        )
        .collect();
    let cleaned = cleaned
        .split(js_whitespace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.encode_utf16().count() <= max {
        return cleaned;
    }
    let shortened = String::from_utf16_lossy(
        &cleaned
            .encode_utf16()
            .take(max.saturating_sub(1))
            .collect::<Vec<_>>(),
    );
    format!("{}…", shortened.trim_end_matches(js_whitespace))
}
