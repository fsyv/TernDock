use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(windows)]
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::ipc::Channel;
use tauri::webview::{NewWindowResponse, PageLoadEvent, PermissionResponse, WebviewBuilder};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Webview, WebviewUrl, WebviewWindow,
};
use url::Url;
use uuid::Uuid;

use super::downloads::{self, Downloads};
#[cfg(windows)]
use super::native;
use super::navigation::{self, History};
use super::site_icons::SiteIcons;
use crate::ssh::browser::{BrowserTunnel, State as RouteState};
use crate::terminal::TerminalEvent;

pub(crate) const PAGE_PREFIX: &str = "host-browser-page-";
const PANEL_EVENT: &str = "netcatty:host-browser:panel-event";
const PANEL_REQUEST: &str = "netcatty:host-browser:panel-request";
const MAX_TABS: usize = 32;

#[derive(Clone, Copy, Deserialize)]
struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Bounds {
    fn valid(&self) -> bool {
        [self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f64::is_finite)
            && self.width >= 0.0
            && self.height >= 0.0
    }

    fn position(&self) -> LogicalPosition<f64> {
        LogicalPosition::new(self.x, self.y)
    }

    fn size(&self) -> LogicalSize<f64> {
        LogicalSize::new(self.width, self.height)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Layout {
    browser_id: String,
    visible: bool,
    #[serde(default)]
    occluded: bool,
    bounds: Option<Bounds>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenOptions {
    browser_id: String,
    host_id: String,
    label: String,
    local: bool,
    connection_options: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenUrl {
    browser_id: String,
    url: String,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Command {
    NewTab {
        url: Option<String>,
    },
    Navigate {
        url: String,
        tab_id: Option<String>,
    },
    Reorder {
        tab_id: String,
        before_tab_id: String,
    },
    Activate {
        tab_id: Option<String>,
    },
    CloseTab {
        tab_id: Option<String>,
    },
    Back {
        tab_id: Option<String>,
    },
    Forward {
        tab_id: Option<String>,
    },
    Reload {
        tab_id: Option<String>,
    },
    Stop {
        tab_id: Option<String>,
    },
    SetIcon {
        tab_id: Option<String>,
        data_url: Option<String>,
        glyph: Option<String>,
        color: Option<String>,
    },
    ResetIcon {
        tab_id: Option<String>,
    },
    Retry,
}

struct Tab {
    id: String,
    url: Option<Url>,
    title: String,
    loading: bool,
    history: History,
    view: Option<Webview>,
}

impl Tab {
    fn blank() -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            url: None,
            title: String::new(),
            loading: false,
            history: History::default(),
            view: None,
        }
    }

    fn snapshot(&self, host: &str, icons: &SiteIcons) -> Value {
        let icon = self.url.as_ref().and_then(|url| icons.get(host, url));
        json!({
            "id": self.id, "url": self.url.as_ref().map_or("", Url::as_str), "title": self.title,
            "loading": self.loading, "canGoBack": self.history.can_go_back(),
            "canGoForward": self.history.can_go_forward(),
            "iconDataUrl": icon.as_ref().and_then(|icon| icon.data_url.as_deref()),
            "iconGlyph": icon.as_ref().and_then(|icon| icon.glyph()),
            "iconColor": icon.as_ref().map(|icon| icon.color.as_str()),
        })
    }
}

struct Browser {
    host_id: String,
    label: String,
    tabs: Vec<Tab>,
    active: String,
    profile: [u8; 16],
    tunnel: Option<BrowserTunnel>,
    temporary_profile: Option<TemporaryProfile>,
}

struct TemporaryProfile(Option<tempfile::TempDir>);

impl TemporaryProfile {
    fn new() -> Result<Self, String> {
        tempfile::Builder::new()
            .prefix("netcatty-ssh-browser-")
            .tempdir()
            .map(|directory| Self(Some(directory)))
            .map_err(|error| error.to_string())
    }

    fn path(&self) -> Option<&Path> {
        self.0.as_ref().map(tempfile::TempDir::path)
    }
}

impl Drop for TemporaryProfile {
    fn drop(&mut self) {
        let Some(directory) = self.0.take() else {
            return;
        };
        let path = directory.path().to_path_buf();
        drop(directory);
        // The native browser can still be releasing files after Webview::close returns.
        tauri::async_runtime::spawn(async move {
            for delay in [150, 350, 800, 1_500, 2_500] {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let result = tokio::fs::remove_dir_all(&path).await;
                if result.is_ok()
                    || result.is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if matches!(tokio::fs::try_exists(&path).await, Ok(false)) {
                        return;
                    }
                }
            }
        });
    }
}

impl Browser {
    fn new(options: OpenOptions, tunnel: Option<BrowserTunnel>) -> Result<Self, String> {
        let (profile, temporary_profile) = if tunnel.is_some() {
            let directory = TemporaryProfile::new()?;
            (*Uuid::new_v4().as_bytes(), Some(directory))
        } else {
            let digest = ring::digest::digest(&ring::digest::SHA256, options.host_id.as_bytes());
            let mut profile = [0; 16];
            profile.copy_from_slice(&digest.as_ref()[..16]);
            (profile, None)
        };
        let tab = Tab::blank();
        Ok(Self {
            host_id: options.host_id,
            label: options.label.chars().take(120).collect(),
            active: tab.id.clone(),
            tabs: vec![tab],
            profile,
            tunnel,
            temporary_profile,
        })
    }

    fn route(&self) -> RouteState {
        self.tunnel
            .as_ref()
            .map_or(RouteState::Connected, BrowserTunnel::state)
    }

    fn tab(&mut self, id: Option<&str>) -> Option<&mut Tab> {
        let id = id.unwrap_or(&self.active);
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    fn snapshot(&self, icons: &SiteIcons) -> Value {
        let route = self.route();
        json!({
            "hostId": self.host_id, "label": self.label, "route": route.phase(), "error": route.error(),
            "activeTabId": self.active, "tabs": self.tabs.iter().map(|tab| tab.snapshot(&self.host_id, icons)).collect::<Vec<_>>(),
        })
    }
}

#[derive(Default)]
struct Inner {
    browser: Option<Browser>,
    layout: Option<Layout>,
    pending_urls: VecDeque<Url>,
    closed: bool,
    #[cfg(windows)]
    layout_revision: u64,
    #[cfg(windows)]
    preview: Option<Arc<Preview>>,
}

#[cfg(windows)]
struct Preview {
    tab_id: String,
    page: Url,
    view: Webview,
    bounds: Bounds,
    image: tokio::sync::OnceCell<Option<String>>,
}

#[cfg(windows)]
impl Inner {
    fn prepare_preview(&mut self) -> Option<Arc<Preview>> {
        let browser = self
            .browser
            .as_ref()
            .filter(|browser| browser.route().is_connected())?;
        let tab = browser.tabs.iter().find(|tab| tab.id == browser.active)?;
        let page = tab.url.as_ref()?;
        if let Some(previous) = self
            .preview
            .as_ref()
            .filter(|previous| previous.tab_id == tab.id && &previous.page == page)
        {
            return Some(previous.clone());
        }
        let bounds = self
            .layout
            .as_ref()
            .filter(|layout| layout.visible && !layout.occluded)
            .and_then(|layout| layout.bounds)
            .filter(|bounds| bounds.width > 0.0 && bounds.height > 0.0)?;
        let next = Arc::new(Preview {
            tab_id: tab.id.clone(),
            page: page.clone(),
            view: tab.view.clone()?,
            bounds,
            image: tokio::sync::OnceCell::new(),
        });
        self.preview = Some(next.clone());
        Some(next)
    }

    fn matches_preview(&self, preview: &Preview) -> bool {
        self.browser.as_ref().is_some_and(|browser| {
            browser.route().is_connected()
                && browser.active == preview.tab_id
                && browser
                    .tabs
                    .iter()
                    .any(|tab| tab.id == preview.tab_id && tab.url.as_ref() == Some(&preview.page))
        })
    }
}

struct Panel {
    id: String,
    owner: WebviewWindow,
    inner: Mutex<Inner>,
    updates: tokio::sync::Mutex<()>,
}

impl Panel {
    fn host_id(&self) -> Result<String, String> {
        self.inner
            .lock()
            .unwrap()
            .browser
            .as_ref()
            .map(|record| record.host_id.clone())
            .ok_or_else(|| "The browser panel is unavailable".into())
    }

    fn snapshot(&self) -> Result<Value, String> {
        let icons = self.owner.state::<SiteIcons>();
        self.inner
            .lock()
            .unwrap()
            .browser
            .as_ref()
            .map(|browser| browser.snapshot(&icons))
            .ok_or_else(|| "The browser panel is unavailable".into())
    }

    fn emit(&self, event: &str, payload: impl Serialize + Clone) {
        let _ = self.owner.emit_to(
            tauri::EventTarget::webview(self.owner.label()),
            event,
            payload,
        );
    }

    fn notify(&self) {
        if let Ok(state) = self.snapshot() {
            self.emit(
                PANEL_EVENT,
                json!({ "browserId": self.id, "type": "state", "state": state }),
            );
        }
    }

    #[cfg(windows)]
    fn shortcut(&self, id: &str, shortcut: native::Shortcut) {
        if unlocked(&self.owner).is_err() {
            return;
        }
        let active = self
            .inner
            .lock()
            .unwrap()
            .browser
            .as_ref()
            .is_some_and(|browser| browser.route().is_connected() && browser.active == id);
        if !active {
            return;
        }
        let kind = match shortcut {
            native::Shortcut::NewTab => "new-tab",
            native::Shortcut::CloseTab => "close-tab",
            native::Shortcut::Reload => "reload",
            native::Shortcut::FocusAddress => "focus-address",
        };
        if matches!(
            shortcut,
            native::Shortcut::FocusAddress | native::Shortcut::NewTab
        ) {
            let _ = self.owner.as_ref().set_focus();
        }
        self.emit(
            PANEL_EVENT,
            json!({
                "browserId": self.id, "type": "shortcut", "shortcut": { "type": kind, "tabId": id },
            }),
        );
    }

    #[cfg(windows)]
    fn favicon(&self, id: &str, source: &str, bytes: &[u8]) {
        let Ok(url) = Url::parse(source) else {
            return;
        };
        if !navigation::allowed(&url) || unlocked(&self.owner).is_err() {
            return;
        }
        let host = {
            let inner = self.inner.lock().unwrap();
            let Some(browser) = inner
                .browser
                .as_ref()
                .filter(|browser| browser.route().is_connected())
            else {
                return;
            };
            if !browser.tabs.iter().any(|tab| {
                tab.id == id
                    && tab
                        .url
                        .as_ref()
                        .is_some_and(|page| page.origin() == url.origin())
            }) {
                return;
            }
            browser.host_id.clone()
        };
        let data = format!("data:image/png;base64,{}", STANDARD.encode(bytes));
        if self
            .owner
            .state::<SiteIcons>()
            .auto(&host, &url, data)
            .is_ok_and(|changed| changed)
        {
            self.owner.state::<Panels>().site_icons_changed(&host);
        }
    }

    #[cfg(windows)]
    fn refresh_favicon(self: &Arc<Self>, id: String, view: &Webview) {
        let panel = Arc::downgrade(self);
        native::refresh_favicon(view, move |page, bytes| {
            tauri::async_runtime::spawn_blocking(move || {
                if let Some(panel) = panel.upgrade() {
                    panel.favicon(&id, &page, &bytes);
                }
            });
        });
    }

    fn icon_target(
        &self,
        id: Option<&str>,
    ) -> Result<(String, String, Url, Option<Webview>), String> {
        let inner = self.inner.lock().unwrap();
        let Some(browser) = &inner.browser else {
            return Err("The browser panel is unavailable".into());
        };
        let id = id.unwrap_or(&browser.active);
        let tab = browser
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .ok_or("Open a page before changing its icon")?;
        let url = tab
            .url
            .clone()
            .ok_or("Open a page before changing its icon")?;
        Ok((
            browser.host_id.clone(),
            tab.id.clone(),
            url,
            tab.view.clone(),
        ))
    }

    fn connected(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .browser
            .as_ref()
            .is_some_and(|browser| browser.route().is_connected())
    }

    fn observe_route(self: &Arc<Self>, mut route: tokio::sync::watch::Receiver<RouteState>) {
        let panel = Arc::downgrade(self);
        tauri::async_runtime::spawn(async move {
            loop {
                route.borrow_and_update();
                {
                    let Some(panel) = panel.upgrade() else {
                        break;
                    };
                    let _update = panel.updates.lock().await;
                    if panel.connected() {
                        if unlocked(&panel.owner).is_ok() {
                            let _ = panel.flush_urls();
                        }
                    } else if let Some(browser) = &mut panel.inner.lock().unwrap().browser {
                        panel.owner.state::<Downloads>().cancel_panel(&panel.id);
                        for tab in &mut browser.tabs {
                            tab.loading = false;
                            tab.history.cancel();
                        }
                    }
                    let _ = panel.display(false);
                    panel.notify();
                }
                if route.changed().await.is_err() {
                    break;
                }
            }
        });
    }

    fn display(&self, focus: bool) -> Result<(), String> {
        let visible_to_user = unlocked(&self.owner).is_ok();
        let (bounds, views) = {
            let inner = self.inner.lock().unwrap();
            let Some(browser) = &inner.browser else {
                return Ok(());
            };
            let bounds = inner
                .layout
                .as_ref()
                .filter(|layout| {
                    visible_to_user
                        && browser.route().is_connected()
                        && layout.visible
                        && !layout.occluded
                })
                .and_then(|layout| layout.bounds)
                .filter(|bounds| bounds.width > 0.0 && bounds.height > 0.0);
            let views = browser
                .tabs
                .iter()
                .filter_map(|tab| {
                    tab.view
                        .clone()
                        .map(|view| (view, tab.id == browser.active && tab.url.is_some()))
                })
                .collect::<Vec<_>>();
            (bounds, views)
        };
        for (view, active) in views {
            if active && let Some(bounds) = bounds {
                view.set_position(bounds.position())
                    .and_then(|()| view.set_size(bounds.size()))
                    .and_then(|()| view.show())
                    .map_err(|error| error.to_string())?;
                if focus {
                    view.set_focus().map_err(|error| error.to_string())?;
                }
            } else {
                view.hide().map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    fn hide_locked(&self) {
        let views = {
            let mut inner = self.inner.lock().unwrap();
            #[cfg(windows)]
            {
                inner.layout_revision = inner.layout_revision.wrapping_add(1);
                inner.preview = None;
            }
            inner.browser.as_mut().map_or_else(Vec::new, |browser| {
                browser
                    .tabs
                    .iter()
                    .filter_map(|tab| tab.view.clone())
                    .collect::<Vec<_>>()
            })
        };
        // Called by the App Lock publisher, which can hold its own mutex.
        // Hiding children does not need to acquire the App Lock again.
        for view in views {
            let _ = view.hide();
        }
    }

    #[cfg(windows)]
    async fn set_layout(&self, options: Layout) -> Result<Value, String> {
        let (revision, preview) = {
            let _update = self.updates.lock().await;
            let mut inner = self.inner.lock().unwrap();
            inner.layout_revision = inner.layout_revision.wrapping_add(1);
            if !options.visible || !options.occluded {
                inner.preview = None;
                inner.layout = Some(options);
                drop(inner);
                self.display(false)?;
                return Ok(json!(true));
            }
            (inner.layout_revision, inner.prepare_preview())
        };
        if let Some(preview) = &preview {
            preview
                .image
                .get_or_init(|| async {
                    native::capture(&preview.view)
                        .await
                        .map(|bytes| format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
                })
                .await;
        }
        let _update = self.updates.lock().await;
        if unlocked(&self.owner).is_err() {
            return Ok(json!(false));
        }
        let layer = {
            let mut inner = self.inner.lock().unwrap();
            if inner.closed || inner.layout_revision != revision {
                return Ok(json!(false));
            }
            let valid = preview
                .as_ref()
                .filter(|preview| inner.matches_preview(preview));
            let layer = valid.and_then(|preview| {
                let image = preview.image.get()?.as_ref()?;
                Some(json!({
                    "image": image,
                    "bounds": { "x": 0, "y": 0, "width": preview.bounds.width, "height": preview.bounds.height },
                }))
            });
            if valid.is_none() {
                inner.preview = None;
            }
            inner.layout = Some(options);
            layer
        };
        self.display(false)?;
        if layer.is_some() {
            let _ = self.owner.as_ref().set_focus();
        }
        Ok(json!({ "layers": layer.into_iter().collect::<Vec<_>>() }))
    }

    async fn close(&self) {
        let browser = {
            let mut inner = self.inner.lock().unwrap();
            inner.closed = true;
            #[cfg(windows)]
            {
                inner.layout_revision = inner.layout_revision.wrapping_add(1);
                inner.preview = None;
            }
            inner.browser.take()
        };
        let downloads = self.owner.state::<Downloads>().cancel_panel(&self.id);
        // Closing a WebView2 controller can detach download callbacks while the
        // underlying operation is still running. Let the engine cancel first.
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            for download in downloads {
                download.cancelled().await;
            }
        })
        .await;
        if let Some(browser) = browser {
            for view in browser.tabs.into_iter().filter_map(|tab| tab.view) {
                let _ = view.close();
            }
        }
    }

    fn update_page(&self, id: &str, url: Url, event: PageLoadEvent) {
        if !navigation::allowed(&url) {
            return;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(browser) = inner
                .browser
                .as_mut()
                .filter(|browser| browser.route().is_connected())
            else {
                return;
            };
            let Some(tab) = browser.tab(Some(id)) else {
                return;
            };
            tab.loading = event == PageLoadEvent::Started;
            if !tab.loading {
                tab.history.record(url.clone());
            }
            tab.url = Some(url);
        }
        self.notify();
    }

    fn update_title(&self, id: &str, title: String, page: Option<&Url>) {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(tab) = inner
                .browser
                .as_mut()
                .and_then(|record| record.tab(Some(id)))
            else {
                return;
            };
            if page.is_some_and(|url| tab.loading || tab.url.as_ref() != Some(url)) {
                return;
            }
            let title: String = title.chars().take(512).collect();
            if tab.title == title {
                return;
            }
            tab.title = title;
        }
        self.notify();
    }

    fn create_view(
        self: &Arc<Self>,
        id: &str,
        profile: [u8; 16],
        temporary_profile: Option<&Path>,
        proxy_port: Option<u16>,
    ) -> Result<Webview, String> {
        let source = downloads::Source {
            app: self.owner.app_handle().clone(),
            id: self.id.clone(),
            host_id: self.host_id()?,
            tab_id: id.to_owned(),
        };
        let page_panel = Arc::downgrade(self);
        let page_id = id.to_owned();
        let title_panel = page_panel.clone();
        let title_id = id.to_owned();
        let popup_panel = page_panel.clone();
        let navigation_panel = page_panel.clone();
        let directory = match temporary_profile {
            Some(path) => path.to_path_buf(),
            None => self
                .owner
                .path()
                .app_data_dir()
                .map_err(|error| error.to_string())?
                .join("host-browser-profiles")
                .join(Uuid::from_bytes(profile).simple().to_string()),
        };
        let builder = WebviewBuilder::new(
            format!("{PAGE_PREFIX}{id}"),
            WebviewUrl::External("about:blank".parse().unwrap()),
        )
        .focused(false)
        .devtools(false)
        .disable_drag_drop_handler()
        .data_directory(directory)
        .profile_identifier(profile)
        .on_permission_request(|_, _| PermissionResponse::Deny)
        .on_navigation(move |url| {
            url.as_str() == "about:blank"
                || (navigation::allowed(url)
                    && navigation_panel
                        .upgrade()
                        .is_some_and(|panel| panel.connected()))
        })
        .on_page_load(move |view, page| {
            if let Some(panel) = page_panel.upgrade() {
                panel.update_page(&page_id, page.url().clone(), page.event());
                if page.event() == PageLoadEvent::Finished && navigation::allowed(page.url()) {
                    #[cfg(windows)]
                    panel.refresh_favicon(page_id.clone(), &view);
                    let panel = page_panel.clone();
                    let id = page_id.clone();
                    let url = page.url().clone();
                    let _ = view.eval_with_callback("document.title", move |result| {
                        if let Some(panel) = panel.upgrade()
                            && let Ok(title) = serde_json::from_str(&result)
                        {
                            panel.update_title(&id, title, Some(&url));
                        }
                    });
                }
            }
        })
        .on_document_title_changed(move |_, title| {
            if let Some(panel) = title_panel.upgrade() {
                panel.update_title(&title_id, title, None);
            }
        })
        .on_new_window(move |url, _| {
            if navigation::allowed(&url)
                && let Some(panel) = popup_panel.upgrade()
            {
                tauri::async_runtime::spawn(async move {
                    let _update = panel.updates.lock().await;
                    if unlocked(&panel.owner).is_ok() && panel.connected() {
                        let _ = panel.new_tab(Some(url));
                        panel.notify();
                    }
                });
            }
            NewWindowResponse::Deny
        });
        #[cfg(not(any(target_os = "linux", windows)))]
        let builder = {
            let tracker = downloads::portable::Tracker::new(source);
            builder.on_download(move |_, event| tracker.event(event))
        };
        let builder = if let Some(port) = proxy_port {
            let proxy = Url::parse(&format!("socks5://127.0.0.1:{port}"))
                .map_err(|error| error.to_string())?;
            let builder = builder.proxy_url(proxy);
            #[cfg(windows)]
            let builder = builder.additional_browser_args(&format!(
                concat!(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection ",
                    "--proxy-server=socks5://127.0.0.1:{port} --proxy-bypass-list=<-loopback> ",
                    "--host-resolver-rules=\"MAP * ~NOTFOUND, EXCLUDE 127.0.0.1\" ",
                    "--disable-quic --force-webrtc-ip-handling-policy=disable_non_proxied_udp",
                ),
                port = port,
            ));
            builder
        } else {
            builder
        };
        #[cfg(target_os = "macos")]
        let builder = if crate::external_links::persistent_webkit_profile() {
            builder
        } else {
            builder.incognito(true)
        };
        let view = self
            .owner
            .as_ref()
            .window()
            .add_child(
                builder,
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(1.0, 1.0),
            )
            .map_err(|error| error.to_string())?;
        #[cfg(target_os = "linux")]
        if let Err(error) = downloads::linux::attach(&view, source) {
            let _ = view.close();
            return Err(error.to_string());
        }
        #[cfg(windows)]
        if let Err(error) = downloads::windows::attach(&view, source) {
            let _ = view.close();
            return Err(error);
        }
        #[cfg(windows)]
        {
            let shortcut_panel = Arc::downgrade(self);
            let favicon_panel = shortcut_panel.clone();
            let shortcut_id = id.to_owned();
            let favicon_id = shortcut_id.clone();
            if let Err(error) = native::attach(
                &view,
                move |shortcut| {
                    let panel = shortcut_panel.clone();
                    let id = shortcut_id.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Some(panel) = panel.upgrade() {
                            panel.shortcut(&id, shortcut);
                        }
                    });
                },
                move |page, bytes| {
                    let panel = favicon_panel.clone();
                    let id = favicon_id.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        if let Some(panel) = panel.upgrade() {
                            panel.favicon(&id, &page, &bytes);
                        }
                    });
                },
            ) {
                let _ = view.close();
                return Err(error);
            }
        }
        view.hide().map_err(|error| error.to_string())?;
        Ok(view)
    }

    fn navigate(self: &Arc<Self>, tab_id: Option<&str>, url: Url) -> Result<(), String> {
        let (id, profile, directory, proxy_port, existing) = {
            let mut inner = self.inner.lock().unwrap();
            let browser = inner
                .browser
                .as_mut()
                .ok_or("The browser panel is unavailable")?;
            if !browser.route().is_connected() {
                return Err("Reconnect to the host before opening a page".into());
            }
            let profile = browser.profile;
            let proxy_port = browser.tunnel.as_ref().map(BrowserTunnel::port);
            let directory = browser
                .temporary_profile
                .as_ref()
                .and_then(TemporaryProfile::path)
                .map(Path::to_path_buf);
            let tab = browser.tab(tab_id).ok_or("Browser tab not found")?;
            (
                tab.id.clone(),
                profile,
                directory,
                proxy_port,
                tab.view.clone(),
            )
        };
        let view = match existing {
            Some(view) => view,
            None => self.create_view(&id, profile, directory.as_deref(), proxy_port)?,
        };
        {
            let mut inner = self.inner.lock().unwrap();
            let tab = inner
                .browser
                .as_mut()
                .and_then(|browser| browser.tab(Some(&id)))
                .ok_or("Browser tab not found")?;
            tab.view = Some(view.clone());
            tab.url = Some(url.clone());
            tab.title.clear();
            tab.loading = true;
            tab.history.cancel();
        }
        self.display(true)?;
        if let Err(error) = view.navigate(url) {
            if let Some(tab) = self
                .inner
                .lock()
                .unwrap()
                .browser
                .as_mut()
                .and_then(|browser| browser.tab(Some(&id)))
            {
                tab.loading = false;
            }
            return Err(error.to_string());
        }
        Ok(())
    }

    fn new_tab(self: &Arc<Self>, url: Option<Url>) -> Result<(), String> {
        if url.is_some() && !self.connected() {
            return Err("Reconnect to the host before opening a page".into());
        }
        {
            let mut inner = self.inner.lock().unwrap();
            let browser = inner
                .browser
                .as_mut()
                .ok_or("The browser panel is unavailable")?;
            if browser.tabs.len() >= MAX_TABS {
                return Err("Too many open tabs".into());
            }
            let tab = Tab::blank();
            browser.active.clone_from(&tab.id);
            browser.tabs.push(tab);
        }
        if let Some(url) = url {
            self.navigate(None, url)?;
        } else {
            self.display(false)?;
        }
        Ok(())
    }

    fn flush_urls(self: &Arc<Self>) -> Result<(), String> {
        loop {
            let (url, blank) = {
                let mut inner = self.inner.lock().unwrap();
                let Some(browser) = inner
                    .browser
                    .as_mut()
                    .filter(|browser| browser.route().is_connected())
                else {
                    return Ok(());
                };
                let blank = browser.tab(None).is_some_and(|tab| tab.url.is_none());
                let Some(url) = inner.pending_urls.pop_front() else {
                    return Ok(());
                };
                (url, blank)
            };
            let result = if blank {
                self.navigate(None, url.clone())
            } else {
                self.new_tab(Some(url.clone()))
            };
            if let Err(error) = result {
                if !self.connected() {
                    self.inner.lock().unwrap().pending_urls.push_front(url);
                }
                return Err(error);
            }
        }
    }

    fn select(&self, id: Option<&str>) -> Result<(), String> {
        {
            let mut inner = self.inner.lock().unwrap();
            let browser = inner
                .browser
                .as_mut()
                .ok_or("The browser panel is unavailable")?;
            if let Some(tab) = browser.tab(id) {
                browser.active = tab.id.clone();
            }
        }
        self.display(true)
    }

    fn close_tab(&self, id: Option<&str>) -> Result<(), String> {
        let view = {
            let mut inner = self.inner.lock().unwrap();
            let browser = inner
                .browser
                .as_mut()
                .ok_or("The browser panel is unavailable")?;
            let id = id.unwrap_or(&browser.active);
            let Some(index) = browser.tabs.iter().position(|tab| tab.id == id) else {
                return Ok(());
            };
            let tab = browser.tabs.remove(index);
            if browser.tabs.is_empty() {
                browser.tabs.push(Tab::blank());
            }
            if browser.active == tab.id {
                browser.active = browser.tabs[index.min(browser.tabs.len() - 1)].id.clone();
            }
            tab.view
        };
        if let Some(view) = view {
            view.close().map_err(|error| error.to_string())?;
        }
        self.display(false)
    }

    fn reorder(&self, id: &str, before: &str) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        let browser = inner
            .browser
            .as_mut()
            .ok_or("The browser panel is unavailable")?;
        let from = browser.tabs.iter().position(|tab| tab.id == id);
        let to = browser.tabs.iter().position(|tab| tab.id == before);
        if let (Some(from), Some(to)) = (from, to)
            && from != to
        {
            let tab = browser.tabs.remove(from);
            let to = if from < to { to - 1 } else { to };
            browser.tabs.insert(to, tab);
        }
        Ok(())
    }

    fn page_action(&self, id: Option<&str>, action: PageAction) -> Result<(), String> {
        let view = {
            let mut inner = self.inner.lock().unwrap();
            let browser = inner
                .browser
                .as_mut()
                .ok_or("The browser panel is unavailable")?;
            if !matches!(action, PageAction::Stop) && !browser.route().is_connected() {
                return Ok(());
            }
            let Some(tab) = browser.tab(id) else {
                return Ok(());
            };
            let Some(view) = tab.view.clone() else {
                return Ok(());
            };
            match action {
                PageAction::History(step) if !tab.history.position_after(step) => return Ok(()),
                PageAction::Stop => {
                    tab.loading = false;
                    tab.history.cancel();
                }
                _ => {}
            }
            view
        };
        match action {
            PageAction::History(step) => view.eval(format!("history.go({step})")),
            PageAction::Stop => view.eval("window.stop()"),
            PageAction::Reload => view.reload(),
        }
        .map_err(|error| error.to_string())
    }

    fn command(self: &Arc<Self>, command: Command) -> Result<Value, String> {
        match command {
            Command::NewTab { url } => self.new_tab(
                url.as_deref()
                    .filter(|url| !url.is_empty())
                    .map(navigation::normalize)
                    .transpose()?,
            )?,
            Command::Navigate { url, tab_id } => {
                self.navigate(tab_id.as_deref(), navigation::normalize(&url)?)?
            }
            Command::Reorder {
                tab_id,
                before_tab_id,
            } => self.reorder(&tab_id, &before_tab_id)?,
            Command::Activate { tab_id } => self.select(tab_id.as_deref())?,
            Command::CloseTab { tab_id } => self.close_tab(tab_id.as_deref())?,
            Command::Back { tab_id } => {
                self.page_action(tab_id.as_deref(), PageAction::History(-1))?
            }
            Command::Forward { tab_id } => {
                self.page_action(tab_id.as_deref(), PageAction::History(1))?
            }
            Command::Reload { tab_id } => {
                self.page_action(tab_id.as_deref(), PageAction::Reload)?
            }
            Command::Stop { tab_id } => self.page_action(tab_id.as_deref(), PageAction::Stop)?,
            Command::SetIcon {
                tab_id,
                data_url,
                glyph,
                color,
            } => {
                let (host, _, url, _) = self.icon_target(tab_id.as_deref())?;
                if self.owner.state::<SiteIcons>().custom(
                    &host,
                    &url,
                    data_url,
                    glyph.as_deref().unwrap_or_default(),
                    color.as_deref(),
                )? {
                    self.owner.state::<Panels>().site_icons_changed(&host);
                }
            }
            Command::ResetIcon { tab_id } => {
                let (host, _id, url, _view) = self.icon_target(tab_id.as_deref())?;
                if self.owner.state::<SiteIcons>().reset(&host, &url)? {
                    self.owner.state::<Panels>().site_icons_changed(&host);
                }
                #[cfg(windows)]
                if let Some(view) = _view {
                    self.refresh_favicon(_id, &view);
                }
            }
            Command::Retry => {
                if let Some(tunnel) = self
                    .inner
                    .lock()
                    .unwrap()
                    .browser
                    .as_ref()
                    .and_then(|browser| browser.tunnel.as_ref())
                {
                    tunnel.retry();
                }
            }
        }
        self.notify();
        self.snapshot()
    }
}

