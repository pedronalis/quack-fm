//! Compare panes: each file that differs between the two folders, the
//! side that is newer, and the copy that would make them equal.

use egui::{Rect, Sense, Ui, Vec2, pos2, vec2};
use qk_core::compare::{Direction, DiffRow, Meta};
use qk_core::{EntryKind, format_size};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::theme::Palette;

pub struct CompareView<'a> {
    /// Each side's folder name and where it is.
    pub left: (&'a str, &'a str),
    pub right: (&'a str, &'a str),
    /// `None` while the folders are being read.
    pub rows: Option<&'a [DiffRow]>,
    /// Equal files too, not only the differences.
    pub all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareAction {
    ShowAll(bool),
    /// Copy what is newer on the other side.
    Copy { to_right: bool },
}

const SIDE_W: f32 = 360.0;
const ARROW_W: f32 = 48.0;
const PAD_X: f32 = 22.0;

pub fn show(ui: &mut Ui, palette: &Palette, view: &CompareView) -> Option<CompareAction> {
    let full = ui.max_rect();
    let inner = Rect::from_min_max(pos2(full.left() + PAD_X, full.top() + 18.0), pos2(full.right() - PAD_X, full.bottom()));
    let rows = view.rows.unwrap_or_default();
    let (mut differ, mut to_left, mut to_right) = (0usize, 0usize, 0usize);
    for r in rows {
        match r.dir {
            Direction::Same => {}
            Direction::ToLeft => {
                differ += 1;
                to_left += 1;
            }
            Direction::ToRight => {
                differ += 1;
                to_right += 1;
            }
            Direction::Conflict => differ += 1,
        }
    }
    let mut action = None;

    // Head: the filter, then each side's folder over its column.
    let head = Rect::from_min_size(inner.min, vec2(inner.width(), 40.0)).shrink2(vec2(12.0, 0.0));
    let cols = columns(head);
    let labels = [trf!("Different · {differ}", "Diferentes · {differ}"), trf!("All · {}", "Todos · {}", rows.len())];
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let seg_at = pos2(head.left(), head.bottom() - 30.0);
    if let Some(index) = deco::segmented(ui, palette, seg_at, "quack-compare-filter", &labels, usize::from(view.all)) {
        action = Some(CompareAction::ShowAll(index == 1));
    }
    for ((name, place), rect) in [(view.left, cols.left), (view.right, cols.right)] {
        let top = Rect::from_min_size(pos2(rect.left(), head.top() + 2.0), vec2(rect.width(), 18.0));
        let below = top.translate(vec2(0.0, 20.0));
        deco::label_in(ui, top, name, palette.medium_font(13.0), palette.text);
        deco::label_in(ui, below, place, palette.text_font(12.0), palette.text_tertiary);
    }
    paint(ui.painter(), Rect::from_center_size(pos2(cols.arrow.center().x, head.top() + 21.0), Vec2::splat(15.0)), Icon::Forward, palette.text_tertiary);

    let header = Rect::from_min_size(pos2(inner.left(), head.bottom() + 12.0), vec2(inner.width(), palette.m.list_header_h));
    let hc = columns(header.shrink2(vec2(12.0, 0.0)));
    for (text, rect) in [(tr!("Name", "Nome"), hc.name), (tr!("Left", "Esquerda"), hc.left), (tr!("Right", "Direita"), hc.right)] {
        deco::label_in(ui, rect, text, palette.label_font(), palette.text_tertiary);
    }
    deco::rule(ui.painter(), pos2(header.left(), header.bottom() - 0.5), pos2(header.right(), header.bottom() - 0.5), palette.separator, palette);

    let shown_indices: Option<std::sync::Arc<Vec<usize>>> = if view.all {
        None
    } else {
        let cache_id = egui::Id::unique(("quack-compare-shown", ui.ctx().viewport_id()));
        let key = (rows.as_ptr() as usize, rows.len(), differ);
        Some(ui.ctx().data_mut(|d| {
            type Cached = ((usize, usize, usize), std::sync::Arc<Vec<usize>>);
            if let Some((k, v)) = d.get_temp::<Cached>(cache_id) {
                if k == key {
                    return v;
                }
            }
            let filtered: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| (r.dir != Direction::Same).then_some(i))
                .collect();
            let arc = std::sync::Arc::new(filtered);
            d.insert_temp(cache_id, (key, std::sync::Arc::clone(&arc)));
            arc
        }))
    };
    let shown_len = shown_indices.as_ref().map_or(rows.len(), |v| v.len());
    let foot_h = 34.0;
    let row_h = palette.m.row_h + 4.0;
    // The buttons follow the rows, down to the bottom when the list is long.
    let rows_h = if shown_len == 0 { 120.0 } else { shown_len as f32 * row_h };
    let body_bottom = (header.bottom() + rows_h).min(inner.bottom() - foot_h - 40.0);
    let body = Rect::from_min_max(pos2(inner.left(), header.bottom()), pos2(inner.right(), body_bottom));

    if view.rows.is_none() || shown_len == 0 {
        let text = if view.rows.is_none() { tr!("Comparing…", "Comparando…") } else { tr!("The two folders are identical", "As duas pastas são iguais") };
        let line = Rect::from_center_size(body.center(), vec2(body.width(), 24.0));
        deco::label_center(ui, line, text, palette.medium_font(15.0), if view.rows.is_none() { palette.text_tertiary } else { palette.text });
    } else {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
        child.spacing_mut().item_spacing = Vec2::ZERO;
        egui::ScrollArea::vertical().id_salt("quack-compare-rows").auto_shrink([false, false]).show_rows(&mut child, row_h, shown_len, |ui, range| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for pos in range {
                let row = match &shown_indices {
                    Some(indices) => &rows[indices[pos]],
                    None => &rows[pos],
                };
                let (line, _) = ui.allocate_exact_size(vec2(body.width(), row_h), Sense::hover());
                deco::rule(ui.painter(), pos2(line.left(), line.bottom() - 0.5), pos2(line.right(), line.bottom() - 0.5), palette.separator, palette);
                let c = columns(line.shrink2(vec2(12.0, 0.0)));
                let meta = row.left.or(row.right);
                let kind = if meta.is_some_and(|m| m.is_dir) { EntryKind::Dir } else { EntryKind::File };
                let name = row.rel.to_string_lossy();
                let art = Rect::from_center_size(pos2(c.name.left() + 9.0, line.center().y), Vec2::splat(18.0));
                crate::art::paint(ui.painter(), art, crate::art::for_name(&name, kind));
                let text = Rect::from_min_max(pos2(c.name.left() + 30.0, line.top()), pos2(c.name.right() - 12.0, line.bottom()));
                deco::label_in(ui, text, &name, palette.text_font(13.0), palette.text);
                // The side a copy comes from reads in full; the other is faded.
                let (left_strong, right_strong) = match row.dir {
                    Direction::ToRight => (true, false),
                    Direction::ToLeft => (false, true),
                    _ => (true, true),
                };
                side(ui, palette, c.left, row.left, left_strong);
                side(ui, palette, c.right, row.right, right_strong);
                let icon = match row.dir {
                    Direction::ToRight => Some((Icon::Forward, palette.text_secondary)),
                    Direction::ToLeft => Some((Icon::Back, palette.text_secondary)),
                    Direction::Conflict => Some((Icon::Info, palette.text_tertiary)),
                    Direction::Same => None,
                };
                if let Some((icon, color)) = icon {
                    paint(ui.painter(), Rect::from_center_size(pos2(c.arrow.center().x, line.center().y), Vec2::splat(14.0)), icon, color);
                }
            }
        });
    }

    // The two copies, the larger one as the main button.
    let foot = Rect::from_min_size(pos2(inner.left() + 12.0, body.bottom() + 20.0), vec2(inner.width() - 24.0, foot_h));
    let mut right = foot.right();
    let buttons = [(true, to_right, Icon::Forward, tr!("right", "direita")), (false, to_left, Icon::Back, tr!("left", "esquerda"))];
    for (towards_right, count, icon, word) in buttons {
        if count == 0 {
            continue;
        }
        let label = trf!("Copy {count} to the {word}", "Copiar {count} para a {word}");
        let text_w = deco::line(ui, &label, palette.medium_font(13.0), palette.text, 300.0).size().x;
        let rect = Rect::from_min_max(pos2(right - text_w - 28.0 - 22.0, foot.top()), pos2(right, foot.bottom()));
        let primary = towards_right == (to_right >= to_left);
        let response = deco::wide_button_icon(ui, palette, rect, &label, Some(icon), &label, "", primary, true);
        if response.clicked() {
            action = Some(CompareAction::Copy { to_right: towards_right });
        }
        right = rect.left() - 8.0;
    }
    action
}

