//! Drag handles that change a width: the sidebar's and the pane's edges, a
//! column's foot, a list column's left edge.

use egui::{CursorIcon, Id, Rangef, Rect, Response, Sense, Ui, pos2};

use crate::theme::Palette;

/// Which side of an edge its handle covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Only the area left of the edge: the content beside it keeps its clicks.
    Left,
    /// Both sides alike.
    Both,
    Right,
}

/// A handle on the vertical edge at `x`, across `span`. Made after what it
/// lies over, so it wins the pointer there.
pub fn edge(ui: &Ui, palette: &Palette, id: Id, x: f32, span: Rangef, side: Side) -> Response {
    let reach = palette.m.grip_reach;
    let (left, right) = match side {
        Side::Left => (x - 2.0 * reach, x),
        Side::Both => (x - reach, x + reach),
        Side::Right => (x, x + 2.0 * reach),
    };
    handle(ui, id, Rect::from_min_max(pos2(left, span.min), pos2(right, span.max)))
}

/// A handle over `rect`, with the resize pointer while it is hovered or held.
pub fn handle(ui: &Ui, id: Id, rect: Rect) -> Response {
    let response = ui.interact(rect, id, Sense::click_and_drag());
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    response
}