enum PageAction {
    History(isize),
    Stop,
    Reload,
}

#[derive(Default)]
pub(crate) struct Panels(Mutex<HashMap<String, Arc<Panel>>>);

impl Panels {
    pub(super) fn can_download(&self, browser_id: &str, tab_id: &str, host: &str) -> bool {
        let panel = self.0.lock().unwrap().get(browser_id).cloned();
        let Some(panel) = panel.filter(|panel| unlocked(&panel.owner).is_ok()) else {
            return false;
        };
        let inner = panel.inner.lock().unwrap();
        inner.browser.as_ref().is_some_and(|browser| {
            browser.host_id == host
                && browser.route().is_connected()
                && browser.tabs.iter().any(|tab| tab.id == tab_id)
        })
    }

    pub(super) fn download_started(&self, browser_id: &str, tab_id: &str) {
        let panel = self.0.lock().unwrap().get(browser_id).cloned();
        let Some(panel) = panel else {
            return;
        };
        if let Some(tab) = panel
            .inner
            .lock()
            .unwrap()
            .browser
            .as_mut()
            .and_then(|browser| browser.tab(Some(tab_id)))
        {
            tab.loading = false;
        }
        panel.notify();
    }

    pub(super) fn emit_downloads(&self, host: &str, items: Value, started: Option<(&str, &str)>) {
        let panels: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        for panel in panels {
            if panel.host_id().is_ok_and(|host_id| host_id == host) {
                let mut event =
                    json!({ "type": "downloads", "browserId": panel.id, "downloads": items });
                if let Some((browser_id, id)) =
                    started.filter(|(browser_id, _)| panel.id == *browser_id)
                {
                    let _ = browser_id;
                    event["startedId"] = json!(id);
                }
                panel.emit(PANEL_EVENT, event);
            }
        }
    }

