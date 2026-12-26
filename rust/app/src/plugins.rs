pub(crate) mod package;
pub(crate) mod store;

use regex::Regex;
use std::sync::LazyLock;

pub(crate) fn valid_plugin_id(id: &str) -> bool {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+$")
            .unwrap()
    });
    id.len() <= 128 && ID.is_match(id)
}

/// Matches domain/nativeDesktop.ts. This identifies a route, never a grant.
pub(crate) fn desktop_plugin_id(protocol: &str) -> Option<&str> {
    let id = protocol
        .strip_prefix("plugin:")?
        .strip_suffix(".nativeDesktop")?;
    valid_plugin_id(id).then_some(id)
}
