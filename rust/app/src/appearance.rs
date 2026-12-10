use std::collections::{HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::sync::Mutex;

use netcatty_windows_webview::appearance as native;
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::image::Image;
use tauri::webview::Color;
use tauri::{AppHandle, Emitter, Manager, Theme, Webview, WebviewWindow, Window};

const LIGHT: Color = Color(255, 255, 255, 255);
const DARK: Color = Color(11, 18, 32, 255);
const DEFAULT_ICON: &str = "original";
const VARIANTS: &[&str] = &[
    DEFAULT_ICON,
    "bright",
    "dark",
    "colorful",
    "high-contrast",
    "white-navy",
    "white-sky",
    "white-rose",
    "white-emerald",
    "white-amber",
    "white-violet",
    "rainbow",
];

#[derive(Clone, Copy)]
struct Look {
    theme: Option<Theme>,
    background: Option<Color>,
    alpha: u8,
    variant: &'static str,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            theme: None,
            background: None,
            alpha: 255,
            variant: DEFAULT_ICON,
        }
    }
}

#[derive(Default)]
pub(crate) struct Appearance {
    look: Mutex<Look>,
    notifications: Mutex<Notifications>,
}

#[derive(Default)]
struct Notifications {
    shown: HashSet<String>,
    recent: VecDeque<native::Toast>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(crate) enum Request {
    Theme { theme: String },
    Background { color: String },
    Opacity { opacity: Value },
    Icon { variant: String },
    Language { language: Option<String> },
}

fn content_window(label: &str) -> bool {
    matches!(label, "main" | "settings")
        || ["session-window-", "editor-window-", "terminal-popup-"]
            .iter()
            .any(|prefix| label.starts_with(prefix))
}

fn handle(window: &WebviewWindow) -> tauri::Result<NonZeroUsize> {
    NonZeroUsize::new(window.hwnd()?.0 as usize)
        .ok_or_else(|| tauri::Error::Io(std::io::Error::other("No native window handle")))
}

fn load_icon(app: &AppHandle, variant: &str) -> tauri::Result<Image<'static>> {
    let filename = format!("icons/variants/{variant}.png");
    let asset = app.asset_resolver().get(filename).ok_or_else(|| {
        tauri::Error::Io(std::io::Error::other("Application icon asset is missing"))
    })?;
    Image::from_bytes(&asset.bytes)
}

pub(crate) fn tray_icon(app: &AppHandle) -> tauri::Result<Image<'static>> {
    let variant = app.state::<Appearance>().look.lock().unwrap().variant;
    if variant == DEFAULT_ICON {
        return Image::from_bytes(include_bytes!("../../../public/tray-icon@2x.png"));
    }
    let icon = load_icon(app, variant)?;
    let Some(icon) = image::RgbaImage::from_raw(icon.width(), icon.height(), icon.rgba().to_vec())
    else {
        return Image::from_bytes(include_bytes!("../../../public/tray-icon@2x.png"));
    };
    let mut bounds = None::<(u32, u32, u32, u32)>;
    for (x, y, _) in icon
        .enumerate_pixels()
        .filter(|(_, _, pixel)| pixel.0[3] != 0)
    {
        bounds = Some(match bounds {
            None => (x, y, x, y),
            Some((left, top, right, bottom)) => {
                (left.min(x), top.min(y), right.max(x), bottom.max(y))
            }
        });
    }
    let artwork = match bounds {
        Some((left, top, right, bottom)) => {
            image::imageops::crop_imm(&icon, left, top, right - left + 1, bottom - top + 1)
                .to_image()
        }
        None => icon,
    };
    let size = native::small_icon_size();
    let scaled =
        image::imageops::resize(&artwork, size, size, image::imageops::FilterType::Lanczos3);
    Ok(Image::new_owned(scaled.into_raw(), size, size))
}

pub(crate) fn window_loaded(webview: &Webview) {
    if !content_window(webview.label()) {
        return;
    }
    let app = webview.app_handle();
    let Some(window) = app.get_webview_window(webview.label()) else {
        return;
    };
    let look = *app.state::<Appearance>().look.lock().unwrap();
    let _ = window.set_theme(look.theme);
    apply_webview_theme(&window, look.theme);
    if look.background.is_some() {
        let _ = window.set_background_color(look.background);
    }
    if look.alpha != 255
        && let Ok(handle) = handle(&window)
    {
        let _ = native::set_opacity(handle, look.alpha);
    }
    if let Ok(icon) = load_icon(app, look.variant) {
        let _ = window.set_icon(icon);
    }
}

