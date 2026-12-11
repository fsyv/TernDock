use std::sync::LazyLock;

use regex::Regex;
use url::Url;

pub(super) fn allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| {
            !matches!(
                host.trim_end_matches('.'),
                "tauri.localhost" | "asset.localhost"
            )
        })
}

pub(super) fn normalize(raw: &str) -> Result<Url, String> {
    static LOOPBACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i-u)^(localhost|127\.[0-9]+\.[0-9]+\.[0-9]+|\[[0-9a-f:]+\])(?::[0-9]+)?(?:/|$)",
        )
        .expect("valid local web address pattern") // INFALLIBLE: This is a fixed regex literal.
    });
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| {
        // INFALLIBLE: This is a fixed regex literal.
        Regex::new(r"(?i-u)^[a-z][a-z0-9+.-]*:").expect("valid web address scheme pattern")
    });
    static HOST_PORT: LazyLock<Regex> = LazyLock::new(|| {
        // INFALLIBLE: This is a fixed regex literal.
        Regex::new(r"^[^/:]+:[0-9]+(?:[/?#]|$)").expect("valid host and port pattern")
    });
    let raw =
        raw.trim_matches(|ch: char| ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}'));
    if raw.is_empty() || raw.encode_utf16().count() > 2048 {
        return Err("Enter a valid web address".into());
    }
    let candidate = if SCHEME.is_match(raw) && !HOST_PORT.is_match(raw) {
        raw.to_owned()
    } else {
        let scheme = if LOOPBACK.is_match(raw) {
            "http"
        } else {
            "https"
        };
        format!("{scheme}://{raw}")
    };
    let url = Url::parse(&candidate).map_err(|_| "Invalid URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only HTTP and HTTPS pages can open here".into());
    }
    if !allowed(&url) {
        return Err("Enter a valid web address without credentials".into());
    }
    Ok(url)
}

#[derive(Default)]
pub(super) struct History {
    urls: Vec<Url>,
    cursor: usize,
    pending: Option<usize>,
}

impl History {
    pub fn can_go_back(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.cursor + 1 < self.urls.len()
    }

    pub fn position_after(&mut self, step: isize) -> bool {
        self.pending = self
            .cursor
            .checked_add_signed(step)
            .filter(|index| *index < self.urls.len());
        self.pending.is_some()
    }

    pub fn record(&mut self, url: Url) {
        if let Some(index) = self.pending.take() {
            self.cursor = index;
            self.urls[index] = url;
        } else if self.urls.get(self.cursor) != Some(&url) {
            self.urls.truncate(self.cursor + 1);
            self.urls.push(url);
            self.cursor = self.urls.len() - 1;
        }
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }
}
