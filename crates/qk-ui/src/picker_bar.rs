//! The file picker's one-row bar, in place of the status bar: the name (to
//! save) or the count (to open), the type, the app's options, Cancel and
//! the confirming button. It only reports what was asked for.

use egui::{CornerRadius, Key, Rect, Sense, Stroke, StrokeKind, TextEdit, Ui, pos2, vec2};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::theme::Palette;

/// Height of the bar.
pub const BAR_H: f32 = 52.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerAction {
    Accept,
    Cancel,
    Filter(usize),
    /// A choice's id and its new value ("true"/"false" for a checkbox).
    Choice(String, String),
}

/// An option the requesting app offers: a checkbox when `options` is empty.
pub struct ChoiceView<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub options: &'a [(String, String)],
    pub value: &'a str,
}

pub struct PickerBar<'a> {
    /// The name to save under; `None` to open.
    pub name: Option<&'a mut String>,
    /// True until the field is first drawn: it takes the keyboard with the
    /// name selected up to its extension.
    pub fresh: &'a mut bool,
    /// "2 selecionados", shown when opening.
    pub summary: String,
    pub filters: &'a [String],
    pub filter: Option<usize>,
    pub choices: Vec<ChoiceView<'a>>,
    pub accept_label: &'a str,
    pub accept_enabled: bool,
    /// Why the last confirmation failed, beside the buttons.
    pub error: Option<&'a str>,
    /// "Replace “nota.txt”?": the bar asks before overwriting.
    pub confirm: Option<String>,
}

pub fn show(ui: &mut Ui, palette: &Palette, bar: PickerBar<'_>) -> Vec<PickerAction> {
    let rect = ui.max_rect();
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.chrome);
    deco::rule(&painter, pos2(rect.left(), rect.top() + 0.5), pos2(rect.right(), rect.top() + 0.5), palette.separator, palette);
    let mut actions = Vec::new();
    let row_h = 32.0;
    let y = rect.center().y;
    let slot = |left: f32, width: f32| Rect::from_min_size(pos2(left, y - row_h * 0.5), vec2(width, row_h));

    // Buttons from the right: the confirming one, then Cancel.
    let confirming = bar.confirm.is_some();
    let primary = if confirming { tr!("Replace", "Substituir") } else { bar.accept_label };
    let primary_w = text_w(ui, palette, primary) + 28.0 + 10.0 + key_w(ui, palette);
    let primary_rect = slot(rect.right() - 12.0 - primary_w, primary_w);
    let cancel_w = text_w(ui, palette, tr!("Cancel", "Cancelar")) + 28.0;
    let cancel_rect = slot(primary_rect.left() - 10.0 - cancel_w, cancel_w);
    if button(ui, palette, primary_rect, "picker-accept", primary, true, bar.accept_enabled || confirming).clicked() {
        actions.push(PickerAction::Accept);
    }
    if button(ui, palette, cancel_rect, "picker-cancel", tr!("Cancel", "Cancelar"), false, true).clicked() {
        actions.push(PickerAction::Cancel);
    }
    let mut right = cancel_rect.left() - 16.0;

    if let Some(question) = &bar.confirm {
        let text = Rect::from_min_max(pos2(rect.left() + 16.0, rect.top()), pos2(right, rect.bottom()));
        deco::label_in(ui, text, question, palette.medium_font(13.0), palette.text);
        let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
        if enter {
            actions.push(PickerAction::Accept);
        }
        if escape {
            actions.push(PickerAction::Cancel);
        }
        return actions;
    }

    if let Some(error) = bar.error {
        let room = Rect::from_min_max(pos2(rect.left() + 12.0 + 280.0, rect.top()), pos2(right, rect.bottom()));
        let drawn = deco::label_right(ui, room, error, palette.text_font(12.5), palette.danger);
        right = drawn.left() - 16.0;
    }

    let mut x = rect.left() + 12.0;
    match bar.name {
        Some(name) => {
            let field = slot(x, 280.0);
            if name_field(ui, palette, field, name, bar.fresh) && bar.accept_enabled {
                actions.push(PickerAction::Accept);
            }
            x = field.right() + 10.0;
        }
        None => {
            if !bar.summary.is_empty() {
                let drawn = deco::label_in(ui, slot(x + 4.0, 200.0), &bar.summary, palette.text_font(13.0), palette.text_secondary);
                x = drawn.right() + 16.0;
            }
        }
    }

    if !bar.filters.is_empty() {
        let current = bar.filter.and_then(|i| bar.filters.get(i)).map(String::as_str).unwrap_or(tr!("All files", "Todos os arquivos"));
        if let Some(picked) = dropdown(ui, palette, &mut x, right, "picker-filter", current, bar.filters, bar.filter) {
            actions.push(PickerAction::Filter(picked));
        }
    }

    for choice in &bar.choices {
        if x >= right {
            break;
        }
        if choice.options.is_empty() {
            let on = choice.value == "true";
            let width = 15.0 + 8.0 + text_w(ui, palette, choice.label) + 8.0;
            let hit = slot(x, width.min(right - x));
            if checkbox(ui, palette, hit, on, choice.label, choice.id) {
                actions.push(PickerAction::Choice(choice.id.to_string(), (!on).to_string()));
            }
            x = hit.right() + 12.0;
        } else {
            let labels: Vec<String> = choice.options.iter().map(|(_, label)| label.clone()).collect();
            let at = choice.options.iter().position(|(id, _)| id == choice.value);
            let shown = at.map(|i| format!("{}: {}", choice.label, labels[i])).unwrap_or_else(|| choice.label.to_string());
            if let Some(picked) = dropdown(ui, palette, &mut x, right, &format!("picker-choice-{}", choice.id), &shown, &labels, at) {
                actions.push(PickerAction::Choice(choice.id.to_string(), choice.options[picked].0.clone()));
            }
        }
    }
    actions
}