    pub(crate) fn hide_locked(&self) {
        let panels: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        for panel in panels {
            panel.hide_locked();
        }
    }

    fn site_icons_changed(&self, host: &str) {
        let panels: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        for panel in panels {
            if panel.host_id().is_ok_and(|candidate| candidate == host) {
                panel.notify();
                panel.emit(
                    PANEL_EVENT,
                    json!({ "browserId": panel.id, "type": "bookmarks" }),
                );
            }
        }
    }

    pub(super) fn bookmarks_changed(&self) {
        let panels: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        for panel in panels {
            if panel.inner.lock().unwrap().browser.is_some() {
                panel.emit(
                    PANEL_EVENT,
                    json!({ "browserId": panel.id, "type": "bookmarks" }),
                );
            }
        }
    }

    fn get(&self, owner: &WebviewWindow, id: &str, create: bool) -> Result<Arc<Panel>, String> {
        if id.is_empty() || id.encode_utf16().count() > 512 {
            return Err("Invalid browser identity".into());
        }
        let mut panels = self.0.lock().unwrap();
        if let Some(panel) = panels.get(id) {
            if panel.owner.label() != owner.label() {
                return Err("Browser belongs to another terminal window".into());
            }
            return Ok(Arc::clone(panel));
        }
        if !create {
            return Err("The browser panel is unavailable".into());
        }
        let panel = Arc::new(Panel {
            id: id.into(),
            owner: owner.clone(),
            inner: Mutex::new(Inner::default()),
            updates: tokio::sync::Mutex::new(()),
        });
        panels.insert(id.into(), Arc::clone(&panel));
        Ok(panel)
    }

