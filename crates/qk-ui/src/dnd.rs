//! Dragging files inside the app: what is carried, the folder it is dropped
//! on, and the marker that follows the pointer.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{
    CornerRadius, DragAndDrop, Id, LayerId, Order, Rect, Response, Stroke, StrokeKind, Ui, pos2, vec2,
};

use qk_core::{Entry, EntryKind};

use crate::deco;
use crate::theme::Palette;
use crate::thumbs::{self, ThumbCache};

/// The items under the pointer while dragging.
pub struct Carried {
    pub paths: Vec<PathBuf>,
    /// Drawn in the marker.
    pub first: Entry,
    membership: HashSet<PathBuf>,
}

/// Items let go on a folder; the app moves them there, or copies with Ctrl.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    pub paths: Vec<PathBuf>,
    pub target: PathBuf,
}

/// Starts carrying when a drag begins on item `index` (its response must
/// sense drags): the whole selection when the item is part of it, else the item.
fn source(response: &Response, entries: &[Entry], marked: &BTreeSet<usize>, index: usize) {
    if !response.drag_started_by(egui::PointerButton::Primary) {
        return;
    }
    let Some(first) = entries.get(index) else { return };
    let paths: Vec<PathBuf> = if marked.contains(&index) {
        marked.iter().filter_map(|&i| entries.get(i)).map(|e| e.path.clone()).collect()
    } else {
        vec![first.path.clone()]
    };
    DragAndDrop::set_payload(&response.ctx, Carried { membership: paths.iter().cloned().collect(), paths, first: first.clone() });
}

/// Whether `folder` can take what is carried: never into itself or below it.
pub fn takes(folder: &Path, paths: &[PathBuf]) -> bool {
    paths.iter().all(|p| p != folder && !folder.starts_with(p))
}

/// A folder item as a drop target: whether something it takes hovers it now,
/// and what was let go on it.
fn target(response: &Response, entry: &Entry) -> (bool, Option<Dropped>) {
    if entry.kind != EntryKind::Dir {
        return (false, None);
    }
    let hovering = response.dnd_hover_payload::<Carried>().is_some_and(|c| takes(&entry.path, &c.paths));
    let dropped = response
        .dnd_release_payload::<Carried>()
        .filter(|c| takes(&entry.path, &c.paths))
        .map(|c| Dropped { paths: c.paths.clone(), target: entry.path.clone() });
    (hovering, dropped)
}

pub fn carried(ctx: &egui::Context) -> Option<Arc<Carried>> {
    DragAndDrop::payload::<Carried>(ctx)
}

/// Whether `path` is being dragged: its item is drawn faded.
pub fn is_carried(ctx: &egui::Context, path: &Path) -> bool {
    carried(ctx).is_some_and(|c| c.membership.contains(path))
}

fn cut_key() -> Id {
    Id::unique("quack-cut")
}

/// The items cut to the clipboard and not pasted yet, in every window.
pub fn set_cut(ctx: &egui::Context, paths: Option<Arc<HashSet<PathBuf>>>) {
    ctx.data_mut(|d| match paths {
        Some(paths) => {
            d.insert_temp(cut_key(), paths);
        }
        None => d.remove::<Arc<HashSet<PathBuf>>>(cut_key()),
    });
}

/// Whether `path` waits in the clipboard to be moved: its icon and name are
/// drawn faded.
pub fn is_cut(ctx: &egui::Context, path: &Path) -> bool {
    ctx.data(|d| d.get_temp::<Arc<HashSet<PathBuf>>>(cut_key())).is_some_and(|cut| cut.contains(path))
}

/// How long carried or cut items take to fade, and to come back.
const FADE_SECS: f32 = 0.12;

/// One item of a view as drag source and drop target. While it is carried
/// the item draws faded until [`DragItem::end`].
pub struct DragItem {
    /// Something this folder takes hovers it.
    pub here: bool,
    pub dropped: Option<Dropped>,
    opacity: f32,
    /// What the icon and the name are drawn with: less than the rest of the
    /// item while it is cut.
    faint: f32,
}