fn text_w(ui: &Ui, palette: &Palette, text: &str) -> f32 {
    deco::line(ui, text, palette.medium_font(13.0), palette.text, 400.0).size().x
}

fn key_w(ui: &Ui, palette: &Palette) -> f32 {
    deco::line(ui, "Enter", palette.text_font(10.5), palette.text, 120.0).size().x + 10.0
}

/// Cancel or the confirming button; the primary one carries the Enter keycap.
fn button(ui: &Ui, palette: &Palette, rect: Rect, id: &str, label: &str, primary: bool, enabled: bool) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let response = ui.interact(rect, egui::Id::unique(id), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    let painter = ui.painter();
    let radius = CornerRadius::same(8);
    let hovered = enabled && response.hovered();
    let (fill, text) = match (primary, enabled) {
        (true, true) => (if hovered { palette.primary_fill.gamma_multiply(0.9) } else { palette.primary_fill }, palette.primary_text),
        (true, false) => (palette.raised, palette.text_disabled),
        (false, _) => (if hovered { palette.hover } else { egui::Color32::TRANSPARENT }, palette.text),
    };
    painter.rect_filled(rect, radius, fill);
    if !primary {
        painter.rect_stroke(rect, radius, Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    }
    let inner = rect.shrink2(vec2(14.0, 0.0));
    deco::label_in(ui, inner, label, palette.medium_font(13.0), text);
    if primary {
        let key = if enabled { palette.primary_text } else { palette.text_disabled };
        deco::keycap(ui, palette, pos2(inner.right() + 4.0, rect.center().y), "Enter", key);
    }
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// The name, on a raised plate with "Name" before it. True when Enter
/// confirms it.
fn name_field(ui: &mut Ui, palette: &Palette, rect: Rect, name: &mut String, fresh: &mut bool) -> bool {
    ui.painter().rect_filled(rect, CornerRadius::same(8), palette.raised);
    let label = deco::label_in(ui, rect.shrink2(vec2(10.0, 0.0)), tr!("Name", "Nome"), palette.medium_font(11.5), palette.text_tertiary);
    let text_rect = Rect::from_min_max(pos2(label.right() + 10.0, rect.top()), pos2(rect.right() - 10.0, rect.bottom()));
    // Read before the field: a single-line edit drops focus on Enter.
    let enter = ui.input(|i| i.key_pressed(Key::Enter));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    let response = child.add(
        TextEdit::singleline(name)
            .id(egui::Id::unique("picker-name"))
            .frame(egui::Frame::NONE)
            .font(palette.text_font(13.0))
            .text_color(palette.text)
            .align(egui::Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(text_rect.width())
            .min_size(vec2(0.0, rect.height())),
    );
    if *fresh {
        *fresh = false;
        response.request_focus();
        let stem = match name.rfind('.') {
            Some(index) if index > 0 => name[..index].chars().count(),
            _ => name.chars().count(),
        };
        if let Some(mut state) = TextEdit::load_state(ui.ctx(), response.id) {
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(stem),
            )));
            TextEdit::store_state(ui.ctx(), response.id, state);
        }
        return false;
    }
    enter && (response.has_focus() || response.lost_focus())
}

