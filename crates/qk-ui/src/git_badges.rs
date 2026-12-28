//! Optional monochrome Git status badges stored in egui temp data.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{CornerRadius, Painter, Rect, Stroke, StrokeKind, pos2, vec2};

use crate::theme::Palette;

fn key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique((ctx.viewport_id(), "quack-git-badges"))
}

pub fn set(ctx: &egui::Context, map: Arc<HashMap<PathBuf, &'static str>>) {
    ctx.data_mut(|d| d.insert_temp(key(ctx), map));
}

pub fn clear(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Arc<HashMap<PathBuf, &'static str>>>(key(ctx)));
}

pub fn get(ctx: &egui::Context, path: &Path) -> Option<&'static str> {
    ctx.data(|d| d.get_temp::<Arc<HashMap<PathBuf, &'static str>>>(key(ctx)))
        .and_then(|map| map.get(path).copied())
}

/// Width reserved for a badge pill plus gap.
pub const BADGE_SPACE: f32 = 22.0;

/// Paints a subtle monochrome tonal badge (`M`, `A`, `?`, `!`) anchored at `right_center`.
pub fn paint(painter: &Painter, palette: &Palette, right_center: egui::Pos2, symbol: &str) -> Rect {
    let rect = Rect::from_min_size(pos2(right_center.x - 16.0, right_center.y - 8.0), vec2(16.0, 16.0));
    painter.rect_filled(rect, CornerRadius::same(4), palette.raised);
    painter.rect_stroke(rect, CornerRadius::same(4), Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        symbol,
        palette.medium_font(10.0),
        palette.text_secondary,
    );
    rect
}
