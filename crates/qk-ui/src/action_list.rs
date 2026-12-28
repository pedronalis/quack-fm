//! Settings › Actions: the user's own commands. New action or a click on
//! a row opens the card that edits it; Save keeps it, Remove drops it.

use egui::{Align2, CornerRadius, Id, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};
use qk_core::Config;
use qk_core::exec::{ActionKinds, UserAction};

use crate::deco;
use crate::settings::{Page, outline_button};
use crate::theme::Palette;

const ROW_H: f32 = 40.0;
const FIELD_H: f32 = 32.0;
const LABEL_W: f32 = 86.0;

/// The action being edited, kept in egui's memory between frames.
#[derive(Clone, Debug, PartialEq)]
struct Editing {
    /// Its place in the list; `None` for a new one.
    index: Option<usize>,
    name: String,
    command: String,
    kinds: ActionKinds,
    /// Why Save was refused.
    error: Option<String>,
    /// Focuses the name field once on open, and ignores Enter/Esc on frame 0.
    fresh: bool,
}

fn editing_id() -> Id {
    Id::unique("quack-action-list-editing")
}

/// Opens the editor on a new action (Actions › Edit actions… opens the page only).
pub fn start_new(ctx: &egui::Context) {
    let new = Editing { index: None, name: String::new(), command: String::new(), kinds: ActionKinds::All, error: None, fresh: true };
    ctx.data_mut(|d| d.insert_temp(editing_id(), new));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditResult {
    Save,
    Delete,
    Cancel,
}

fn decide_edit(saved: bool, dropped: bool, canceled: bool, card_ready: bool, enter: bool, escape: bool) -> Option<EditResult> {
    if saved || (card_ready && enter) {
        Some(EditResult::Save)
    } else if dropped {
        Some(EditResult::Delete)
    } else if canceled || (card_ready && escape) {
        Some(EditResult::Cancel)
    } else {
        None
    }
}

pub(crate) fn show(page: &mut Page, config: &mut Config) {
    let palette = page.palette;
    let ctx = page.ui.ctx().clone();
    let mut editing: Option<Editing> = ctx.data(|d| d.get_temp(editing_id()));
    if editing.as_ref().is_some_and(|e| e.index.is_some_and(|i| i >= config.actions.len())) {
        editing = None;
    }

    // The title, with New action at its right.
    let (title, _) = page.ui.allocate_exact_size(vec2(page.width, 30.0), Sense::hover());
    deco::label_in(page.ui, title, tr!("Actions", "Ações"), palette.medium_font(17.0), palette.text);
    let label = tr!("New action", "Nova ação");
    let button_w = deco::line(page.ui, label, palette.medium_font(13.0), palette.text, 240.0).size().x + 26.0;
    let origin = pos2(title.right() - button_w, title.center().y - palette.m.info_button_h / 2.0);
    if outline_button(page.ui, palette, origin, label, None, true) {
        start_new(&ctx);
        editing = ctx.data(|d| d.get_temp(editing_id()));
    }
    page.gap(18.0);

    if let Some(edit) = editing.as_mut() {
        match card(page, edit) {
            Some(EditResult::Save) => match qk_core::exec::expand(&edit.command, &[std::path::PathBuf::from("/a")]) {
                _ if edit.name.trim().is_empty() => edit.error = Some(tr!("Enter a name", "Falta o nome").into()),
                Err(error) => edit.error = Some(error),
                Ok(_) => {
                    let action = UserAction { name: edit.name.trim().into(), command: edit.command.trim().into(), kinds: edit.kinds };
                    match edit.index {
                        Some(index) => config.actions[index] = action,
                        None => config.actions.push(action),
                    }
                    editing = None;
                }
            },
            Some(EditResult::Delete) => {
                if let Some(index) = edit.index {
                    config.actions.remove(index);
                }
                editing = None;
            }
            Some(EditResult::Cancel) => {
                editing = None;
            }
            None => {}
        }
        page.gap(6.0);
    }

    // The others, one row each; a click edits it.
    let shown: Vec<usize> =
        (0..config.actions.len()).filter(|i| editing.as_ref().is_none_or(|e| e.index != Some(*i))).collect();
    if shown.is_empty() && editing.is_none() {
        let (rect, _) = page.ui.allocate_exact_size(vec2(page.width, ROW_H), Sense::hover());
        deco::label_in(page.ui, rect, tr!("No actions", "Nenhuma ação"), palette.text_font(13.0), palette.text_tertiary);
    }
    for index in shown {
        let action = &config.actions[index];
        let (row, response) = page.ui.allocate_exact_size(vec2(page.width, ROW_H), Sense::click());
        if let Some(fill) = deco::hover_fill(page.ui, palette, response.id, response.hovered()) {
            page.ui.painter().rect_filled(row, CornerRadius::same(6), fill);
        }
        let painter = page.ui.painter();
        deco::rule(painter, pos2(row.left(), row.bottom() - 0.5), pos2(row.right(), row.bottom() - 0.5), palette.separator, palette);
        let inner = row.shrink2(vec2(2.0, 0.0));
        let kind = deco::label_right(page.ui, inner, action.kinds.label(), palette.text_font(12.0), palette.text_tertiary);
        let name = Rect::from_min_max(inner.min, pos2(kind.left() - 12.0, inner.bottom()));
        deco::label_in(page.ui, name, &action.name, palette.text_font(13.0), palette.text);
        if response.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            editing = Some(Editing {
                index: Some(index),
                name: action.name.clone(),
                command: action.command.clone(),
                kinds: action.kinds,
                error: None,
                fresh: true,
            });
        }
    }

    ctx.data_mut(|d| match editing {
        Some(edit) => {
            d.insert_temp(editing_id(), edit);
        }
        None => {
            d.remove::<Editing>(editing_id());
        }
    });
}

