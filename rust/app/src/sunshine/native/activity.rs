//! A visible background stream keeps its surface. Only the actual foreground
//! owner may synchronize the clipboard or forward local gamepad activity.
#[cfg(target_os = "macos")]
use super::Manager;
use super::{Player, Session, Value, json};
use super::hub::Endpoint;
use std::{future::Future, pin::Pin};
#[cfg(target_os = "macos")]
use netcatty_macos_login::pasteboard::{self, Content};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Paste {
    Remote,
    Text(Option<u64>),
    Offer(&'static str, Option<u64>),
    #[cfg(target_os = "macos")]
    Blocked(&'static str),
}

#[cfg(target_os = "macos")]
fn mac_paste(kind: Content, revision: u64, grant: &Value, sync_text: bool) -> Paste {
    match kind {
        Content::Files if grant["extra"]["files"]["toHost"] == true => Paste::Offer("file", Some(revision)),
        Content::Image if grant["extra"]["images"]["toHost"] == true => Paste::Offer("image", Some(revision)),
        Content::Text if sync_text => Paste::Text(Some(revision)),
        Content::Files if sync_text => Paste::Blocked("此连接未获发送文件权限"),
        Content::Image if sync_text => Paste::Blocked("此连接未获发送图片权限"),
        Content::Private if sync_text => Paste::Blocked("剪贴板内容已标记为私密，未自动发送"),
        _ => Paste::Remote,
    }
}

/// A copy on Windows takes precedence until the Mac pasteboard changes.
/// Keep only its change count, never the previous text or a file URL.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct HostCopy {
    revision: Option<u64>,
    pending: bool,
}

#[cfg(target_os = "macos")]
impl HostCopy {
    fn begin(&mut self, revision: u64) {
        self.revision = Some(revision);
        self.pending = true;
    }

    fn mirror(&mut self, current: u64, write: impl FnOnce() -> Option<u64>) -> Option<u64> {
        // A delayed reply to Cmd+C must not replace a newer local screenshot.
        if std::mem::take(&mut self.pending) && self.revision != Some(current) {
            self.revision = None;
            return None;
        }
        let written = write()?;
        self.revision = Some(written);
        Some(written)
    }

    fn paste(&self, (revision, kind): (u64, Content), grant: &Value, sync_text: bool) -> Paste {
        if self.revision == Some(revision) {
            Paste::Remote
        } else {
            mac_paste(kind, revision, grant, sync_text)
        }
    }
}

/// A physical paste may open the transfer panel. Only the explicit Send
/// action in that panel lets the local adapter read files or image bytes.
pub(super) fn paste(state: &Attention, grant: &Value, sync_text: bool) -> Paste {
    if !sync_text && grant["extra"]["files"]["toHost"] != true
        && grant["extra"]["images"]["toHost"] != true {
        return Paste::Remote;
    }
    #[cfg(target_os = "macos")]
    {
        state.copied_on_host.paste(pasteboard::content(), grant, sync_text)
    }
    #[cfg(windows)]
    {
        if state.copied_on_host {
            return Paste::Remote;
        }
        let files = clipboard_win::is_format_avail(15);
        let image = !files && !clipboard_win::is_format_avail(13)
            && (clipboard_win::is_format_avail(8) || clipboard_win::is_format_avail(17));
        if files && grant["extra"]["files"]["toHost"] == true {
            Paste::Offer("file", None)
        } else if image && grant["extra"]["images"]["toHost"] == true {
            Paste::Offer("image", None)
        } else if sync_text {
            Paste::Text(crate::clipboard::revision())
        } else {
            Paste::Remote
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Activity {
    visible: bool,
    focused: bool,
}

impl Activity {
    fn from_window(visible: bool, foreground: bool, pane_focused: bool) -> Self {
        Self {
            visible,
            focused: visible && foreground && pane_focused,
        }
    }

    fn current(s: &Session) -> Self {
        let view = s.view.lock().unwrap();
        let (Some((_parent, layout)), Some(_surface)) = (&view.layout, &view.surface) else {
            return Self::default();
        };
        if view.stopped || !layout.visible {
            return Self::default();
        }
        let focused = layout.focused;
        #[cfg(windows)]
        let (visible, foreground) = _surface.window_activity(*_parent);
        #[cfg(target_os = "macos")]
        let (visible, foreground) = {
            let owner = view.owner.clone();
            // AppKit queries may marshal to the main thread.
            drop(view);
            let Some(window) = s.app.get_webview_window(&owner) else {
                return Self::default();
            };
            let foreground = window.is_focused().unwrap_or(false);
            let visible = foreground
                || (window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true));
            (visible, foreground)
        };
        Self::from_window(visible, foreground, focused)
    }

    fn command(self) -> Value {
        json!({"type":"focus", "visible":self.visible, "active":self.focused})
    }
}

#[derive(Default)]
pub(super) struct Attention {
    sent: Activity,
    pub(super) clipboard: ClipboardWatch,
    #[cfg(windows)]
    copied_on_host: bool,
    #[cfg(target_os = "macos")]
    copied_on_host: HostCopy,
}

type Reading = Pin<Box<dyn Future<Output = Option<(u64, String)>> + Send>>;

/// Observe the OS revision rather than repeatedly reading private text. On
/// Windows a single actual read starts an isolated helper process.
#[derive(Default)]
pub(super) struct ClipboardWatch {
    revision: Option<u64>,
    pub(super) reading: Option<Reading>,
}

impl ClipboardWatch {
    pub(super) fn needs_baseline(&self) -> bool {
        self.revision.is_none()
    }

    pub(super) fn baseline(&mut self, revision: Option<u64>) {
        self.reading = None;
        self.revision = revision;
    }

    pub(super) fn observe(&mut self, revision: Option<u64>) {
        let Some(current) = revision else {
            self.baseline(None);
            return;
        };
        if self.revision.is_none() {
            self.baseline(revision);
        } else if self.revision != revision && self.reading.is_none() {
            self.reading = Some(Box::pin(async move {
                #[cfg(target_os = "macos")]
                if pasteboard::content() != (current, Content::Text) {
                    // Record the revision without requesting a file's text
                    // alias, password-manager contents or a delayed image.
                    return Some((current, String::new()));
                }
                let text = crate::clipboard::text(None).await.ok().flatten().unwrap_or_default();
                Some((current, text))
            }));
        }
    }

    pub(super) fn finish(
        &mut self,
        result: Option<(u64, String)>,
        current: Option<u64>,
    ) -> Option<String> {
        self.reading = None;
        let (revision, text) = result?;
        if current != Some(revision) {
            return None;
        }
        self.revision = current;
        (!text.is_empty() && text.len() <= 8192 && !text.contains('\0')).then_some(text)
    }
}

pub(super) fn foreground(s: &Session) -> bool {
    Activity::current(s).focused
}

impl Attention {
    pub(super) fn focused(&self) -> bool {
        self.sent.focused
    }

    pub(super) fn in_foreground(&self, s: &Session) -> bool {
        self.focused() && Activity::current(s).focused
    }

    fn update(&mut self, next: Activity) -> bool {
        if !next.focused || !self.sent.focused {
            self.clipboard.baseline(None);
            // On Mac the pasteboard change count is enough to tell whether
            // the user copied anything locally while this session was away.
            // Never resume its old reader or sync a background copy.
            #[cfg(windows)]
            {
                self.copied_on_host = false;
            }
        }
        std::mem::replace(&mut self.sent, next) != next
    }

    pub(super) fn pause_clipboard(&mut self, _recovering: bool) {
        self.clipboard.baseline(None);
        #[cfg(target_os = "macos")]
        if _recovering {
            // A new transport cannot claim a copy from the previous session.
            self.copied_on_host = HostCopy::default();
        }
    }

    pub(super) fn copy_on_host(&mut self) {
        #[cfg(windows)]
        {
            self.copied_on_host = true;
        }
        #[cfg(target_os = "macos")]
        {
            let revision = pasteboard::change_count();
            self.copied_on_host.begin(revision);
            // A previous asynchronous local read must not overwrite the new copy.
            if !self.clipboard.needs_baseline() {
                self.clipboard.baseline(Some(revision));
            }
        }
    }

    pub(super) async fn receive_text(&mut self, text: String) {
        #[cfg(windows)]
        if crate::clipboard::text(Some(text)).await.is_ok() {
            self.clipboard.baseline(crate::clipboard::revision());
        }
        #[cfg(target_os = "macos")]
        {
            // Sample the new owner in the same AppKit turn as the write.
            let revision = pasteboard::on_main(|| {
                self.copied_on_host.mirror(pasteboard::change_count(), || {
                    crate::clipboard::write_text(text).ok()?;
                    Some(pasteboard::change_count())
                })
            });
            if revision.is_some() {
                self.clipboard.baseline(revision);
            }
        }
    }

    pub(super) fn observe_clipboard(&mut self, enabled: bool) {
        if self.focused() && enabled {
            self.clipboard.observe(crate::clipboard::revision());
        } else {
            self.clipboard.baseline(None);
        }
    }

    pub(super) async fn refresh(
        &mut self,
        s: &Session,
        player: &mut Player,
        child: &mut Endpoint,
        granted: bool,
        layout: Option<&Value>,
    ) -> Result<(), String> {
        let mut next = Activity::current(s);
        if let Some(cmd) = layout {
            // A queued blur on detach must release input even if the new
            // owner has already published its own visible layout.
            next.visible &= cmd["visible"] == true;
            next.focused &= next.visible && cmd["active"] == true;
        }
        if self.update(next) {
            let event = next.command();
            if granted {
                child.send(&event).await?;
            }
            player.command(&event).await?;
            #[cfg(target_os = "macos")]
            {
                let mut view = s.view.lock().unwrap();
                view.adapter_visible = next.visible;
                view.adapter_focused = next.focused;
                drop(view);
                // WebKit can regain focus before AppKit finishes minimizing
                // the previous window. Tell the editor when the player agrees.
                if next.focused {
                    s.emit(json!({"type":"windowActivated"}));
                }
            }
        }
        Ok(())
    }

    pub(super) fn command(&self) -> Value {
        self.sent.command()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_paste_only_offers_granted_content_and_never_substitutes_finder_text() {
        let files = json!({"extra":{"files":{"toHost":true},"images":{"toViewer":true}}});
        assert_eq!(mac_paste(Content::Files, 5, &files, false), Paste::Offer("file", Some(5)));
        assert!(matches!(mac_paste(Content::Image, 5, &files, true), Paste::Blocked(_)));
        let images = json!({"extra":{"images":{"toHost":true}}});
        assert_eq!(mac_paste(Content::Image, 5, &images, false), Paste::Offer("image", Some(5)));
        assert!(matches!(mac_paste(Content::Files, 5, &images, true), Paste::Blocked(_)));
        assert!(matches!(mac_paste(Content::Private, 5, &files, true), Paste::Blocked(_)));
        assert_eq!(mac_paste(Content::Text, 5, &files, true), Paste::Text(Some(5)));
        assert_eq!(mac_paste(Content::Text, 5, &files, false), Paste::Remote);
        assert_eq!(mac_paste(Content::Other, 5, &files, true), Paste::Remote);
        assert_eq!(paste(&Attention::default(), &json!({"extra":{"files":{"toViewer":true}}}), false), Paste::Remote);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_host_copy_yields_to_new_local_contents_without_blur() {
        let grant = json!({"extra":{"files":{"toHost":true},"images":{"toHost":true}}});
        let mut state = Attention::default();
        let active = Activity::from_window(true, true, true);
        state.update(active);
        state.copied_on_host.begin(12);
        assert_eq!(state.copied_on_host.paste((12, Content::Files), &grant, true), Paste::Remote);
        assert_eq!(state.copied_on_host.mirror(12, || Some(15)), Some(15));
        assert_eq!(state.copied_on_host.paste((15, Content::Text), &grant, true), Paste::Remote);
        assert_eq!(state.copied_on_host.paste((16, Content::Image), &grant, false), Paste::Offer("image", Some(16)));
        assert_eq!(state.copied_on_host.paste((17, Content::Files), &grant, false), Paste::Offer("file", Some(17)));
        assert_eq!(state.copied_on_host.paste((18, Content::Text), &grant, true), Paste::Text(Some(18)));
        assert!(matches!(state.copied_on_host.paste((19, Content::Private), &grant, true), Paste::Blocked(_)));
        state.copied_on_host.begin(20);
        assert_eq!(state.copied_on_host.mirror(21, || panic!("new local owner")), None);
        assert_eq!(state.copied_on_host.paste((21, Content::Image), &grant, true), Paste::Offer("image", Some(21)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_returning_to_the_same_session_preserves_remote_cut_until_a_local_copy() {
        let grant = json!({"extra":{"clipboard":{"toHost":true,"toViewer":false},"files":{"toHost":true}}});
        let mut state = Attention::default();
        let active = Activity::from_window(true, true, true);
        let background = Activity::from_window(true, false, true);
        state.update(active);
        state.copied_on_host.begin(22);
        state.clipboard.baseline(Some(22));
        state.update(background);
        state.observe_clipboard(true);
        assert!(state.clipboard.needs_baseline());
        assert!(state.clipboard.reading.is_none());
        state.update(active);
        // A cut file or one-way grant produces no mirrored clipboard reply.
        assert_eq!(state.copied_on_host.paste((22, Content::Text), &grant, true), Paste::Remote);
        state.update(background);
        state.update(active);
        state.clipboard.observe(Some(23));
        assert!(state.clipboard.reading.is_none());
        assert_eq!(state.copied_on_host.paste((23, Content::Text), &grant, true), Paste::Text(Some(23)));
        assert_eq!(state.copied_on_host.paste((24, Content::Files), &grant, true), Paste::Offer("file", Some(24)));

        state.copied_on_host.begin(25);
        state.pause_clipboard(false);
        assert_eq!(state.copied_on_host.paste((25, Content::Text), &grant, true), Paste::Remote);
        state.pause_clipboard(true);
        assert_eq!(state.copied_on_host.paste((25, Content::Text), &grant, true), Paste::Text(Some(25)));
        assert!(!state.copied_on_host.pending);
        assert!(state.clipboard.needs_baseline());
    }

    #[cfg(windows)]
    #[test]
    fn windows_still_releases_the_remote_copy_on_blur() {
        let mut state = Attention::default();
        state.update(Activity::from_window(true, true, true));
        state.copy_on_host();
        assert!(state.copied_on_host);
        state.update(Activity::from_window(true, false, true));
        assert!(!state.copied_on_host);
    }

    #[test]
    fn alt_tab_keeps_picture_but_never_forwards_background_clipboard() {
        let mut state = Attention::default();
        let active = Activity::from_window(true, true, true);
        assert!(state.update(active));
        state.clipboard.observe(Some(1));
        assert!(state.clipboard.reading.is_none());
        state.clipboard.observe(Some(2));
        assert!(state.clipboard.reading.is_some());
        assert!(state.update(Activity::from_window(true, false, true)));
        assert_eq!(
            state.command(),
            json!({"type":"focus","visible":true,"active":false})
        );
        assert!(state.clipboard.reading.is_none());
        assert!(state.clipboard.revision.is_none());
        assert!(state.update(active));
        state.clipboard.observe(Some(3));
        assert!(state.clipboard.reading.is_none());
        assert!(!state.update(active));
        state.clipboard.observe(Some(4));
        assert!(state.clipboard.reading.is_some());
        assert_eq!(
            state
                .clipboard
                .finish(Some((4, "next copy".into())), Some(4))
                .as_deref(),
            Some("next copy")
        );
        state.clipboard.observe(Some(4));
        assert!(state.clipboard.reading.is_none());
        assert!(!state.update(active));
        assert!(state.update(Activity::from_window(true, true, false)));
        assert!(!state.focused());
        assert!(state.update(Activity::from_window(false, true, true)));
        assert_eq!(
            state.command(),
            json!({"type":"focus","visible":false,"active":false})
        );
    }

    #[test]
    fn only_current_copies_are_sent_and_no_clipboard_reader_runs_while_idle() {
        let mut watch = ClipboardWatch::default();
        for _ in 0..600 {
            watch.observe(Some(1));
            assert!(watch.reading.is_none());
        }
        watch.observe(Some(2));
        assert!(watch.finish(Some((2, "old".into())), Some(3)).is_none());
        watch.observe(Some(3));
        assert!(watch.reading.is_some());
        assert!(watch.finish(Some((3, "x".repeat(8193))), Some(3)).is_none());
        watch.observe(Some(3));
        assert!(watch.reading.is_none());
        watch.observe(Some(4));
        assert_eq!(
            watch.finish(Some((4, "new".into())), Some(4)).as_deref(),
            Some("new")
        );
        watch.observe(Some(5));
        watch.baseline(Some(6)); // The remote write cancels a delayed local read.
        watch.observe(Some(6));
        assert!(watch.reading.is_none());
    }
}