fn checkbox(ui: &Ui, palette: &Palette, hit: Rect, on: bool, label: &str, id: &str) -> bool {
    let response = ui.interact(hit, egui::Id::unique(("picker-check", id)), Sense::click());
    let boxed = Rect::from_center_size(pos2(hit.left() + 7.5, hit.center().y), egui::Vec2::splat(15.0));
    let painter = ui.painter();
    if on {
        painter.rect_filled(boxed, CornerRadius::same(4), palette.text);
        paint(painter, boxed.shrink(2.0), Icon::Check, palette.content);
    } else {
        painter.rect_stroke(boxed, CornerRadius::same(4), Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    }
    let text = Rect::from_min_max(pos2(boxed.right() + 8.0, hit.top()), hit.right_bottom());
    deco::label_in(ui, text, label, palette.text_font(13.0), palette.text_secondary);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

/// An outlined chip showing `current`; its menu lists `items` and returns
/// the one picked. Advances `x` past the chip.
#[allow(clippy::too_many_arguments)]
fn dropdown(
    ui: &mut Ui,
    palette: &Palette,
    x: &mut f32,
    right: f32,
    id: &str,
    current: &str,
    items: &[String],
    at: Option<usize>,
) -> Option<usize> {
    let font = palette.text_font(13.0);
    let natural = deco::line(ui, current, font.clone(), palette.text, 400.0).size().x + 12.0 + 8.0 + 12.0 + 10.0;
    let width = natural.min(right - *x).max(60.0);
    let y = ui.max_rect().center().y;
    let chip = Rect::from_min_size(pos2(*x, y - 16.0), vec2(width, 32.0));
    *x = chip.right() + 10.0;
    let response = ui.interact(chip, egui::Id::unique(id), Sense::click());
    let painter = ui.painter();
    let radius = CornerRadius::same(8);
    if response.hovered() {
        painter.rect_filled(chip, radius, palette.hover);
    }
    painter.rect_stroke(chip, radius, Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    let chevron = Rect::from_center_size(pos2(chip.right() - 16.0, chip.center().y), egui::Vec2::splat(12.0));
    paint(painter, chevron, Icon::ChevronDown, palette.text_tertiary);
    let text = Rect::from_min_max(pos2(chip.left() + 12.0, chip.top()), pos2(chevron.left() - 6.0, chip.bottom()));
    deco::label_in(ui, text, current, font, palette.text);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let mut picked = None;
    egui::Popup::menu(&response).width(palette.m.menu_w).show(|ui| {
        crate::menu::begin(ui, palette);
        for (index, item) in items.iter().enumerate() {
            let icon = (at == Some(index)).then_some(Icon::Check);
            if crate::menu::row(ui, palette, icon, item, true).0.clicked() {
                picked = Some(index);
                ui.close();
            }
        }
    });
    picked
}