    pub(crate) fn close_window(&self, label: &str) {
        self.0.lock().unwrap().retain(|_, panel| {
            if panel.owner.label() != label {
                return true;
            }
            panel.owner.state::<Downloads>().cancel_panel(&panel.id);
            false
        });
    }
}

fn unlocked(window: &WebviewWindow) -> Result<(), String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
}

#[tauri::command]
pub(crate) async fn open_host_browser(
    window: WebviewWindow,
    mut options: OpenOptions,
    output: Channel<TerminalEvent>,
) -> Result<Value, String> {
    unlocked(&window)?;
    if options.host_id.is_empty()
        || options.host_id.encode_utf16().count() > 256
        || options.label.is_empty()
    {
        return Err("Invalid host browser request".into());
    }
    let panel = window
        .state::<Panels>()
        .get(&window, &options.browser_id, true)?;
    let _update = panel.updates.lock().await;
    {
        let inner = panel.inner.lock().unwrap();
        if inner.closed {
            return Err("The browser panel is unavailable".into());
        }
        if let Some(existing) = &inner.browser {
            if existing.host_id != options.host_id {
                return Err("The browser belongs to another host".into());
            }
            return Ok(json!({ "reused": true }));
        }
    }
    let tunnel = if options.local {
        None
    } else {
        #[cfg(target_os = "macos")]
        if !crate::external_links::persistent_webkit_profile() {
            return Err("The system WebView requires macOS 14 or later for SSH browsing".into());
        }
        let connection = options
            .connection_options
            .take()
            .ok_or("Missing host browser connection")?;
        Some(BrowserTunnel::start(window, &options.host_id, connection, output).await?)
    };
    let route = tunnel.as_ref().map(BrowserTunnel::subscribe);
    panel.inner.lock().unwrap().browser = Some(Browser::new(options, tunnel)?);
    if let Some(route) = route {
        panel.observe_route(route);
    } else {
        panel.flush_urls()?;
    }
    panel.notify();
    Ok(json!({ "reused": false }))
}