/// The card: Name, Command, For, and Remove · Save. Returns Save on
/// Save (or Enter), Delete on Remove, Cancel on Esc.
fn card(page: &mut Page, edit: &mut Editing) -> Option<EditResult> {
    let palette = page.palette;
    let height = 16.0 + FIELD_H * 2.0 + 30.0 + 10.0 * 2.0 + 14.0 + 30.0 + 14.0;
    let (frame, _) = page.ui.allocate_exact_size(vec2(page.width, height), Sense::hover());
    let radius = CornerRadius::same(10);
    page.ui.painter().rect_filled(frame, radius, palette.sidebar);
    page.ui.painter().rect_stroke(frame, radius, Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    let inner = Rect::from_min_max(frame.min + vec2(16.0, 16.0), frame.max - vec2(16.0, 14.0));
    let field_left = inner.left() + LABEL_W + 14.0;
    let ui = &mut *page.ui;
    let card_ready = !edit.fresh;
    let (enter, escape) = if card_ready {
        ui.ctx().input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        })
    } else {
        (false, false)
    };

    let mut y = inner.top();
    for (index, label) in [tr!("Name", "Nome"), tr!("Command", "Comando")].into_iter().enumerate() {
        let row = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), FIELD_H));
        deco::label_in(ui, row, label, palette.text_font(12.5), palette.text_tertiary);
        let field = Rect::from_min_max(pos2(field_left, row.top()), row.max);
        let text = if index == 0 { &mut edit.name } else { &mut edit.command };
        let font = if index == 0 { palette.text_font(13.0) } else { palette.mono_font(12.0) };
        let response = field_box(ui, palette, field, ("quack-action-field", index), text, font);
        if index == 0 && std::mem::take(&mut edit.fresh) {
            response.request_focus();
        }
        y += FIELD_H + 10.0;
    }

    let row = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 30.0));
    deco::label_in(ui, row, tr!("For", "Para"), palette.text_font(12.5), palette.text_tertiary);
    let labels: Vec<&str> = ActionKinds::ALL.iter().map(|k| k.label()).collect();
    let active = ActionKinds::ALL.iter().position(|k| *k == edit.kinds).unwrap_or(0);
    if let Some(index) = deco::segmented(ui, palette, pos2(field_left, row.top()), "quack-action-kinds", &labels, active) {
        edit.kinds = ActionKinds::ALL[index];
    }

    let foot = Rect::from_min_max(pos2(inner.left(), inner.bottom() - 30.0), inner.max);
    let save_w = deco::line(ui, tr!("Save", "Salvar"), palette.medium_font(13.0), palette.text, 200.0).size().x + 28.0;
    let save = Rect::from_min_max(pos2(foot.right() - save_w, foot.top()), foot.max);
    let saved = deco::wide_button(ui, palette, save, "quack-action-save", tr!("Save", "Salvar"), "", true).clicked();
    let cancel_w = deco::line(ui, tr!("Cancel", "Cancelar"), palette.medium_font(13.0), palette.text, 200.0).size().x + 26.0;
    let cancel_pos = pos2(save.left() - 8.0 - cancel_w, foot.top());
    let canceled = outline_button(ui, palette, cancel_pos, tr!("Cancel", "Cancelar"), None, true);
    let mut left_limit = cancel_pos.x - 12.0;
    let dropped = if edit.index.is_some() {
        let drop_w = deco::line(ui, tr!("Remove", "Remover"), palette.medium_font(13.0), palette.text, 200.0).size().x + 26.0;
        let drop_pos = pos2(cancel_pos.x - 8.0 - drop_w, foot.top());
        left_limit = drop_pos.x - 12.0;
        outline_button(ui, palette, drop_pos, tr!("Remove", "Remover"), None, true)
    } else {
        false
    };
    if let Some(error) = &edit.error {
        let rect = Rect::from_min_max(foot.min, pos2(left_limit.max(foot.min.x), foot.bottom()));
        deco::label_in(ui, rect, error, palette.text_font(12.5), palette.danger);
    }

    decide_edit(saved, dropped, canceled, card_ready, enter, escape)
}

/// A one-line field drawn like the canvas' inputs.
fn field_box(ui: &mut Ui, palette: &Palette, rect: Rect, salt: (&str, usize), text: &mut String, font: egui::FontId) -> egui::Response {
    let id = Id::unique(salt);
    let focused = ui.memory(|m| m.has_focus(id));
    let radius = CornerRadius::same(8);
    ui.painter().rect_filled(rect, radius, palette.chrome);
    let border = if focused { palette.text_tertiary } else { palette.separator_strong };
    ui.painter().rect_stroke(rect, radius, Stroke::new(palette.hairline(), border), StrokeKind::Inside);
    let inner = rect.shrink2(vec2(10.0, 0.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    let response = child.add(
        egui::TextEdit::singleline(text)
            .id(id)
            .frame(egui::Frame::NONE)
            .font(font)
            .text_color(palette.text)
            .align(Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(inner.width())
            .min_size(Vec2::new(0.0, rect.height())),
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_cancels_without_deleting_existing_action() {
        assert_eq!(decide_edit(false, false, false, true, false, true), Some(EditResult::Cancel));
        assert_eq!(decide_edit(false, false, true, false, false, false), Some(EditResult::Cancel));
        assert_eq!(decide_edit(false, true, false, false, false, false), Some(EditResult::Delete));
        assert_eq!(decide_edit(true, false, false, false, false, false), Some(EditResult::Save));
        assert_eq!(decide_edit(false, false, false, true, true, false), Some(EditResult::Save));
        assert_eq!(decide_edit(false, false, false, false, false, true), None);
    }
}
