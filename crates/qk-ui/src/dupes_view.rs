//! Find duplicates: each group of equal files, the copies to move to the
//! trash marked, the oldest one kept.

use std::collections::HashSet;
use std::path::PathBuf;

use egui::{CornerRadius, Rect, Sense, Ui, Vec2, pos2, vec2};
use qk_core::dupes::DupeGroup;
use qk_core::{EntryKind, format_size};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::theme::Palette;

pub struct DupesView<'a> {
    /// The folder searched, by name.
    pub place: &'a str,
    /// `None` while searching.
    pub groups: Option<&'a [DupeGroup]>,
    pub marked: &'a HashSet<PathBuf>,
    /// Files looked at so far.
    pub seen: u64,
    /// Bytes read so far, comparing contents.
    pub read: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DupesAction {
    Toggle(PathBuf),
    KeepOldest,
    KeepNewest,
    Trash,
}

const PAD_X: f32 = 22.0;
const HEAD_H: f32 = 36.0;
const GAP: f32 = 18.0;

pub fn show(ui: &mut Ui, palette: &Palette, view: &DupesView) -> Option<DupesAction> {
    let full = ui.max_rect();
    let inner = Rect::from_min_max(pos2(full.left() + PAD_X, full.top() + 18.0), pos2(full.right() - PAD_X, full.bottom()));
    let mut action = None;

    let Some(groups) = view.groups else {
        let text = match view.read {
            0 => trf!("Searching… {}", "Procurando… {}", crate::status_bar::files(view.seen as usize)),
            read => trf!("Comparing… {}", "Comparando… {}", format_size(read)),
        };
        let line = Rect::from_center_size(inner.center(), vec2(inner.width(), 24.0));
        deco::label_center(ui, line, &text, palette.medium_font(15.0), palette.text_tertiary);
        return None;
    };
    if groups.is_empty() {
        let line = Rect::from_center_size(inner.center(), vec2(inner.width(), 24.0));
        deco::label_center(ui, line, tr!("No duplicate files", "Nenhum arquivo repetido"), palette.medium_font(15.0), palette.text);
        return None;
    }

    // Head: how many groups, the space they repeat, selection pills and the one action.
    let head = Rect::from_min_size(inner.min, vec2(inner.width(), 34.0)).shrink2(vec2(12.0, 0.0));
    let count = if groups.len() == 1 { tr!("1 group", "1 grupo").to_string() } else { trf!("{} groups", "{} grupos", groups.len()) };
    let wasted: u64 = groups.iter().map(DupeGroup::wasted).sum();
    let drawn = deco::label_in(ui, head, &count, palette.medium_font(13.0), palette.text);
    let rest = Rect::from_min_max(pos2(drawn.right() + 12.0, head.top()), head.max);
    let mut right_edge = head.right();
    if !view.marked.is_empty() {
        let label = trf!("Move {} to Trash", "Mover {} para a Lixeira", view.marked.len());
        let text_w = deco::line(ui, &label, palette.medium_font(13.0), palette.text, 300.0).size().x;
        let rect = Rect::from_min_max(pos2(right_edge - text_w - 50.0, head.top()), pos2(right_edge, head.bottom()));
        let response = deco::wide_button_icon(ui, palette, rect, "quack-dupes-trash", Some(Icon::Trash), &label, "", true, true);
        if response.clicked() {
            action = Some(DupesAction::Trash);
        }
        right_edge = rect.left() - 8.0;
    }
    for (salt, label, act) in [
        ("quack-dupes-newest", tr!("Keep newest", "Manter mais novo"), DupesAction::KeepNewest),
        ("quack-dupes-oldest", tr!("Keep oldest", "Manter mais antigo"), DupesAction::KeepOldest),
    ] {
        let w = deco::line(ui, label, palette.text_font(12.0), palette.text_secondary, 220.0).size().x + 20.0;
        let pill = Rect::from_min_max(pos2(right_edge - w, head.top() + 3.0), pos2(right_edge, head.bottom() - 3.0));
        if pill.left() > drawn.right() + 160.0 {
            let resp = ui.interact(pill, egui::Id::unique(salt), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
            let bg = if resp.hovered() { palette.hover } else { palette.raised };
            ui.painter().rect_filled(pill, CornerRadius::same(7), bg);
            ui.painter().rect_stroke(pill, CornerRadius::same(7), egui::Stroke::new(palette.hairline(), palette.separator_strong), egui::StrokeKind::Inside);
            deco::label_center(ui, pill, label, palette.text_font(12.0), if resp.hovered() { palette.text } else { palette.text_secondary });
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                action = Some(act);
            }
            right_edge = pill.left() - 6.0;
        }
    }
    let summary_rect = Rect::from_min_max(rest.min, pos2(right_edge - 8.0, rest.bottom()));
    deco::label_in(ui, summary_rect, &trf!("{} of duplicates in {}", "{} repetidos em {}", format_size(wasted), view.place), palette.text_font(12.0), palette.text_tertiary);

    // The groups scroll; only the ones in view are drawn.
    let row_h = palette.m.row_h;
    let body = Rect::from_min_max(pos2(inner.left(), head.bottom() - 4.0), inner.max);
    let cache_id = egui::Id::unique(("quack-dupes-layout", ui.ctx().viewport_id()));
    let key = (groups.as_ptr() as usize, groups.len(), row_h.to_bits());
    let (total_h, offsets): (f32, std::sync::Arc<Vec<(f32, f32)>>) = ui.ctx().data_mut(|d| {
        type CachedLayout = ((usize, usize, u32), f32, std::sync::Arc<Vec<(f32, f32)>>);
        if let Some((k, total, offsets)) = d.get_temp::<CachedLayout>(cache_id) {
            if k == key {
                return (total, offsets);
            }
        }
        let mut offsets = Vec::with_capacity(groups.len());
        let mut top = 0.0f32;
        for g in groups {
            let h = GAP + HEAD_H + g.files.len() as f32 * row_h;
            offsets.push((top, h));
            top += h;
        }
        let offsets = std::sync::Arc::new(offsets);
        d.insert_temp(cache_id, (key, top, std::sync::Arc::clone(&offsets)));
        (top, offsets)
    });
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
    egui::ScrollArea::vertical().id_salt("quack-dupes").auto_shrink([false, false]).show_viewport(&mut child, |ui, viewport| {
        let (area, _) = ui.allocate_exact_size(vec2(body.width(), total_h + 20.0), Sense::hover());
        for (group, &(offset, height)) in groups.iter().zip(offsets.iter()) {
            let rect = Rect::from_min_size(pos2(area.left(), area.top() + offset), vec2(area.width(), height));
            if rect.bottom() < area.top() + viewport.top() || rect.top() > area.top() + viewport.bottom() {
                continue;
            }
            if let Some(toggled) = group_rows(ui, palette, rect, group, view.marked) {
                action = Some(DupesAction::Toggle(toggled));
            }
        }
    });
    action
}

