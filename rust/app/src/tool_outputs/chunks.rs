use serde_json::{Value, json};

const READ_CHARS: usize = 12_000;
const SEARCH_CONTEXT: usize = 320;
const SEARCH_MATCHES: usize = 20;

pub(super) fn read(content: &str, request: &Value) -> Value {
    let content_utf16: Vec<_> = content.encode_utf16().collect();
    let max = request["maxChars"].as_f64().map_or(READ_CHARS, |max| {
        max.floor().clamp(1.0, READ_CHARS as f64) as usize
    });
    let offset = request["offset"]
        .as_f64()
        .or_else(|| {
            request["offset"]
                .as_str()
                .and_then(|value| value.trim().parse().ok())
        })
        .unwrap_or_default()
        .floor() as usize;
    let mode = request["mode"].as_str().unwrap_or("head");
    let len = content_utf16.len();
    if mode == "search" {
        return search(
            content,
            &content_utf16,
            request["query"].as_str().unwrap_or_default(),
            offset,
            max,
        );
    }
    let start = match mode {
        "tail" => len.saturating_sub(max),
        "range" => offset.min(len),
        _ => 0,
    };
    let read_start = start.saturating_sub(1);
    let window = &content_utf16[read_start..len.min(read_start + max + 2)];
    let relative_start = start - read_start;
    let (safe_start, safe_end) = safe_bounds(window, relative_start, relative_start + max);
    let start = read_start + safe_start;
    let end = read_start + safe_end;
    json!({
        "mode": mode,
        "content": String::from_utf16_lossy(&window[safe_start..safe_end]),
        "totalChars": len,
        "startOffset": start,
        "endOffset": end,
        "nextOffset": end,
        "hasMore": end < len,
    })
}

fn safe_bounds(content: &[u16], start: usize, end: usize) -> (usize, usize) {
    let len = content.len();
    let mut start = start.min(len);
    let mut end = end.clamp(start, len);
    if start > 0 && start < len && (0xdc00..=0xdfff).contains(&content[start]) {
        start -= 1;
    }
    if end > start && end < len && (0xd800..=0xdbff).contains(&content[end - 1]) {
        end -= 1;
    }
    (start, end)
}

fn byte_offset(content: &str, offset: usize) -> (usize, usize) {
    let mut pos = 0;
    for (byte, ch) in content.char_indices() {
        if pos >= offset {
            return (byte, pos);
        }
        pos += ch.len_utf16();
    }
    (content.len(), pos)
}

fn search(content: &str, utf16: &[u16], query: &str, offset: usize, max: usize) -> Value {
    if query.is_empty() {
        return json!({
            "mode": "search", "content": "Search query is required.", "totalChars": utf16.len(),
            "startOffset": 0, "endOffset": 0, "nextOffset": 0, "hasMore": false, "matchOffsets": [],
        });
    }
    let haystack = content.to_lowercase();
    let needle = query.to_lowercase();
    let query_units = query.encode_utf16().count();
    let needle_units = needle.encode_utf16().count();
    let (mut byte, mut pos) = byte_offset(&haystack, offset);
    let mut rendered = String::new();
    let mut rendered_units = 0;
    let mut offsets = Vec::new();
    while offsets.len() < SEARCH_MATCHES {
        let Some(relative) = haystack[byte..].find(&needle) else {
            break;
        };
        pos += haystack[byte..byte + relative].encode_utf16().count();
        byte += relative + needle.len();
        let (start, end) = safe_bounds(
            utf16,
            pos.saturating_sub(SEARCH_CONTEXT),
            pos.saturating_add(query_units + SEARCH_CONTEXT),
        );
        let excerpt = format!(
            "[match offset={pos}]\n{}",
            String::from_utf16_lossy(&utf16[start..end])
        );
        let excerpt_utf16: Vec<_> = excerpt.encode_utf16().collect();
        let separator = if offsets.is_empty() { "" } else { "\n\n" };
        let available = max.saturating_sub(rendered_units + separator.len());
        if available == 0 || (excerpt_utf16.len() > available && !offsets.is_empty()) {
            break;
        }
        let (_, end) = safe_bounds(&excerpt_utf16, 0, available);
        rendered.push_str(separator);
        rendered.push_str(&String::from_utf16_lossy(&excerpt_utf16[..end]));
        rendered_units += end + separator.len();
        offsets.push(pos);
        if end != excerpt_utf16.len() {
            break;
        }
        pos += needle_units;
    }
    let next = offsets
        .last()
        .map_or(utf16.len(), |last| last + query_units);
    let (next_byte, next_char) = byte_offset(&haystack, next);
    let has_more = next <= next_char && haystack[next_byte..].contains(&needle);
    if rendered.is_empty() {
        rendered = format!("No matches found for \"{query}\".");
    }
    json!({
        "mode": "search", "content": rendered, "totalChars": utf16.len(), "startOffset": offset,
        "endOffset": next, "nextOffset": next, "hasMore": has_more, "matchOffsets": offsets,
    })
}
