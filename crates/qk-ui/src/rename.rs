//! Editing a name where it is drawn: the label turns into a field in place
//! (icon cell, list row, column row or the gallery's pane). Enter or a click
//! elsewhere keeps the new name; Escape gives up.

use std::path::PathBuf;

use egui::{CornerRadius, Key, Rect, Stroke, StrokeKind, TextEdit, Ui};

use crate::theme::Palette;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditOutcome {
    Submit(String),
    Cancel,
}

#[derive(Clone, Debug)]
pub struct InlineEdit {
    /// The item being renamed.
    pub path: PathBuf,
    pub text: String,
    /// A folder just created as "new folder".
    pub new_folder: bool,
    /// Folders start with the whole name selected; files without the extension.
    is_dir: bool,
    /// Set by [`field`] once the edit ends; the caller applies it.
    pub outcome: Option<EditOutcome>,
    /// Bring the field into view once, when the edit starts.
    pub scroll_pending: bool,
    /// Frames in a row in which no view drew the field; the app gives up
    /// on an edit nobody can see.
    pub missed: u8,
    focused: bool,
}

impl InlineEdit {
    pub fn new(path: PathBuf, name: String, is_dir: bool, new_folder: bool) -> Self {
        Self {
            path,
            text: name,
            new_folder,
            is_dir,
            outcome: None,
            scroll_pending: true,
            missed: 0,
            focused: false,
        }
    }

    /// Characters selected when the field opens: the name without its
    /// extension, or all of it for a folder.
    fn stem_len(&self) -> usize {
        let all = self.text.chars().count();
        if self.is_dir {
            return all;
        }
        match self.text.rfind('.') {
            Some(index) if index > 0 => self.text[..index].chars().count(),
            _ => all,
        }
    }
}

/// Draws the field over `rect` (the label's place). `centered` for the icon
/// grid, whose names are centered.
pub fn field(ui: &mut Ui, palette: &Palette, rect: Rect, edit: &mut InlineEdit, centered: bool) {
    if edit.outcome.is_some() {
        return;
    }
    edit.missed = 0;
    let painter = ui.painter();
    let radius = CornerRadius::same(palette.m.item_radius);
    painter.rect_filled(rect, radius, palette.content);
    painter.rect_stroke(rect, radius, Stroke::new(1.5, palette.text), StrokeKind::Outside);

    let align = if centered { egui::Align::Center } else { egui::Align::Min };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(6.0, 0.0))));
    let response = child.add(
        TextEdit::singleline(&mut edit.text)
            .frame(egui::Frame::NONE)
            .font(palette.text_font(13.0))
            .text_color(palette.text)
            .align(egui::Align2([align, egui::Align::Center]))
            .desired_width(rect.width() - 12.0)
            .min_size(egui::vec2(0.0, rect.height())),
    );
    if edit.scroll_pending {
        response.scroll_to_me(None);
        edit.scroll_pending = false;
    }
    if !edit.focused {
        response.request_focus();
        let selected = edit.stem_len();
        if let Some(mut state) = TextEdit::load_state(ui.ctx(), response.id) {
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(selected),
            )));
            TextEdit::store_state(ui.ctx(), response.id, state);
        }
        edit.focused = true;
        return;
    }
    if response.lost_focus() {
        let cancelled = ui.input(|i| i.key_pressed(Key::Escape));
        edit.outcome = Some(if cancelled {
            EditOutcome::Cancel
        } else {
            EditOutcome::Submit(edit.text.trim().to_string())
        });
    }
}