/// Wires item `index` (its response must sense drags) for dragging and,
/// when it is a folder, for dropping.
pub fn item(
    ui: &mut Ui,
    palette: &Palette,
    response: &Response,
    entries: &[Entry],
    marked: &BTreeSet<usize>,
    index: usize,
) -> DragItem {
    if let Some(entry) = entries.get(index).filter(|e| e.kind == EntryKind::Dir) {
        external_region(ui, response.rect, &entry.path, true);
    }
    source(response, entries, marked, index);
    let (here, dropped) = entries.get(index).map_or((false, None), |entry| target(response, entry));
    let opacity = ui.opacity();
    let mut faint = opacity;
    if let Some(entry) = entries.get(index) {
        // Eased, so a large selection does not go dim in one frame.
        let fade = |what: &str, on: bool| {
            let t = deco::ease(ui, ui.scope_id().with((what, &entry.path)), on, FADE_SECS);
            1.0 + (palette.m.dragged_opacity - 1.0) * t
        };
        let carried = fade("quack-carried", is_carried(ui.ctx(), &entry.path));
        let cut = fade("quack-cut", is_cut(ui.ctx(), &entry.path));
        ui.multiply_opacity(carried);
        faint *= carried.min(cut);
    }
    DragItem { here, dropped, opacity, faint }
}

impl DragItem {
    /// The ring around a folder that would take the drop; drawn over the
    /// item's own background.
    pub fn ring(&self, painter: &egui::Painter, palette: &Palette, rect: Rect, radius: u8) {
        if self.here {
            painter.rect_filled(rect, CornerRadius::same(radius), palette.hover);
            painter.rect_stroke(
                rect,
                CornerRadius::same(radius),
                Stroke::new(palette.m.drop_ring, palette.text),
                StrokeKind::Inside,
            );
        }
    }

    /// Draws the item's icon or name: faded while the item is cut.
    pub fn faint<R>(&self, ui: &mut Ui, draw: impl FnOnce(&mut Ui) -> R) -> R {
        let around = ui.opacity();
        ui.set_opacity(self.faint);
        let drawn = draw(ui);
        ui.set_opacity(around);
        drawn
    }

    /// Back to full opacity for what follows the item.
    pub fn end(&self, ui: &mut Ui) {
        ui.set_opacity(self.opacity);
    }
}

/// The ring on a place outside the views (a favorite, a tab) that would
/// take the drop; drawn over what the place already painted.
pub fn drop_ring(painter: &egui::Painter, palette: &Palette, rect: Rect, radius: u8) {
    painter.rect_stroke(rect, CornerRadius::same(radius), Stroke::new(palette.m.drop_ring, palette.text), StrokeKind::Inside);
}

/// Returns `true` once when `hovering` stays true for at least `secs`.
/// Resets as soon as `hovering` turns false.
pub fn spring_hover(ui: &Ui, id: Id, hovering: bool, secs: f64) -> bool {
    let key = id.with(("quack-spring", ui.ctx().viewport_id()));
    let now = ui.input(|i| i.time);
    let frame = ui.ctx().cumulative_frame_nr();
    if !hovering {
        ui.ctx().data_mut(|d| d.remove::<(f64, bool, u64)>(key));
        return false;
    }
    let (mut started, mut fired, last_frame) =
        ui.ctx().data(|d| d.get_temp::<(f64, bool, u64)>(key)).unwrap_or((now, false, frame));
    if frame > last_frame.saturating_add(1) {
        started = now;
        fired = false;
    }
    if fired {
        ui.ctx().data_mut(|d| d.insert_temp(key, (started, true, frame)));
        return false;
    }
    let elapsed = now - started;
    if elapsed >= secs {
        ui.ctx().data_mut(|d| d.insert_temp(key, (started, true, frame)));
        return true;
    }
    ui.ctx().data_mut(|d| d.insert_temp(key, (started, false, frame)));
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(((secs - elapsed) * 1000.0).clamp(16.0, 100.0) as u64));
    false
}

