//! A visible background stream keeps its surface. Only the actual foreground
//! owner may synchronize the clipboard or forward local gamepad activity.
#[cfg(target_os = "macos")]
use super::Manager;
use super::{Player, Session, Value, json};
use super::hub::Endpoint;
use std::{future::Future, pin::Pin};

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
    pub(super) copied_on_host: bool,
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
            self.copied_on_host=false;
        }
        std::mem::replace(&mut self.sent, next) != next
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
