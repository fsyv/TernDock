use serde::{Deserialize, Serialize};
use tauri::WebviewWindow;

const WIDTH: f64 = 920.0;
const HEIGHT: f64 = 580.0;
const MIN_WIDTH: f64 = 480.0;
const MIN_HEIGHT: f64 = 320.0;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    fn right(self) -> f64 {
        self.x + self.width
    }
    fn bottom(self) -> f64 {
        self.y + self.height
    }
    fn area(self) -> f64 {
        self.width * self.height
    }

    fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    fn intersection(self, other: Self) -> Self {
        let x = self.x.max(other.x).ceil();
        let y = self.y.max(other.y).ceil();
        Self {
            x,
            y,
            width: self.right().min(other.right()).floor() - x,
            height: self.bottom().min(other.bottom()).floor() - y,
        }
    }

    fn fit(x: f64, y: f64, width: f64, height: f64, work: Self) -> Self {
        let width = width.min(work.width).round();
        let height = height.min(work.height).round();
        Self {
            x: (x.max(work.x).min((work.right() - width).max(work.x)) + 0.5).floor(),
            y: (y.max(work.y).min((work.bottom() - height).max(work.y)) + 0.5).floor(),
            width,
            height,
        }
    }
}

fn place(work: Rect, source: Rect, avoid: Option<Rect>) -> Rect {
    let width = WIDTH.min(work.width);
    let height = HEIGHT.min(work.height);
    let centered = |region: Rect, width: f64, height: f64| {
        Rect::fit(
            region.x + (region.width - width) / 2.0,
            region.y + (region.height - height) / 2.0,
            width,
            height,
            work,
        )
    };
    let Some(avoid) = avoid else {
        return centered(source, width, height);
    };
    let slots = [
        Rect {
            width: avoid.x - source.x,
            ..source
        },
        Rect {
            x: avoid.right(),
            width: source.right() - avoid.right(),
            ..source
        },
        Rect {
            height: avoid.y - source.y,
            ..source
        },
        Rect {
            y: avoid.bottom(),
            height: source.bottom() - avoid.bottom(),
            ..source
        },
    ];
    let mut slot: Option<Rect> = None;
    for candidate in slots.into_iter().map(|slot| slot.intersection(work)) {
        if candidate.width >= MIN_WIDTH
            && candidate.height >= MIN_HEIGHT
            && slot.is_none_or(|existing| candidate.area() > existing.area())
        {
            slot = Some(candidate);
        }
    }
    let Some(slot) = slot else {
        return centered(source, width, height);
    };
    let slot_width = width.min(slot.width);
    let slot_height = height.min(slot.height);
    let in_slot = centered(slot, slot_width, slot_height);
    if !in_slot.intersects(avoid) {
        return in_slot;
    }
    let pinned = Rect::fit(slot.x, slot.y, slot_width, slot_height, work);
    if pinned.intersects(avoid) {
        centered(source, width, height)
    } else {
        pinned
    }
}

pub(super) fn frame(window: &WebviewWindow, avoid: Option<Rect>, zoom: f64) -> Option<Rect> {
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    let position = area.position.to_logical::<f64>(scale);
    let size = area.size.to_logical::<f64>(scale);
    let work = Rect {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    if work.width <= 0.0 || work.height <= 0.0 {
        return None;
    }
    let position = window.inner_position().ok()?.to_logical::<f64>(scale);
    let size = window.inner_size().ok()?.to_logical::<f64>(scale);
    let source = Rect {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    let avoid = avoid
        .filter(|avoid| {
            avoid.x.is_finite()
                && avoid.y.is_finite()
                && (0.0..10000.0).contains(&avoid.width)
                && (0.0..10000.0).contains(&avoid.height)
                && avoid.width > 0.0
                && avoid.height > 0.0
        })
        .map(|avoid| Rect {
            x: source.x + avoid.x * zoom,
            y: source.y + avoid.y * zoom,
            width: avoid.width * zoom,
            height: avoid.height * zoom,
        });
    Some(place(work, source, avoid))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn matches_original_popup_frames() {
        let work = rect(0.0, 0.0, 1440.0, 900.0);
        for (source, panel, expected) in [
            (
                work,
                rect(1000.0, 40.0, 440.0, 860.0),
                rect(40.0, 160.0, 920.0, 580.0),
            ),
            (
                work,
                rect(0.0, 36.0, 420.0, 864.0),
                rect(470.0, 160.0, 920.0, 580.0),
            ),
            (
                work,
                rect(0.0, 620.0, 1440.0, 280.0),
                rect(260.0, 20.0, 920.0, 580.0),
            ),
            (
                rect(-500.0, 0.0, 1440.0, 900.0),
                rect(500.0, 0.0, 440.0, 900.0),
                rect(0.0, 160.0, 500.0, 580.0),
            ),
            (
                rect(-700.0, 20.0, 600.0, 420.0),
                rect(-700.0, 20.0, 600.0, 420.0),
                rect(0.0, 0.0, 920.0, 580.0),
            ),
        ] {
            assert_eq!(place(work, source, Some(panel)), expected);
        }
    }
}
