//! Monitor metadata never changes pixel or pointer coordinates on the wire.
//! Only the WebView selects a local viewport of the combined framebuffer.
use super::{Rect, Screen};
use serde_json::{Value, json};
use vnc_core::apple::wire::DisplayLayout;

#[derive(Default)]
pub(super) struct Layout {
    extended: Vec<Screen>,
    apple: Vec<Screen>,
    single: Option<Screen>,
}

fn valid(area: Rect, screens: &[Screen]) -> bool {
    // An RFB screen count is a u8. Allow offsets and gaps (e.g. one portrait
    // display) but never duplicate IDs, mirrors, overflow or out-of-bounds crops.
    (1..=u8::MAX as usize).contains(&screens.len())
        && screens.iter().enumerate().all(|(i, s)| {
            let Some(right) = s.x.checked_add(s.width) else {
                return false;
            };
            let Some(bottom) = s.y.checked_add(s.height) else {
                return false;
            };
            s.width > 0
                && s.height > 0
                && right <= area.width
                && bottom <= area.height
                && screens[..i].iter().all(|other| {
                    other.id != s.id
                        && (right <= other.x
                            || bottom <= other.y
                            || other.x + other.width <= s.x
                            || other.y + other.height <= s.y)
                })
        })
}

impl Layout {
    /// Plain DesktopSize has no IDs. Preserve existing metadata if the frame
    /// did not change, and invalidate all old coordinates on a real resize.
    pub(super) fn update(
        &mut self,
        area: Rect,
        changed: bool,
        screens: Option<Vec<Screen>>,
    ) -> bool {
        if changed {
            *self = Self::default();
        }
        let Some(screens) = screens else {
            return changed;
        };
        self.single = None;
        if valid(area, &screens) {
            if let [screen] = screens.as_slice()
                && screen.width == area.width
                && screen.height == area.height
            {
                self.single = Some(*screen);
            }
            self.extended = screens;
        }
        true
    }

    pub(super) fn resize_target(&self) -> Option<Screen> {
        self.single.filter(|_| self.apple.len() <= 1)
    }

    /// Apple can supply both logical and backing bounds. Only accept a set
    /// whose entire translated desktop matches our actual pixel framebuffer.
    pub(super) fn apple(&mut self, area: Rect, layout: &DisplayLayout) -> bool {
        if !(1..=u8::MAX as usize).contains(&layout.displays.len()) {
            return false;
        }
        let one_main = layout.displays.iter().filter(|d| d.is_main()).count() == 1;
        for scaled in [false, true] {
            let mut screens = layout
                .displays
                .iter()
                .map(|d| {
                    let bounds = if scaled { d.scaled } else { d.global };
                    Screen {
                        id: d.id,
                        x: bounds.x,
                        y: bounds.y,
                        width: bounds.width,
                        height: bounds.height,
                        flags: 0,
                        primary: one_main && d.is_main(),
                    }
                })
                .collect::<Vec<_>>();
            // Global coordinates can be negative for monitors left of or
            // above the Mac's main display. The parser stores raw u16 words.
            let left = screens.iter().map(|s| s.x as i16).min().unwrap();
            let top = screens.iter().map(|s| s.y as i16).min().unwrap();
            for screen in &mut screens {
                screen.x = screen.x.wrapping_sub(left as u16);
                screen.y = screen.y.wrapping_sub(top as u16);
            }
            if valid(area, &screens)
                && screens.iter().any(|s| s.x + s.width == area.width)
                && screens.iter().any(|s| s.y + s.height == area.height)
            {
                self.apple = screens;
                return true;
            }
        }
        false
    }