/// A group's head and its files; returns the file clicked.
fn group_rows(ui: &Ui, palette: &Palette, rect: Rect, group: &DupeGroup, marked: &HashSet<PathBuf>) -> Option<PathBuf> {
    let head = Rect::from_min_size(pos2(rect.left(), rect.top() + GAP), vec2(rect.width(), HEAD_H));
    let painter = ui.painter();
    deco::rule(painter, pos2(head.left(), head.bottom() - 0.5), pos2(head.right(), head.bottom() - 0.5), palette.separator, palette);
    let name = group.files[0].0.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let art = Rect::from_center_size(pos2(head.left() + 12.0 + 9.0, head.center().y), Vec2::splat(18.0));
    crate::art::paint(painter, art, crate::art::for_name(&name, EntryKind::File));
    let text = Rect::from_min_max(pos2(art.right() + 12.0, head.top()), pos2(head.right() - 12.0, head.bottom()));
    let drawn = deco::label_in(ui, text, &name, palette.medium_font(13.0), palette.text);
    let copies = trf!("{} copies · {} each", "{} cópias · {} cada", group.files.len(), format_size(group.size));
    let rest = Rect::from_min_max(pos2(drawn.right() + 12.0, head.top()), text.max);
    deco::label_in(ui, rest, &copies, palette.text_font(12.0), palette.text_tertiary);

    let mut clicked = None;
    for (index, (path, mtime)) in group.files.iter().enumerate() {
        let row = Rect::from_min_size(pos2(rect.left(), head.bottom() + index as f32 * palette.m.row_h), vec2(rect.width(), palette.m.row_h));
        let response = ui.interact(row, egui::Id::unique(("quack-dupe", path)), Sense::click());
        if let Some(fill) = deco::hover_fill(ui, palette, response.id, response.hovered()) {
            ui.painter().rect_filled(row, CornerRadius::same(6), fill);
        }
        let painter = ui.painter();
        deco::rule(painter, pos2(row.left(), row.bottom() - 0.5), pos2(row.right(), row.bottom() - 0.5), palette.separator, palette);
        let on = marked.contains(path);
        check_box(painter, palette, pos2(row.left() + 42.0 + 7.5, row.center().y), on);
        let date = mtime.map(qk_core::format_relative).unwrap_or_default();
        let right = Rect::from_min_max(pos2(row.left(), row.top()), pos2(row.right() - 12.0, row.bottom()));
        let date_rect = deco::label_right(ui, right, &date, palette.text_font(13.0), palette.text_tertiary);
        let text = Rect::from_min_max(pos2(row.left() + 42.0 + 15.0 + 14.0, row.top()), pos2(date_rect.left() - 14.0, row.bottom()));
        let color = if on { palette.text_secondary } else { palette.text };
        deco::label_in(ui, text, &crate::preview::home_relative(path), palette.text_font(13.0), color);
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            clicked = Some(path.clone());
        }
    }
    clicked
}

/// A 15-point check box centred at `center`.
fn check_box(painter: &egui::Painter, palette: &Palette, center: egui::Pos2, on: bool) {
    let rect = Rect::from_center_size(center, Vec2::splat(15.0));
    if on {
        painter.rect_filled(rect, CornerRadius::same(4), palette.text);
        paint(painter, rect.shrink(1.5), Icon::Check, palette.content);
    } else {
        painter.rect_stroke(rect, CornerRadius::same(4), egui::Stroke::new(palette.hairline(), palette.separator_strong), egui::StrokeKind::Inside);
    }
}
