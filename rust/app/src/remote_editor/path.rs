use std::fmt::Write;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub(super) fn encode_remote_ssh_path(path: &str) -> String {
    if path == "~" {
        return "/~".into();
    }
    if let Some(path) = path.strip_prefix("~/") {
        let mut encoded = String::from("/~");
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            let _ = write!(encoded, "/{}", utf8_percent_encode(segment, URI_COMPONENT));
        }
        return encoded;
    }
    let mut encoded = String::new();
    let path = path.strip_prefix('/').unwrap_or(path);
    for (index, segment) in path.split('/').enumerate() {
        encoded.push('/');
        if index == 0
            && matches!(segment.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
        {
            encoded.push_str(segment);
        } else {
            let _ = write!(encoded, "{}", utf8_percent_encode(segment, URI_COMPONENT));
        }
    }
    encoded
}