#[tauri::command]
pub(crate) async fn set_host_browser_panel_layout(
    window: WebviewWindow,
    options: Layout,
) -> Result<Value, String> {
    if options.visible {
        unlocked(&window)?;
        if !options.bounds.as_ref().is_some_and(Bounds::valid) {
            return Err("Invalid browser panel bounds".into());
        }
    }
    let panel = window
        .state::<Panels>()
        .get(&window, &options.browser_id, true)?;
    #[cfg(windows)]
    {
        panel.set_layout(options).await
    }
    #[cfg(not(windows))]
    {
        let _update = panel.updates.lock().await;
        panel.inner.lock().unwrap().layout = Some(options);
        panel.display(false)?;
        Ok(json!(true))
    }
}

#[tauri::command]
pub(crate) async fn open_host_browser_url(
    window: WebviewWindow,
    options: OpenUrl,
) -> Result<bool, String> {
    unlocked(&window)?;
    let url = navigation::normalize(&options.url)?;
    let panel = window
        .state::<Panels>()
        .get(&window, &options.browser_id, true)?;
    let _update = panel.updates.lock().await;
    {
        let mut inner = panel.inner.lock().unwrap();
        let open = inner
            .browser
            .as_ref()
            .map_or(0, |browser| browser.tabs.len());
        if inner.pending_urls.len() + open >= MAX_TABS {
            return Err("Too many open tabs".into());
        }
        inner.pending_urls.push_back(url);
    }
    panel.flush_urls()?;
    panel.notify();
    Ok(true)
}