struct Cols {
    name: Rect,
    left: Rect,
    arrow: Rect,
    right: Rect,
}

/// Name, then the left side, the arrow and the right side at fixed widths
/// (narrower when the window is).
fn columns(row: Rect) -> Cols {
    let side = SIDE_W.min((row.width() - ARROW_W) * 0.3);
    let right = Rect::from_min_max(pos2(row.right() - side, row.top()), row.max);
    let arrow = Rect::from_min_max(pos2(right.left() - ARROW_W, row.top()), pos2(right.left(), row.bottom()));
    let left = Rect::from_min_max(pos2(arrow.left() - side, row.top()), pos2(arrow.left(), row.bottom()));
    let name = Rect::from_min_max(row.min, pos2(left.left(), row.bottom()));
    Cols { name, left, arrow, right }
}

/// Compact side-by-side comparison table for exactly two selected items in
/// the preview pane (size, date, kind).
pub fn two_files(
    ui: &mut Ui,
    palette: &Palette,
    a: &qk_core::Entry,
    b: &qk_core::Entry,
    body: Rect,
    y: &mut f32,
) {
    let row_h = 26.0;
    let label_w = 72.0;
    let half = ((body.width() - label_w) * 0.5).max(40.0);
    let col_a = |top: f32| Rect::from_min_size(pos2(body.left() + label_w, top), vec2(half - 6.0, row_h));
    let col_b = |top: f32| Rect::from_min_size(pos2(body.left() + label_w + half, top), vec2(half, row_h));
    let col_l = |top: f32| Rect::from_min_size(pos2(body.left(), top), vec2(label_w - 6.0, row_h));

    deco::label_in(ui, col_l(*y), tr!("Field", "Campo"), palette.label_font(), palette.text_tertiary);
    deco::label_middle_in(ui, col_a(*y), &a.display_name(), palette.medium_font(12.0), palette.text);
    deco::label_middle_in(ui, col_b(*y), &b.display_name(), palette.medium_font(12.0), palette.text);
    *y += row_h;
    deco::rule(ui.painter(), pos2(body.left(), *y - 0.5), pos2(body.right(), *y - 0.5), palette.separator, palette);

    let size_diff = match (a.is_dir() || b.is_dir(), a.size, b.size) {
        (true, _, _) => (None, None),
        (false, Some(sa), Some(sb)) if sa > sb => (Some(true), Some(false)),
        (false, Some(sa), Some(sb)) if sb > sa => (Some(false), Some(true)),
        (false, Some(_), Some(_)) => (Some(true), Some(true)),
        _ => (None, None),
    };
    let mtime_diff = match (a.mtime, b.mtime) {
        (Some(ma), Some(mb)) if ma > mb => (Some(true), Some(false)),
        (Some(ma), Some(mb)) if mb > ma => (Some(false), Some(true)),
        (Some(_), Some(_)) => (Some(true), Some(true)),
        _ => (None, None),
    };
    let rows = [
        (
            tr!("Type", "Tipo"),
            qk_core::kind_label(a).to_string(),
            qk_core::kind_label(b).to_string(),
            (None, None),
        ),
        (
            tr!("Size", "Tamanho"),
            if a.is_dir() { tr!("Folder", "Pasta").to_string() } else { a.size.map_or_else(|| "—".to_string(), format_size) },
            if b.is_dir() { tr!("Folder", "Pasta").to_string() } else { b.size.map_or_else(|| "—".to_string(), format_size) },
            size_diff,
        ),
        (
            tr!("Modified", "Modificado"),
            a.mtime.map_or_else(|| "—".to_string(), qk_core::format_relative),
            b.mtime.map_or_else(|| "—".to_string(), qk_core::format_relative),
            mtime_diff,
        ),
    ];
    for (label, va, vb, (sa, sb)) in rows {
        deco::label_in(ui, col_l(*y), label, palette.text_font(11.5), palette.text_tertiary);
        let ca = if sa == Some(true) { palette.text } else { palette.text_secondary };
        let cb = if sb == Some(true) { palette.text } else { palette.text_secondary };
        deco::label_in(ui, col_a(*y), &va, palette.text_font(12.0), ca);
        deco::label_in(ui, col_b(*y), &vb, palette.text_font(12.0), cb);
        *y += row_h;
        deco::rule(ui.painter(), pos2(body.left(), *y - 0.5), pos2(body.right(), *y - 0.5), palette.separator, palette);
    }
}

/// "413 KB · 19/10/2026", or a dash when the side has nothing there.
fn side(ui: &Ui, palette: &Palette, rect: Rect, meta: Option<Meta>, strong: bool) {
    let text = match meta {
        None => "—".to_string(),
        Some(meta) => {
            let size = if meta.is_dir { tr!("Folder", "Pasta").to_string() } else { format_size(meta.size) };
            let date = meta.mtime.map(qk_core::format_relative);
            date.map_or(size.clone(), |d| format!("{size} · {d}"))
        }
    };
    let color = if strong && meta.is_some() { palette.text } else { palette.text_tertiary };
    deco::label_in(ui, rect, &text, palette.text_font(13.0), color);
}
