use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

pub const MARKER_START: &str = "# >>> Netcatty SSH Bridge >>>";
pub const MARKER_END: &str = "# <<< Netcatty SSH Bridge <<<";
const EXAMPLE_HOSTS: [&str; 2] = ["a.netcatty", "host-01234567.netcatty"];

pub fn js_whitespace(ch: char) -> bool {
    ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}')
}

fn pattern_matches(pattern: &str, host: &str) -> bool {
    let mut expression = String::from("^");
    for ch in pattern.chars() {
        match ch {
            '*' => expression.push_str(".*"),
            '?' => expression.push('.'),
            ch => expression.push_str(&regex::escape(
                ch.to_ascii_lowercase().encode_utf8(&mut [0; 4]),
            )),
        }
    }
    expression.push('$');
    Regex::new(&expression).is_ok_and(|test| test.is_match(host))
}

fn matches_host<'a>(patterns: impl IntoIterator<Item = &'a str>, host: &str) -> bool {
    let mut included = false;
    for pattern in patterns {
        if let Some(deny) = pattern.strip_prefix('!') {
            if pattern_matches(deny, host) {
                return false;
            }
        } else if pattern_matches(pattern, host) {
            included = true;
        }
    }
    included
}

fn config_args(args: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    for ch in args.chars() {
        match ch {
            '"' => quoted = !quoted,
            ' ' | '\t' if !quoted => {
                if !token.is_empty() {
                    result.push(std::mem::take(&mut token));
                }
            }
            ch => token.push(ch),
        }
    }
    if !token.is_empty() {
        result.push(token);
    }
    result
}

fn affects_bridge_hosts(line: &str) -> bool {
    static DIRECTIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^((?i-u:host|match))(?:[ \t]+|[ \t]*=[ \t]*)([^\r\n\u{2028}\u{2029}]+)$")
            .expect("OpenSSH host and match directives")
    });
    let Some(found) = DIRECTIVE.captures(line.trim_matches(js_whitespace)) else {
        return false;
    };
    let args = config_args(found[2].trim_matches(js_whitespace));
    if args.is_empty() {
        return false;
    }
    if found[1].eq_ignore_ascii_case("host") {
        return EXAMPLE_HOSTS
            .iter()
            .any(|host| matches_host(args.iter().flat_map(|arg| arg.split(',')), host));
    }

    let mut args = args.iter();
    while let Some(item) = args.next() {
        let (raw_key, value) = item
            .split_once('=')
            .map_or((item.as_str(), None), |(key, value)| (key, Some(value)));
        let key = raw_key.strip_prefix('!').unwrap_or(raw_key);
        if key.eq_ignore_ascii_case("host") || key.eq_ignore_ascii_case("originalhost") {
            let value = value
                .or_else(|| args.next().map(String::as_str))
                .unwrap_or_default();
            let matches = EXAMPLE_HOSTS
                .iter()
                .any(|host| matches_host(value.split(','), host));
            if matches == raw_key.starts_with('!') {
                return false;
            }
        }
    }
    true
}

pub fn first_matching_line(content: &str) -> Option<usize> {
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        if affects_bridge_hosts(line) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

pub fn presence(content: &str) -> Option<Range<usize>> {
    let start = content.find(MARKER_START)?;
    let end = start + content[start..].find(MARKER_END)? + MARKER_END.len();
    Some(start..end)
}

fn remove_first_line_break(text: &str) -> &str {
    text.strip_prefix("\r\n")
        .or_else(|| text.strip_prefix('\n'))
        .unwrap_or(text)
}

pub fn remove(content: &str) -> Cow<'_, str> {
    let Some(block) = presence(content) else {
        return Cow::Borrowed(content);
    };
    let mut before = &content[..block.start];
    let mut after = remove_first_line_break(&content[block.end..]);
    if before.is_empty() {
        after = remove_first_line_break(after);
    } else {
        for eol in ["\r\n", "\n"] {
            if (after.is_empty() || after.starts_with(eol))
                && let Some(shorter) = before
                    .strip_suffix(eol)
                    .filter(|value| value.ends_with(eol))
            {
                before = shorter;
                break;
            }
        }
    }
    let combined = format!("{before}{after}");
    if combined.trim_matches(js_whitespace).is_empty() {
        Cow::Borrowed("")
    } else {
        Cow::Owned(combined)
    }
}

pub fn upsert(content: &str, block: &str) -> String {
    let mut content = Cow::Borrowed(content);
    while let Some(existing) = presence(&content) {
        if first_matching_line(&content[..existing.start]).is_none() {
            return format!(
                "{}{block}{}",
                &content[..existing.start],
                &content[existing.end..]
            );
        }
        content = Cow::Owned(remove(&content).into_owned());
    }
    if content.trim_matches(js_whitespace).is_empty() {
        return format!("{block}\n");
    }
    let (eol, block) = if content.contains("\r\n") {
        (
            "\r\n",
            Cow::Owned(block.replace("\r\n", "\n").replace('\n', "\r\n")),
        )
    } else {
        ("\n", Cow::Borrowed(block))
    };
    let blank_line = format!("{eol}{eol}");
    let separator = |before: &str| {
        if before.is_empty() || before.ends_with(&blank_line) {
            ""
        } else if before.ends_with(eol) {
            eol
        } else {
            blank_line.as_str()
        }
    };
    if let Some(offset) = first_matching_line(&content) {
        let (before, after) = content.split_at(offset);
        format!("{before}{}{block}{blank_line}{after}", separator(before))
    } else {
        format!("{content}{}{block}{eol}", separator(&content))
    }
}