/// The card under the pointer: the first item's picture, a count badge for
/// multiple items, and a `+` badge when Ctrl is held (copy).
pub fn marker(ctx: &egui::Context, palette: &Palette, thumbs: &mut ThumbCache) {
    let Some(carried) = carried(ctx) else { return };
    let (pointer, copy) = ctx.input(|i| (i.pointer.hover_pos(), i.modifiers.ctrl || i.modifiers.command));
    let Some(pointer) = pointer else { return };
    let m = &palette.m;
    let bounds = ctx.content_rect().shrink(8.0);
    let mut origin = pos2(pointer.x + 10.0, pointer.y + 10.0);
    if bounds.width() > m.drag_card {
        origin.x = origin.x.clamp(bounds.left(), bounds.right() - m.drag_card);
    }
    if bounds.height() > m.drag_card {
        origin.y = origin.y.clamp(bounds.top(), bounds.bottom() - m.drag_card);
    }
    let card = Rect::from_min_size(origin, vec2(m.drag_card, m.drag_card));
    let layer = LayerId::new(Order::Tooltip, Id::unique("quack-drag-marker"));
    let painter = ctx.layer_painter(layer);
    painter.add(deco::float_shadow(palette, 8, 24).as_shape(card, CornerRadius::same(m.item_radius + 2)));
    painter.rect_filled(card, CornerRadius::same(m.item_radius + 2), palette.floating);
    painter.rect_stroke(
        card,
        CornerRadius::same(m.item_radius + 2),
        Stroke::new(m.rule, palette.separator_strong),
        StrokeKind::Inside,
    );
    let art = card.shrink(m.drag_inset);
    let ui = egui::Ui::new(
        ctx.clone(),
        Id::unique("quack-drag-marker-ui"),
        egui::UiBuilder::new().layer_id(layer).max_rect(card),
    );
    let entry = &carried.first;
    if entry.kind == EntryKind::Dir || !thumbs::paint(&ui, palette, thumbs, entry, art, false) {
        crate::art::paint_entry(&painter, art, entry);
    }
    let count = carried.paths.len();
    if count > 1 {
        let center = pos2(card.right() - 2.0, card.top() + 2.0);
        let text = count.to_string();
        let galley = deco::line(&ui, &text, palette.medium_font(11.5), palette.primary_text, 60.0);
        let r = (galley.size().x * 0.5 + 6.0).max(m.drag_badge_r);
        painter.circle_filled(center, r, palette.primary_fill);
        painter.galley(center - galley.size() * 0.5, galley, palette.primary_text);
    }
    if copy {
        let center = pos2(card.right() - 2.0, card.bottom() - 2.0);
        painter.circle_filled(center, m.drag_badge_r, palette.primary_fill);
        crate::icons::paint(
            &painter,
            Rect::from_center_size(center, vec2(11.0, 11.0)),
            crate::icons::Icon::Plus,
            palette.primary_text,
        );
    }
}


/// One visible destination; folder rows take precedence over their view.
#[derive(Clone, Debug)]
pub struct DropTarget {
    pub rect: Rect,
    pub path: PathBuf,
    pub folder: bool,
}

pub fn choose_target(targets: &[DropTarget], pos: egui::Pos2, fallback: &Path) -> PathBuf {
    targets.iter().filter(|t| t.rect.is_positive() && t.rect.contains(pos))
        .max_by_key(|t| t.folder).map_or_else(|| fallback.to_path_buf(), |t| t.path.clone())
}

#[derive(Clone, Default)]
struct ExternalTargets {
    pos: Option<egui::Pos2>,
    targets: Vec<DropTarget>,
}

/// Each window keeps its own drop targets: a drop names the window it landed on.
fn external_id(viewport: egui::ViewportId) -> Id { Id::unique(("quack-external-drop", viewport)) }

