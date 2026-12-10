pub(super) fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(super) fn server_command(path: Option<&str>) -> String {
    let path = path.unwrap_or_default().trim_matches(|character: char| {
        character == '\u{feff}' || (character != '\u{85}' && character.is_whitespace())
    });
    if path.is_empty() {
        "mosh-server new -s -c 256".into()
    } else {
        format!("{} new -s -c 256", quote(path))
    }
}
