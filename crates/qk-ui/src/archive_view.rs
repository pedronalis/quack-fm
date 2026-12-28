//! What an archive or a torrent holds, drawn as a tree with sizes, collapsible
//! folders, and optional selective extraction checkboxes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use egui::{CornerRadius, CursorIcon, Id, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::format_size;

use crate::deco;
use crate::icons::{Icon, paint};
use crate::preview_cache::ArchiveEntry;
use crate::theme::Palette;

/// Height of one row, and the step of each level in.
const ROW_H: f32 = 26.0;
const INDENT: f32 = 18.0;

#[derive(Clone, Debug, Default)]
pub struct ArchiveViewState {
    pub collapsed: HashSet<String>,
    pub checked: HashSet<String>,
    cache_entries_ptr: usize,
    cache_entries_len: usize,
    cache_gen: u64,
    state_gen: u64,
    visible: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveAction {
    ExtractSelected(Vec<PathBuf>),
}

/// As many of the entries as fit in `rect` (the pane).
pub fn tree_fit(ui: &Ui, palette: &Palette, entries: &[ArchiveEntry], rect: Rect) {
    let fit = (rect.height() / ROW_H).floor() as usize;
    for (i, entry) in entries.iter().take(fit).enumerate() {
        let row = Rect::from_min_size(pos2(rect.left(), rect.top() + i as f32 * ROW_H), vec2(rect.width(), ROW_H));
        draw_row(ui, palette, entry, row, false, false, false, false);
    }
}

/// All the entries in a scroll area inside `rect` (Quick Look), with
/// collapsible folders, optional checkboxes, and an "Extract selected" button.
pub fn tree(
    ui: &mut Ui,
    palette: &Palette,
    entries: &[ArchiveEntry],
    rect: Rect,
    id: &str,
    source_path: &Path,
    selectable: bool,
) -> Option<ArchiveAction> {
    let state_id = Id::unique(("quack-archive-state", ui.ctx().viewport_id(), id, source_path));
    let mut state = ui.ctx().data(|d| d.get_temp::<ArchiveViewState>(state_id)).unwrap_or_default();
    let entries_ptr = entries.as_ptr() as usize;
    let entries_len = entries.len();
    if state.cache_entries_ptr != entries_ptr || state.cache_entries_len != entries_len {
        let valid: HashSet<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        state.collapsed.retain(|p| valid.contains(p.as_str()));
        if selectable {
            state.checked.retain(|p| valid.contains(p.as_str()));
        } else {
            state.checked.clear();
        }
        state.cache_entries_ptr = entries_ptr;
        state.cache_entries_len = entries_len;
        state.state_gen = state.state_gen.wrapping_add(1);
    } else if !selectable && !state.checked.is_empty() {
        state.checked.clear();
    }

    let mut action = None;
    let footer_h = if !selectable || state.checked.is_empty() { 0.0 } else { 42.0 };
    let list_rect = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - footer_h));

    if state.cache_gen != state.state_gen || (state.visible.is_empty() && !entries.is_empty() && state.collapsed.is_empty()) {
        state.visible.clear();
        state.visible.reserve(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            let mut hidden = false;
            let mut prefix = entry.path.as_str();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                if state.collapsed.contains(parent) {
                    hidden = true;
                    break;
                }
                prefix = parent;
            }
            if !hidden {
                state.visible.push(idx);
            }
        }
        state.cache_gen = state.state_gen;
    }

    let mut toggle_collapse: Option<String> = None;
    let mut toggle_check: Option<(String, bool)> = None;

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list_rect));
    egui::ScrollArea::vertical().id_salt((id, source_path)).auto_shrink([false, false]).show_rows(
        &mut child,
        ROW_H,
        state.visible.len(),
        |ui, range| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for &entry_idx in &state.visible[range] {
                let entry = &entries[entry_idx];
                let (row, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
                let checked = selectable && state.checked.contains(&entry.path);
                let collapsed = entry.dir && state.collapsed.contains(&entry.path);
                let left = row.left() + entry.depth() as f32 * INDENT;
                let check_clicked = if selectable {
                    let check_rect = Rect::from_center_size(pos2(left + 9.0, row.center().y), Vec2::splat(16.0));
                    let check_resp = ui.interact(
                        check_rect,
                        Id::unique((ui.ctx().viewport_id(), id, "chk", source_path, &entry.path)),
                        Sense::click(),
                    );
                    check_resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, checked, &entry.path));
                    if response.hovered() || check_resp.hovered() {
                        ui.painter().rect_filled(row, CornerRadius::same(4), palette.hover);
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    check_resp.clicked()
                } else {
                    if response.hovered() && entry.dir {
                        ui.painter().rect_filled(row, CornerRadius::same(4), palette.hover);
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    false
                };
                draw_row(ui, palette, entry, row, true, selectable, checked, collapsed);
                if selectable && check_clicked {
                    toggle_check = Some((entry.path.clone(), entry.dir));
                } else if entry.dir && (response.clicked() || response.double_clicked()) {
                    toggle_collapse = Some(entry.path.clone());
                } else if selectable && response.clicked() {
                    toggle_check = Some((entry.path.clone(), false));
                }
            }
        },
    );

    if let Some(dir) = toggle_collapse {
        if !state.collapsed.remove(&dir) {
            state.collapsed.insert(dir);
        }
        state.state_gen = state.state_gen.wrapping_add(1);
    }
    if let Some((path, is_dir)) = toggle_check {
        let add = !state.checked.contains(&path);
        if is_dir {
            let prefix = format!("{path}/");
            for e in entries {
                if e.path == path || e.path.starts_with(&prefix) {
                    if add {
                        state.checked.insert(e.path.clone());
                    } else {
                        state.checked.remove(&e.path);
                    }
                }
            }
        } else if add {
            state.checked.insert(path);
        } else {
            state.checked.remove(&path);
        }
    }

    if selectable && !state.checked.is_empty() {
        let bar = Rect::from_min_max(pos2(rect.left(), list_rect.bottom()), rect.max);
        deco::rule(ui.painter(), bar.left_top(), bar.right_top(), palette.separator, palette);
        let label = trf!("Extract selected ({})", "Extrair selecionados ({})", state.checked.len());
        let font = palette.medium_font(12.5);
        let tw = deco::line(ui, &label, font.clone(), palette.primary_text, 260.0).size().x;
        let btn = Rect::from_min_size(pos2(bar.right() - tw - 28.0, bar.center().y - 14.0), vec2(tw + 28.0, 28.0));
        let resp = ui.interact(btn, Id::unique((ui.ctx().viewport_id(), id, "extract-selected")), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        let fill = if resp.hovered() { palette.primary_fill.gamma_multiply(0.9) } else { palette.primary_fill };
        ui.painter().rect_filled(btn, CornerRadius::same(6), fill);
        deco::label_center(ui, btn, &label, font, palette.primary_text);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.clicked() {
            let mut selected: Vec<PathBuf> = state.checked.iter().map(PathBuf::from).collect();
            selected.sort();
            // Drop descendants when their parent folder is already selected.
            let mut minimal: Vec<PathBuf> = Vec::new();
            for p in selected {
                if !minimal.iter().any(|parent| p.starts_with(parent)) {
                    minimal.push(p);
                }
            }
            state.checked.clear();
            action = Some(ArchiveAction::ExtractSelected(minimal));
        }
    }

    ui.ctx().data_mut(|d| d.insert_temp(state_id, state));
    action
}