fn apply_webview_theme(window: &WebviewWindow, theme: Option<Theme>) {
    let _ = window.with_webview(move |view| {
        let _ =
            native::set_webview_theme(&view.controller(), theme.map(|theme| theme == Theme::Dark));
    });
}

pub(crate) fn theme_changed(window: &Window, theme: Theme) {
    if content_window(window.label()) {
        let _ = window.emit_to(
            window.label(),
            "netcatty:system-theme-changed",
            json!({ "isDark": theme == Theme::Dark }),
        );
    }
}

#[tauri::command]
pub(crate) async fn set_appearance(
    window: WebviewWindow,
    request: Request,
) -> Result<bool, String> {
    if !content_window(window.label()) {
        return Err("This window cannot change desktop appearance".into());
    }
    let app = window.app_handle().clone();
    on_ui(&app, move || apply(&window, request)).await
}

fn apply(window: &WebviewWindow, request: Request) -> Result<bool, String> {
    let app = window.app_handle();
    let state = app.state::<Appearance>();
    let windows = app.webview_windows();
    let content = || {
        windows
            .values()
            .filter(|target| content_window(target.label()))
    };
    match request {
        Request::Theme { theme } => {
            let theme = match theme.as_str() {
                "dark" => Some(Theme::Dark),
                "light" => Some(Theme::Light),
                "system" => None,
                _ => return Err("Unknown theme".into()),
            };
            app.set_theme(theme);
            let effective = theme.or_else(|| window.theme().ok());
            let color = if effective == Some(Theme::Dark) {
                DARK
            } else {
                LIGHT
            };
            {
                let mut look = state.look.lock().unwrap();
                look.theme = theme;
                look.background = Some(color);
            }
            for target in content() {
                apply_webview_theme(target, theme);
                let _ = target.set_background_color(Some(color));
            }
        }
        Request::Background { color } => {
            let Some(color) = normalize_background(&color) else {
                return Ok(false);
            };
            if let Ok(color) = color.parse::<Color>() {
                state.look.lock().unwrap().background = Some(color);
                for target in content() {
                    let _ = target.set_background_color(Some(color));
                }
            }
        }
        Request::Opacity { opacity } => {
            let alpha = alpha(&opacity);
            native::set_opacity(handle(window).map_err(|error| error.to_string())?, alpha)
                .map_err(|error| error.to_string())?;
            state.look.lock().unwrap().alpha = alpha;
            for target in content().filter(|target| target.label() != window.label()) {
                if let Ok(handle) = handle(target) {
                    let _ = native::set_opacity(handle, alpha);
                }
            }
        }
        Request::Icon { variant } => {
            let variant = VARIANTS
                .iter()
                .copied()
                .find(|candidate| *candidate == variant)
                .unwrap_or(DEFAULT_ICON);
            let Ok(icon) = load_icon(app, variant) else {
                return Ok(false);
            };
            state.look.lock().unwrap().variant = variant;
            for target in windows
                .values()
                .filter(|target| content_window(target.label()) || target.label() == "tray-panel")
            {
                let _ = target.set_icon(icon.clone());
            }
            if let Some(tray) = app.tray_by_id("netcatty")
                && let Ok(icon) = tray_icon(app)
            {
                let _ = tray.set_icon(Some(icon));
            }
        }
        Request::Language { language } => {
            let language = language
                .filter(|language| !language.is_empty())
                .unwrap_or_else(|| "en".into());
            for target in content() {
                let _ = target.emit_to(target.label(), "netcatty:languageChanged", &language);
            }
        }
    }
    Ok(true)
}

async fn on_ui<T: Send + 'static>(
    app: &AppHandle,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (output, response) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = output.send(work());
    })
    .map_err(|error| error.to_string())?;
    response.await.map_err(|error| error.to_string())?
}

fn alpha(value: &Value) -> u8 {
    let opacity = match value {
        Value::Null | Value::Bool(false) => 0.0,
        Value::Bool(true) => 1.0,
        Value::String(value) => parse_number(value).unwrap_or(f64::NAN),
        _ => value.as_f64().unwrap_or(f64::NAN),
    };
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.5, 1.0)
    } else {
        1.0
    };
    (opacity * 255.0).round() as u8
}