    pub(super) fn payload(&self, area: Rect) -> Value {
        // A single RFB rectangle may represent a combined Mac desktop. Keep
        // real per-screen RFB IDs whenever available.
        let source = if self.extended.len() <= 1 && self.apple.len() > self.extended.len() {
            &self.apple
        } else {
            &self.extended
        };
        let main = self.apple.iter().find(|s| s.primary);
        let screens = source.iter().map(|s| {
            let primary = main.is_some_and(|m| (m.x,m.y,m.width,m.height) == (s.x,s.y,s.width,s.height));
            json!({"id":s.id,"x":s.x,"y":s.y,"width":s.width,"height":s.height,"primary":primary})
        }).collect::<Vec<_>>();
        json!({"width":area.width, "height":area.height, "screens":screens})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnc_core::apple::wire::LayoutDisplay;

    fn screen(id: u32, x: u16, width: u16) -> Screen {
        Screen {
            id,
            x,
            width,
            y: 0,
            height: 2160,
            flags: 0,
            primary: false,
        }
    }

    #[test]
    fn same_size_topology_changes_and_plain_resizes() {
        let mut layout = Layout::default();
        let area = Rect::new(0, 0, 7680, 2160);
        assert!(layout.update(area, false, Some(vec![screen(0, 0, 7680)])));
        assert_eq!(layout.resize_target(), Some(screen(0, 0, 7680)));
        assert!(layout.update(
            area,
            false,
            Some(vec![screen(10, 0, 3840), screen(12, 3840, 3840)])
        ));
        assert_eq!(layout.resize_target(), None);
        assert!(!layout.update(area, false, None));
        assert_eq!(
            layout.payload(area)["screens"][1],
            json!({"id":12,"x":3840,"y":0,"width":3840,"height":2160,"primary":false})
        );
        let smaller = Rect::new(0, 0, 1920, 1080);
        assert!(layout.update(smaller, true, None));
        assert_eq!(
            layout.payload(smaller),
            json!({"width":1920,"height":1080,"screens":[]})
        );
        assert_eq!(layout.resize_target(), None);
    }

    #[test]
    fn malformed_metadata_never_replaces_valid_screens_or_enables_resize() {
        let mut layout = Layout::default();
        let area = Rect::new(0, 0, 7680, 2160);
        let left = screen(1, 0, 3840);
        layout.update(area, false, Some(vec![left, screen(2, 3840, 3840)]));
        let initial = layout.payload(area);
        for bad in [
            screen(1, 3840, 3840),
            screen(2, 3840, 0),
            screen(2, 3839, 3840),
            screen(2, 3841, 3840),
            screen(2, u16::MAX, 2),
        ] {
            layout.update(area, false, Some(vec![left, bad]));
            assert_eq!(layout.payload(area), initial);
            assert_eq!(layout.resize_target(), None);
        }
    }

    #[test]
    fn mac_bounds_are_translated_and_only_used_at_the_matching_pixel_scale() {
        let area = Rect::new(0, 0, 7680, 2160);
        let mut layout = Layout::default();
        let mac = DisplayLayout {
            version: 1,
            leading: None,
            displays: vec![
                LayoutDisplay {
                    id: 11,
                    flags: 0,
                    global: Rect::new((-1920i16) as u16, 0, 1920, 1080),
                    scaled: Rect::new((-3840i16) as u16, 0, 3840, 2160),
                },
                LayoutDisplay {
                    id: 12,
                    flags: 1,
                    global: Rect::new(0, 0, 1920, 1080),
                    scaled: Rect::new(0, 0, 3840, 2160),
                },
            ],
        };
        layout.update(area, false, Some(vec![screen(1, 0, 7680)]));
        assert!(!layout.apple(Rect::new(0, 0, 3840, 2160), &mac));
        assert!(layout.apple(area, &mac));
        assert_eq!(layout.resize_target(), None);
        assert_eq!(
            layout.payload(area)["screens"][1],
            json!({"id":12,"x":3840,"y":0,"width":3840,"height":2160,"primary":true})
        );
        layout.update(
            area,
            false,
            Some(vec![screen(5, 0, 3840), screen(8, 3840, 3840)]),
        );
        let screens = layout.payload(area);
        assert_eq!(screens["screens"][1]["id"], 8);
        assert_eq!(screens["screens"][1]["primary"], true);
    }
}