/// Keep last frame's hit map until service events have been drained.
pub fn begin_external_frame(ctx: &egui::Context) {
    // The id first: a ctx call inside `data_mut` deadlocks.
    let id = external_id(ctx.viewport_id());
    ctx.data_mut(|d| d.get_temp_mut_or_default::<ExternalTargets>(id).targets.clear());
}

/// Where a drag from outside is over `viewport`; `None` when it left.
pub fn external_motion(ctx: &egui::Context, viewport: egui::ViewportId, pos: Option<egui::Pos2>) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<ExternalTargets>(external_id(viewport)).pos = pos);
}

pub fn external_target(ctx: &egui::Context, viewport: egui::ViewportId, pos: egui::Pos2, fallback: &Path) -> PathBuf {
    ctx.data(|d| d.get_temp::<ExternalTargets>(external_id(viewport)))
        .map_or_else(|| fallback.to_path_buf(), |s| choose_target(&s.targets, pos, fallback))
}

/// Whether `pointer` lies inside the visible (clip-intersected) portion of `rect`.
pub fn drop_hit(ui: &Ui, rect: Rect, pointer: Option<egui::Pos2>) -> bool {
    let visible = rect.intersect(ui.clip_rect());
    visible.is_positive() && pointer.is_some_and(|p| visible.contains(p))
}

/// Register the very same clipped geometry used to draw this destination.
pub fn external_region(ui: &Ui, rect: Rect, path: &Path, folder: bool) {
    let rect = rect.intersect(ui.clip_rect());
    if rect.is_positive() {
        let id = external_id(ui.ctx().viewport_id());
        ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<ExternalTargets>(id)
            .targets.push(DropTarget { rect, path: path.to_path_buf(), folder }));
    }
}

pub fn external_marker(ctx: &egui::Context, palette: &Palette) {
    let id = external_id(ctx.viewport_id());
    let Some(state) = ctx.data(|d| d.get_temp::<ExternalTargets>(id)) else { return };
    let Some(pos) = state.pos else { return };
    let Some(target) = state.targets.iter().filter(|t| t.rect.contains(pos)).max_by_key(|t| t.folder) else { return };
    // Overlay only the ring: names and thumbnails remain legible underneath.
    ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("quack-external-drop-ring")))
        .rect_stroke(target.rect, CornerRadius::same(palette.m.item_radius),
            Stroke::new(palette.m.drop_ring, palette.text), StrokeKind::Inside);
}

#[cfg(test)]
mod external_tests {
    use super::*;

    #[test]
    fn external_drop_prefers_folder_then_column_then_focus_and_ignores_clipped_rows() {
        let region = |x, y, w, h| Rect::from_min_size(pos2(x, y), vec2(w, h));
        let targets = vec![
            DropTarget { rect: region(200.0, 80.0, 200.0, 500.0), path: "/left".into(), folder: false },
            DropTarget { rect: region(400.0, 80.0, 200.0, 500.0), path: "/right".into(), folder: false },
            DropTarget { rect: region(200.0, 100.0, 200.0, 30.0), path: "/left/folder".into(), folder: true },
            DropTarget { rect: region(0.0, 100.0, 180.0, 30.0), path: "/favorite".into(), folder: true },
            DropTarget { rect: region(200.0, 40.0, 200.0, 30.0).intersect(region(200.0, 80.0, 200.0, 500.0)), path: "/hidden".into(), folder: true },
        ];
        for (pos, expected) in [
            (pos2(250.0, 110.0), "/left/folder"),
            (pos2(450.0, 110.0), "/right"),
            (pos2(250.0, 200.0), "/left"),
            (pos2(50.0, 110.0), "/favorite"),
            (pos2(250.0, 50.0), "/focus"),
            (pos2(900.0, 700.0), "/focus"),
        ] {
            assert_eq!(choose_target(&targets, pos, Path::new("/focus")), PathBuf::from(expected));
        }
    }
}
