//! Rename several: a mode, its fields and every new name before anything moves.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;

use egui::{CornerRadius, Rect, Sense, Stroke, StrokeKind, vec2, pos2};
use qk_core::batch_rename::{self, RenameMode};

use crate::deco;
use crate::disk_dialogs::{dialog, footer, title};
use crate::icons::{Icon, paint};
use crate::theme::Palette;

const MAX_ROWS: usize = 6;

pub struct BatchRename {
    pub paths: Vec<PathBuf>,
    /// Each item's name and whether it is a folder.
    items: Vec<(OsString, bool)>,
    /// The folder's other names, which no new one may take.
    existing: HashSet<OsString>,
    mode: usize,
    find: String,
    with: String,
    base: String,
    start: String,
    text: String,
    at_start: bool,
    /// The field to focus on the next frame (a mode just opened).
    focus: Option<usize>,
    /// Why the last try failed on disk, for the fields it was made with.
    failed: Option<(RenameMode, String)>,
}

pub enum BatchAction {
    /// The renames, old path to new, only those that change.
    Rename(Vec<(PathBuf, PathBuf)>),
    Cancel,
}

impl BatchRename {
    /// `items` in the order shown; `base` starts the numbered names.
    pub fn new(paths: Vec<PathBuf>, items: Vec<(OsString, bool)>, existing: HashSet<OsString>, base: String) -> Self {
        Self {
            paths,
            items,
            existing,
            mode: 1,
            find: String::new(),
            with: String::new(),
            base,
            start: "01".into(),
            text: String::new(),
            at_start: false,
            focus: Some(0),
            failed: None,
        }
    }

    /// Back after the renames failed on disk: says why until a field changes.
    pub fn failed(&mut self, why: String) {
        self.failed = Some((self.rename_mode(), why));
        self.focus = Some(0);
    }

    fn rename_mode(&self) -> RenameMode {
        match self.mode {
            0 => RenameMode::Replace { find: self.find.clone(), with: self.with.clone() },
            1 => RenameMode::Number { base: self.base.clone(), start: self.start.clone() },
            _ => RenameMode::Append { text: self.text.clone(), at_start: self.at_start },
        }
    }
}

pub fn batch_rename(ctx: &egui::Context, palette: &Palette, state: &mut BatchRename) -> Option<BatchAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-batch-rename");
    if escape {
        return Some(BatchAction::Cancel);
    }
    let planned = batch_rename::plan(&state.items, &state.rename_mode(), &state.existing);
    let changes = planned.as_ref().is_ok_and(|names| names.iter().zip(&state.items).any(|(new, (old, _))| new != old));
    let heading = trf!("Rename {} items", "Renomear {} itens", state.items.len());
    dialog(ctx, palette, "quack-batch-rename", 580.0, |ui, width| {
        title(ui, palette, width, &heading);
        ui.add_space(18.0);
        let (row, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
        let modes = [tr!("Replace text", "Substituir texto"), tr!("Number", "Numerar"), tr!("Add text", "Adicionar texto")];
        if let Some(mode) = deco::segmented(ui, palette, row.min, "quack-batch-mode", &modes, state.mode) {
            state.mode = mode;
            state.focus = Some(0);
        }
        ui.add_space(16.0);
        fields(ui, palette, width, state);
        ui.add_space(16.0);
        preview(ui, palette, width, &state.items, planned.as_ref().ok());
        let mode = state.rename_mode();
        let failed = state.failed.as_ref().filter(|(at, _)| *at == mode).map(|(_, why)| why.clone());
        if let Some(why) = planned.as_ref().err().map(|e| e.message()).or(failed) {
            ui.add_space(10.0);
            let (line, _) = ui.allocate_exact_size(vec2(width, 18.0), Sense::hover());
            deco::label_in(ui, line, &why, palette.text_font(12.5), palette.danger);
        }
        ui.add_space(22.0);
        let clicked = footer(ui, palette, width, &[(tr!("Rename", "Renomear"), true, changes), (tr!("Cancel", "Cancelar"), false, true)]);
        let apply = clicked == Some(0) || (clicked.is_none() && enter);
        match planned {
            _ if clicked == Some(1) => Some(BatchAction::Cancel),
            Ok(names) if changes && apply => {
                let pairs = state
                    .paths
                    .iter()
                    .zip(names)
                    .filter(|(path, name)| path.file_name() != Some(name.as_os_str()))
                    .map(|(path, name)| (path.clone(), path.with_file_name(name)))
                    .collect();
                Some(BatchAction::Rename(pairs))
            }
            _ => None,
        }
    })
    .flatten()
}

