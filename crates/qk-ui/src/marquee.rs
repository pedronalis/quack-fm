//! The selection rectangle: a drag that starts on empty space marks every
//! item it touches. Its start is kept in content coordinates, so the band
//! stays anchored while the view scrolls under it.

use std::collections::BTreeSet;

use egui::{CornerRadius, Id, PointerButton, Pos2, Rect, Response, Stroke, StrokeKind, Ui, Vec2, pos2};

use crate::theme::Palette;

/// The items under the band this frame. `started` is true on the frame the
/// drag (or a plain click on empty space) began: the app keeps what was
/// selected then, when Ctrl adds to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Band {
    pub items: BTreeSet<usize>,
    pub started: bool,
}

/// Where a scroll area shows its content: the rect on screen and how far it
/// is scrolled. Content coordinates start at the rect's corner.
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    pub rect: Rect,
    pub offset: Vec2,
}

impl Viewport {
    pub fn to_content(&self, p: Pos2) -> Pos2 {
        pos2(p.x - self.rect.min.x + self.offset.x, p.y - self.rect.min.y + self.offset.y)
    }

    pub fn to_screen(&self, p: Pos2) -> Pos2 {
        pos2(p.x + self.rect.min.x - self.offset.x, p.y + self.rect.min.y - self.offset.y)
    }
}

/// Distance from the view's edge where the band starts scrolling it.
const EDGE: f32 = 28.0;
/// Most the view scrolls in one frame, at the edge or past it.
const STEP: f32 = 18.0;

/// Follows the band of `background` (a response that senses drags, made
/// before the items so they win their own clicks). `hits` gets the band in
/// content coordinates and answers the items it touches.
pub fn track(
    ui: &Ui,
    palette: &Palette,
    id: Id,
    background: &Response,
    view: Viewport,
    hits: impl Fn(Rect) -> BTreeSet<usize>,
) -> Option<Band> {
    let origin_id = id.with("origin");
    // Read before acting: no ctx call happens inside an input closure.
    let press = ui.input(|i| i.pointer.press_origin());
    let started = background.drag_started_by(PointerButton::Primary);
    if started {
        if let Some(press) = press {
            ui.data_mut(|d| d.insert_temp(origin_id, view.to_content(press)));
        }
    }
    let origin: Option<Pos2> = ui.data(|d| d.get_temp(origin_id));
    if background.drag_stopped() {
        ui.data_mut(|d| d.remove::<Pos2>(origin_id));
    }
    if background.clicked() {
        // A click on empty space: nothing under it.
        return Some(Band { items: BTreeSet::new(), started: true });
    }
    let origin = origin?;
    if !(started || background.dragged_by(PointerButton::Primary)) {
        return None;
    }
    let pointer = background.interact_pointer_pos()?;
    let band = Rect::from_two_pos(origin, view.to_content(pointer));
    let items = hits(band);

    let screen = Rect::from_two_pos(view.to_screen(band.min), view.to_screen(band.max));
    let painter = ui.painter().with_clip_rect(view.rect);
    painter.rect(
        screen,
        CornerRadius::same(2),
        palette.selection.gamma_multiply(0.8),
        Stroke::new(palette.hairline(), palette.text_tertiary),
        StrokeKind::Inside,
    );

    // Near or past an edge the view scrolls on, also while the mouse holds still.
    let push = |low: f32, high: f32, at: f32| {
        if at < low + EDGE {
            -((low + EDGE - at) / EDGE).min(1.0) * STEP
        } else if at > high - EDGE {
            ((at - (high - EDGE)) / EDGE).min(1.0) * STEP
        } else {
            0.0
        }
    };
    let delta = Vec2::new(
        push(view.rect.left(), view.rect.right(), pointer.x),
        push(view.rect.top(), view.rect.bottom(), pointer.y),
    );
    if delta != Vec2::ZERO {
        ui.data_mut(|d| d.insert_temp(id.with("scroll"), (view.offset + delta).max(Vec2::ZERO)));
        ui.ctx().request_repaint();
    }
    Some(Band { items, started })
}

/// The offset the band asked its view to scroll to, once.
pub fn take_scroll(ui: &Ui, id: Id) -> Option<Vec2> {
    ui.data_mut(|d| d.remove_temp::<Vec2>(id.with("scroll")))
}

/// Rows `0..count` of height `h` stacked from content y = `top`, touched by `band`.
pub fn rows(band: Rect, top: f32, h: f32, count: usize) -> BTreeSet<usize> {
    let (low, high) = (band.min.y - top, band.max.y - top);
    if count == 0 || high < 0.0 || low >= h * count as f32 {
        return BTreeSet::new();
    }
    let first = (low.max(0.0) / h) as usize;
    let last = ((high / h) as usize).min(count - 1);
    (first..=last).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_touched_by_a_band() {
        let band = |y0: f32, y1: f32| Rect::from_min_max(pos2(0.0, y0), pos2(10.0, y1));
        assert_eq!(rows(band(5.0, 25.0), 0.0, 10.0, 5), [0, 1, 2].into());
        assert_eq!(rows(band(-50.0, 3.0), 0.0, 10.0, 5), [0].into());
        assert_eq!(rows(band(35.0, 400.0), 0.0, 10.0, 5), [3, 4].into());
        assert!(rows(band(60.0, 90.0), 0.0, 10.0, 5).is_empty());
        assert!(rows(band(-9.0, -1.0), 0.0, 10.0, 5).is_empty());
        // Rows that start below a header.
        assert_eq!(rows(band(18.0, 19.0), 18.0, 10.0, 5), [0].into());
        assert!(rows(band(0.0, 5.0), 0.0, 10.0, 0).is_empty());
    }
}