#[tauri::command]
pub(crate) async fn close_host_browser_panel(
    window: WebviewWindow,
    browser_id: String,
) -> Result<bool, String> {
    let state = window.state::<Panels>();
    let panel = {
        let mut panels = state.0.lock().unwrap();
        if let Some(panel) = panels.get(&browser_id)
            && panel.owner.label() != window.label()
        {
            return Err("Browser belongs to another terminal window".into());
        }
        panels.remove(&browser_id)
    };
    if let Some(panel) = panel {
        let _update = panel.updates.lock().await;
        panel.close().await;
    }
    Ok(true)
}

#[tauri::command]
pub(crate) async fn get_host_browser_panel_state(
    window: WebviewWindow,
    browser_id: String,
) -> Result<Value, String> {
    unlocked(&window)?;
    window
        .state::<Panels>()
        .get(&window, &browser_id, false)?
        .snapshot()
}

#[tauri::command]
pub(crate) async fn focus_host_browser(
    window: WebviewWindow,
    host_id: String,
) -> Result<bool, String> {
    unlocked(&window)?;
    let state = window.state::<Panels>();
    let panels: Vec<_> = state.0.lock().unwrap().values().cloned().collect();
    for panel in panels {
        if panel.owner.label() != window.label() {
            continue;
        }
        let _update = panel.updates.lock().await;
        if !panel.host_id().is_ok_and(|id| id == host_id) {
            continue;
        }
        window.show().and_then(|()| window.set_focus()).map_err(|error| error.to_string())?;
        panel.display(true)?;
        return Ok(panel.connected());
    }
    Ok(false)
}

#[tauri::command]
pub(crate) async fn command_host_browser_panel(
    window: WebviewWindow,
    browser_id: String,
    command: Command,
) -> Result<Value, String> {
    unlocked(&window)?;
    let panel = window.state::<Panels>().get(&window, &browser_id, false)?;
    let _update = panel.updates.lock().await;
    panel.command(command)
}

#[tauri::command]
pub(crate) fn request_host_browser_panel(app: AppHandle, request: Value) -> Result<bool, String> {
    app.state::<crate::app_lock::AppLock>().require_unlocked()?;
    let main = app
        .get_webview_window("main")
        .ok_or("The main window is unavailable")?;
    main.emit_to(tauri::EventTarget::webview("main"), PANEL_REQUEST, request)
        .map_err(|error| error.to_string())?;
    Ok(true)
}

pub(super) fn owned_host(window: &WebviewWindow, browser_id: &str) -> Result<String, String> {
    unlocked(window)?;
    window
        .state::<Panels>()
        .get(window, browser_id, false)?
        .host_id()
}
