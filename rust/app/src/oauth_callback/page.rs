use http_body_util::Full;
use hyper::{Response, StatusCode, body::Bytes, header};

pub(super) enum Page<'a> {
    NotReady,
    ProviderError(&'a str),
    MissingCode,
    StateMismatch,
    Complete,
}

const TEMPLATE: &str = include_str!("page.html");
const SUCCESS_ICON: &str = r#"<svg class="title-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><path d="m9 11 3 3L22 4"/></svg>"#;
const ERROR_ICON: &str = r#"<svg class="title-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="10"/><path d="M12 8v4"/><path d="M12 16h.01"/></svg>"#;
const WARNING_ICON: &str = r#"<svg class="title-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 2v20"/><path d="M5 9h14"/><path d="M7 3h10"/><path d="M7 21h10"/></svg>"#;

fn escape_into(output: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            character => output.push(character),
        }
    }
}

impl Page<'_> {
    pub(super) fn render(&self) -> String {
        let (title, message) = match self {
            Self::NotReady => (
                "Authorization Not Ready",
                "This sign-in request is not active yet. Return to TernDock and try again.",
            ),
            Self::ProviderError(_) => (
                "Authorization Failed",
                "We could not complete the sign-in flow.",
            ),
            Self::MissingCode => (
                "Missing Authorization Code",
                "The authorization response did not include a code.",
            ),
            Self::StateMismatch => (
                "Security Check Failed",
                "State parameter mismatch. This may indicate a CSRF attack.",
            ),
            Self::Complete => (
                "Authorization Complete",
                "You are signed in and ready to sync. You can close this tab now.",
            ),
        };
        let (accent, icon) = match self {
            Self::Complete => ("200 100% 61%", SUCCESS_ICON),
            Self::NotReady => ("38 92% 50%", WARNING_ICON),
            _ => ("0 70% 50%", ERROR_ICON),
        };
        let mut output = String::with_capacity(TEMPLATE.len());
        let mut pieces = TEMPLATE.split("${");
        output.push_str(pieces.next().unwrap_or_default());
        for piece in pieces {
            let (key, text) = piece.split_once('}').expect("authorization page template");
            match key {
                "safeTitle" => escape_into(&mut output, title),
                "safeMessage" => escape_into(&mut output, message),
                "accent" => output.push_str(accent),
                "titleIcon" => output.push_str(icon),
                "brandIcon" => {
                    let icon = include_str!("../../../../public/icon.svg").replacen(
                        "<svg ",
                        r#"<svg class="logo" aria-hidden="true" "#,
                        1,
                    );
                    output.push_str(icon.trim_end());
                }
                "detailBlock" => {
                    if let Self::ProviderError(detail) = self {
                        output.push_str(r#"<div class="detail">"#);
                        escape_into(&mut output, detail);
                        output.push_str("</div>");
                    }
                }
                _ => unreachable!("unknown authorization page placeholder"),
            }
            output.push_str(text);
        }
        output
    }
}

pub(super) fn response(status: StatusCode, html: impl Into<Bytes>) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'")
        .body(Full::new(html.into()))
        .expect("static authorization response headers")
}
