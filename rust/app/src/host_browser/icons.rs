pub(super) fn valid_image_data_url(value: &str) -> bool {
    const MAX_BYTES: usize = 64 * 1024;
    if value.len() > MAX_BYTES * 14 / 10 {
        return false;
    }
    let Some((mime, encoded)) = value
        .strip_prefix("data:")
        .and_then(|value| value.split_once(";base64,"))
    else {
        return false;
    };
    if !matches!(
        mime,
        "image/png"
            | "image/jpeg"
            | "image/webp"
            | "image/gif"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
    ) {
        return false;
    }
    let unpadded = encoded.trim_end_matches('=');
    !unpadded.is_empty()
        && encoded.len() - unpadded.len() <= 2
        && unpadded
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
        && unpadded.len() * 3 / 4 <= MAX_BYTES
}