/// The mode's two fields under their labels; the second may be narrow.
fn fields(ui: &mut egui::Ui, palette: &Palette, width: f32, state: &mut BatchRename) {
    let gap = 12.0;
    let second_w = match state.mode {
        1 => 96.0,
        2 => 150.0,
        _ => (width - gap) / 2.0,
    };
    let labels = match state.mode {
        0 => [tr!("Find", "Procurar"), tr!("Replace with", "Substituir por")],
        1 => [tr!("Name", "Nome"), tr!("Start at", "Começa em")],
        _ => [tr!("Text", "Texto"), tr!("Position", "Onde")],
    };
    let (row, _) = ui.allocate_exact_size(vec2(width, 18.0), Sense::hover());
    let first = Rect::from_min_max(row.min, pos2(row.right() - second_w - gap, row.bottom()));
    let second = Rect::from_min_max(pos2(row.right() - second_w, row.top()), row.max);
    deco::label_in(ui, first, labels[0], palette.text_font(12.5), palette.text_tertiary);
    deco::label_in(ui, second, labels[1], palette.text_font(12.5), palette.text_tertiary);
    ui.add_space(8.0);
    let (row, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let first = Rect::from_min_max(row.min, pos2(row.right() - second_w - gap, row.bottom()));
    let second = Rect::from_min_max(pos2(row.right() - second_w, row.top()), row.max);
    let focus = state.focus.take();
    let mode = state.mode;
    let (one, two) = match mode {
        0 => (&mut state.find, Some(&mut state.with)),
        1 => (&mut state.base, Some(&mut state.start)),
        _ => (&mut state.text, None),
    };
    field(ui, palette, first, one, ("quack-batch-field", mode, 0), focus == Some(0));
    match two {
        Some(two) => field(ui, palette, second, two, ("quack-batch-field", mode, 1), focus == Some(1)),
        None => {
            let picked = deco::segmented(ui, palette, pos2(second.left(), second.center().y - 15.0), "quack-batch-where", &[tr!("After", "Depois"), tr!("Before", "Antes")], usize::from(state.at_start));
            if let Some(index) = picked {
                state.at_start = index == 1;
            }
        }
    }
}

/// A one-line field that takes focus only when asked, so Tab and clicks move it.
fn field(ui: &mut egui::Ui, palette: &Palette, rect: Rect, text: &mut String, salt: (&str, usize, usize), focus: bool) {
    let id = egui::Id::unique(salt);
    let radius = CornerRadius::same(palette.m.item_radius);
    let (stroke, kind) = if ui.memory(|m| m.has_focus(id)) {
        (Stroke::new(1.5, palette.text), StrokeKind::Outside)
    } else {
        (Stroke::new(1.0, palette.separator_strong), StrokeKind::Inside)
    };
    ui.painter().rect_filled(rect, radius, palette.content);
    ui.painter().rect_stroke(rect, radius, stroke, kind);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 0.0))));
    let response = child.add(
        egui::TextEdit::singleline(text)
            .id(id)
            .frame(egui::Frame::NONE)
            .font(palette.text_font(13.0))
            .text_color(palette.text)
            .align(egui::Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(rect.width() - 20.0)
            .min_size(vec2(0.0, rect.height())),
    );
    if focus {
        response.request_focus();
    }
}

/// Old name → new name for each item; past [`MAX_ROWS`] the list scrolls.
fn preview(ui: &mut egui::Ui, palette: &Palette, width: f32, items: &[(OsString, bool)], names: Option<&Vec<OsString>>) {
    let rows = items.len().min(MAX_ROWS) as f32;
    let (frame, _) = ui.allocate_exact_size(vec2(width, rows * palette.m.row_h + 8.0), Sense::hover());
    let radius = CornerRadius::same(palette.m.item_radius + 4);
    ui.painter().rect_filled(frame, radius, palette.content);
    ui.painter().rect_stroke(frame, radius, Stroke::new(palette.hairline(), palette.separator), StrokeKind::Inside);
    let inner = frame.shrink2(vec2(0.0, 4.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    egui::ScrollArea::vertical().id_salt("quack-batch-preview").max_height(inner.height()).show_rows(
        &mut child,
        palette.m.row_h,
        items.len(),
        |ui, range| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            for index in range {
                let (row, _) = ui.allocate_exact_size(vec2(inner.width(), palette.m.row_h), Sense::hover());
                if index > 0 {
                    let y = row.top();
                    deco::rule(ui.painter(), pos2(row.left(), y), pos2(row.right(), y), palette.separator, palette);
                }
                let content = row.shrink2(vec2(14.0, 0.0));
                let half = (content.width() - 20.0) / 2.0;
                let old = Rect::from_min_size(content.min, vec2(half - 6.0, palette.m.row_h));
                let arrow = Rect::from_center_size(pos2(content.left() + half + 10.0, row.center().y), vec2(13.0, 13.0));
                let new = Rect::from_min_max(pos2(content.right() - half, row.top()), content.max);
                let font = palette.text_font(12.5);
                deco::label_in(ui, old, &items[index].0.to_string_lossy(), font.clone(), palette.text_tertiary);
                paint(ui.painter(), arrow, Icon::Forward, palette.text_tertiary);
                if let Some(name) = names.and_then(|n| n.get(index)) {
                    deco::label_in(ui, new, &name.to_string_lossy(), font, palette.text);
                }
            }
        },
    );
}