fn js_whitespace(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn parse_number(value: &str) -> Option<f64> {
    let value = value.trim_matches(js_whitespace);
    if value.is_empty() {
        return Some(0.0);
    }
    let radix = match value.as_bytes() {
        [b'0', b'x' | b'X', ..] => 16,
        [b'0', b'b' | b'B', ..] => 2,
        [b'0', b'o' | b'O', ..] => 8,
        _ => return value.parse().ok(),
    };
    let digits = &value[2..];
    if digits.is_empty() {
        return None;
    }
    digits.chars().try_fold(0.0, |ret, c| {
        c.to_digit(radix)
            .map(|digit| ret * f64::from(radix) + f64::from(digit))
    })
}

fn normalize_background(input: &str) -> Option<String> {
    let input = input.trim_matches(js_whitespace);
    if input.starts_with('#') {
        return Some(input.into());
    }
    let mut tokens = input.split(js_whitespace).filter(|value| !value.is_empty());
    let hue = parse_number(tokens.next()?)?;
    let saturation = parse_number(&tokens.next()?.replacen('%', "", 1))?;
    let lightness = parse_number(&tokens.next()?.replacen('%', "", 1))?;
    if !hue.is_finite() || !saturation.is_finite() || !lightness.is_finite() {
        return None;
    }
    let hue = ((hue % 360.0) + 360.0) % 360.0;
    let saturation = saturation.clamp(0.0, 100.0) / 100.0;
    let lightness = lightness.clamp(0.0, 100.0) / 100.0;
    let c = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let x = c * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let m = lightness - c / 2.0;
    let [r, g, b] = match (hue / 60.0) as u8 {
        0 => [c, x, 0.0],
        1 => [x, c, 0.0],
        2 => [0.0, c, x],
        3 => [0.0, x, c],
        4 => [x, 0.0, c],
        _ => [c, 0.0, x],
    }
    .map(|channel| ((channel + m) * 255.0).round() as u8);
    Some(format!("#{r:02x}{g:02x}{b:02x}"))
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct NotificationRequest {
    title: Option<String>,
    body: Option<String>,
    session_id: Option<String>,
    dedupe_key: Option<String>,
    when_unfocused: bool,
}

#[tauri::command]
pub(crate) async fn show_notification(
    window: WebviewWindow,
    payload: NotificationRequest,
) -> Result<Value, String> {
    let app = window.app_handle().clone();
    on_ui(&app, move || Ok(notify(window, payload))).await
}

fn notify(window: WebviewWindow, request: NotificationRequest) -> Value {
    let app = window.app_handle();
    if !content_window(window.label()) {
        return json!({ "shown": false, "reason": "unavailable" });
    }
    if request.when_unfocused
        && app
            .webview_windows()
            .values()
            .any(|target| target.is_focused().unwrap_or(false))
    {
        return json!({ "shown": false, "reason": "focused" });
    }
    let state = app.state::<Appearance>();
    let mut notifications = state.notifications.lock().unwrap();
    let key = request.dedupe_key.filter(|key| !key.is_empty());
    if key
        .as_ref()
        .is_some_and(|key| notifications.shown.contains(key))
    {
        return json!({ "shown": false, "reason": "duplicate" });
    }
    let title = sanitize_notification(request.title.as_deref().unwrap_or_default(), 120);
    let body = sanitize_notification(request.body.as_deref().unwrap_or_default(), 500);
    let title = if title.is_empty() { "Netcatty" } else { &title };
    let id = &app.config().identifier;
    let target = window.clone();
    let session = request.session_id.filter(|session| !session.is_empty());
    match native::show_toast(id, title, &body, move || {
        let owner = target.clone();
        let session = session.clone();
        let _ = target.run_on_main_thread(move || {
            if owner.hwnd().is_err() {
                return;
            }
            let _ = owner.unminimize();
            if owner.show().and_then(|_| owner.set_focus()).is_ok()
                && let Some(session) = session
            {
                let _ = owner.emit_to(owner.label(), "netcatty:tray:focusSession", session);
            }
        });
    }) {
        Ok(toast) => {
            if let Some(key) = key {
                notifications.shown.insert(key);
            }
            if notifications.recent.len() == 128 {
                notifications.recent.pop_front();
            }
            notifications.recent.push_back(toast);
            json!({ "shown": true })
        }
        Err(error) => json!({ "shown": false, "reason": error.to_string() }),
    }
}

fn sanitize_notification(input: &str, max: usize) -> String {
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