#[allow(clippy::too_many_arguments)]
fn draw_row(
    ui: &Ui,
    palette: &Palette,
    entry: &ArchiveEntry,
    row: Rect,
    collapsible: bool,
    selectable: bool,
    checked: bool,
    collapsed: bool,
) {
    let left = row.left() + entry.depth() as f32 * INDENT;
    let offset = if collapsible {
        let mut x_off = 0.0;
        if selectable {
            let box_rect = Rect::from_center_size(pos2(left + 9.0, row.center().y), Vec2::splat(13.0));
            let radius = CornerRadius::same(3);
            if checked {
                ui.painter().rect_filled(box_rect, radius, palette.primary_fill);
                paint(ui.painter(), box_rect.shrink(2.0), Icon::Check, palette.primary_text);
            } else {
                ui.painter().rect_stroke(box_rect, radius, Stroke::new(1.0, palette.separator_strong), StrokeKind::Inside);
            }
            x_off = 18.0;
        }
        if entry.dir {
            let chev = Rect::from_center_size(pos2(left + x_off + 8.0, row.center().y), Vec2::splat(11.0));
            paint(
                ui.painter(),
                chev,
                if collapsed { Icon::ChevronRight } else { Icon::ChevronDown },
                palette.text_tertiary,
            );
            x_off + 18.0
        } else {
            x_off + 4.0
        }
    } else {
        0.0
    };
    let icon = Rect::from_center_size(pos2(left + offset + 8.0, row.center().y), Vec2::splat(16.0));
    let kind = if entry.dir { qk_core::EntryKind::Dir } else { qk_core::EntryKind::File };
    crate::art::paint(ui.painter(), icon, crate::art::for_name(entry.name(), kind));
    let size_w = 80.0;
    if !entry.dir {
        let size = Rect::from_min_max(pos2(row.right() - size_w, row.top()), row.max);
        deco::label_right(ui, size, &format_size(entry.size), palette.text_font(12.5), palette.text_tertiary);
    }
    let name = Rect::from_min_max(pos2(left + offset + 24.0, row.top()), pos2(row.right() - size_w - 8.0, row.bottom()));
    deco::label_in(ui, name, entry.name(), palette.text_font(13.0), palette.text_secondary);
}

/// "1 item", "5,000+ items" when reading stopped before the end.
pub fn count_line(count: usize, partial: bool) -> String {
    let plus = if partial { "+" } else { "" };
    match count {
        1 if !partial => "1 item".to_string(),
        n => trf!("{}{plus} items", "{}{plus} itens", crate::status_bar::grouped(n)),
    }
}

pub fn files_line(count: usize) -> String {
    crate::status_bar::files(count)
}
