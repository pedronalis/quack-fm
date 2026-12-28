//! Go to folder (Ctrl+L): the folder trail turns into a path field that
//! completes from the disk and from the index. Tab takes the grey rest of the
//! first suggestion; the arrows pick one; Enter goes.

use std::path::PathBuf;

use egui::{
    Area, CornerRadius, CursorIcon, Id, Key, Modifiers, Order, Rect, Sense, Stroke, StrokeKind, TextEdit, Ui,
    pos2, vec2,
};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::theme::Palette;

/// One folder the field can go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub name: String,
    /// The folder holding it, as the field writes it ("~/Documents/Clients").
    pub place: String,
    pub path: PathBuf,
    /// Found by the index, outside the folder being typed.
    pub elsewhere: bool,
    /// On another disk: drawn with the disk's icon.
    pub on_disk: bool,
}

impl Suggestion {
    /// The whole path as the field writes it.
    pub fn written(&self) -> String {
        if self.place.ends_with('/') {
            format!("{}{}", self.place, self.name)
        } else {
            format!("{}/{}", self.place, self.name)
        }
    }
}

pub struct PathBox {
    pub text: String,
    /// The text the shown suggestions answer.
    answered: String,
    pub suggestions: Vec<Suggestion>,
    pub selected: Option<usize>,
    started: bool,
    /// The worker found that the answered text names a folder.
    typed_is_dir: bool,
    /// When the copy button last copied the text: its check shows a moment.
    copied_at: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathAction {
    /// The text changed: suggestions for it are wanted.
    Edited(String),
    /// A suggestion was picked.
    Go(PathBuf),
    /// Enter on the text itself.
    GoTyped(String),
    Close,
}

const FIELD_ID: &str = "quack-path-box";
/// How long the copy button shows its check.
const COPIED_SECS: f64 = 1.2;

impl PathBox {
    /// Starts with `written` all selected, so typing replaces it.
    pub fn new(written: String) -> Self {
        Self {
            text: written,
            answered: String::new(),
            suggestions: Vec::new(),
            selected: None,
            started: false,
            typed_is_dir: false,
            copied_at: None,
        }
    }

    /// Suggestions for `text`; dropped when the field moved on. The first is
    /// picked when it continues the typed folder and the text does not
    /// already name one: Enter never jumps to a folder found elsewhere.
    pub fn answer(&mut self, text: &str, suggestions: Vec<Suggestion>, typed_is_dir: bool) {
        if text != self.text {
            return;
        }
        self.answered = text.to_string();
        self.typed_is_dir = typed_is_dir;
        let first_here = suggestions.first().is_some_and(|s| !s.elsewhere);
        self.selected = (!typed_is_dir && first_here).then_some(0);
        self.suggestions = suggestions;
    }

    /// Whether the text, as it stands, names a folder (as checked off the UI thread).
    pub fn names_folder(&self) -> bool {
        self.answered == self.text && self.typed_is_dir
    }

    /// The grey rest of the first suggestion, when it continues what was typed.
    pub fn ghost(&self) -> Option<String> {
        if self.answered != self.text || self.text.is_empty() {
            return None;
        }
        let first = self.suggestions.first().filter(|s| !s.elsewhere)?;
        let written = first.written();
        let rest = written.strip_prefix(self.text.as_str())?;
        (!rest.is_empty()).then(|| rest.to_string())
    }

    fn shown(&self) -> &[Suggestion] {
        if self.answered == self.text { &self.suggestions } else { &[] }
    }
}

/// Draws the field at the start of `trail` and the suggestions under it.
pub fn show(ui: &mut Ui, palette: &Palette, trail: Rect, state: &mut PathBox) -> Option<PathAction> {
    let m = &palette.m;
    let id = Id::unique((ui.ctx().viewport_id(), FIELD_ID));
    let mut action = None;
    let count = state.shown().len();

    // Keys the field would otherwise take (Tab moves focus, arrows move the
    // caret) are read first.
    let (tab, up, down, enter, escape) = ui.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::Tab),
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::NONE, Key::Escape),
        )
    });
    let mut accepted = false;
    if tab {
        if let Some(rest) = state.ghost() {
            state.text.push_str(&rest);
            accepted = true;
            action = Some(PathAction::Edited(state.text.clone()));
        }
    }
    if count > 0 {
        if down {
            state.selected = Some(state.selected.map_or(0, |i| (i + 1).min(count - 1)));
        }
        if up {
            state.selected = state.selected.and_then(|i| i.checked_sub(1));
        }
    }
    if escape {
        return Some(PathAction::Close);
    }
    if enter {
        let picked = state.selected.and_then(|i| state.shown().get(i));
        return Some(match picked {
            Some(suggestion) => PathAction::Go(suggestion.path.clone()),
            None => PathAction::GoTyped(state.text.clone()),
        });
    }

    let font = palette.text_font(12.5);
    let ghost = state.ghost();
    let text_w = deco::line(ui, &state.text, font.clone(), palette.text, f32::INFINITY).size().x;
    // The field takes the whole trail, like an address bar; a long path
    // scrolls inside it.
    let field = Rect::from_min_max(
        pos2(trail.left() - 4.0, trail.center().y - m.path_box_h * 0.5),
        pos2(trail.right(), trail.center().y + m.path_box_h * 0.5),
    );
    ui.painter().rect_filled(field, CornerRadius::same(m.item_radius + 2), palette.content);
    ui.painter().rect_stroke(
        field,
        CornerRadius::same(m.item_radius + 2),
        Stroke::new(palette.hairline(), palette.text_secondary),
        StrokeKind::Inside,
    );

    let copy = Rect::from_center_size(pos2(field.right() - 17.0, field.center().y), egui::Vec2::splat(24.0));
    let now = ui.input(|i| i.time);
    let copied = state.copied_at.is_some_and(|t| now - t < COPIED_SECS);
    let button = ui.interact(copy, Id::unique((ui.ctx().viewport_id(), "quack-path-copy")), Sense::click()).on_hover_text(tr!("Copy path", "Copiar caminho"));
    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("Copy path", "Copiar caminho")));
    if button.hovered() {
        ui.painter().rect_filled(copy, CornerRadius::same(6), palette.raised);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let (icon, color) = if copied {
        (Icon::Check, palette.text)
    } else if button.hovered() {
        (Icon::Copy, palette.text)
    } else {
        (Icon::Copy, palette.text_tertiary)
    };
    paint(ui.painter(), Rect::from_center_size(copy.center(), egui::Vec2::splat(14.0)), icon, color);
    if button.clicked() {
        ui.ctx().copy_text(state.text.clone());
        state.copied_at = Some(now);
    }
    if copied {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(COPIED_SECS - (now - state.copied_at.unwrap_or(now))));
    }

    let inner = Rect::from_min_max(
        pos2(field.left() + m.path_box_pad, field.top()),
        pos2((copy.left() - 4.0).max(field.left() + m.path_box_pad + 1.0), field.bottom()),
    );
    // `put` centres the line in the field's height, as the search field does.
    let response = ui.put(
        inner,
        TextEdit::singleline(&mut state.text)
            .id(id)
            .frame(egui::Frame::NONE)
            .font(font.clone())
            .text_color(palette.text)
            .margin(egui::Margin::ZERO)
            .align(egui::Align2::LEFT_CENTER)
            .desired_width(inner.width().max(1.0)),
    );
    // Copying leaves the field as it was: focused, the path still selected.
    if button.clicked() {
        response.request_focus();
        select(ui, id, 0, state.text.chars().count());
    }
    if !state.started {
        response.request_focus();
        select(ui, id, 0, state.text.chars().count());
        state.started = true;
    } else if accepted {
        let end = state.text.chars().count();
        select(ui, id, end, end);
    }
    if response.changed() {
        action = Some(PathAction::Edited(state.text.clone()));
    }
    if let Some(ghost) = ghost.filter(|_| !accepted && !response.changed() && text_w < inner.width()) {
        let at = pos2(inner.left() + text_w, inner.center().y);
        let galley = deco::line(ui, &ghost, font, palette.text_tertiary, f32::INFINITY);
        ui.painter().with_clip_rect(inner).galley(pos2(at.x, at.y - galley.size().y * 0.5), galley, palette.text_tertiary);
    }

    let list = suggestions(ui, palette, field, trail, state);
    if let Some(path) = list.picked {
        return Some(PathAction::Go(path));
    }
    // A click anywhere else gives the trail back.
    let clicked_away = ui.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !field.contains(p) && !list.rect.is_some_and(|r| r.contains(p)))
    });
    if clicked_away {
        return Some(PathAction::Close);
    }
    action
}

fn select(ui: &Ui, id: Id, from: usize, to: usize) {
    if let Some(mut text_state) = TextEdit::load_state(ui.ctx(), id) {
        text_state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(from),
            egui::text::CCursor::new(to),
        )));
        TextEdit::store_state(ui.ctx(), id, text_state);
    }
}

struct List {
    rect: Option<Rect>,
    picked: Option<PathBuf>,
}

fn suggestions(ui: &Ui, palette: &Palette, field: Rect, trail: Rect, state: &PathBox) -> List {
    let shown = state.shown();
    if shown.is_empty() {
        return List { rect: None, picked: None };
    }
    let m = &palette.m;
    // The list may run past the trail, over the toolbar, but not off the window.
    let room = ui.ctx().content_rect().right() - field.left() - m.path_box_pad;
    let width = m.path_list_w.min(room).max(trail.width().min(room));
    let mut picked = None;
    let area = Area::new(Id::unique((ui.ctx().viewport_id(), "quack-path-list")))
        .order(Order::Foreground)
        .fixed_pos(pos2(field.left(), field.bottom() + m.path_list_gap))
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(palette.floating)
                .stroke(Stroke::new(m.rule, palette.separator_strong))
                .corner_radius(CornerRadius::same(m.menu_radius))
                .inner_margin(egui::Margin::same(5))
                .shadow(deco::float_shadow(palette, 12, 32))
                .show(ui, |ui| {
                    ui.set_width(width - 10.0);
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    for (index, suggestion) in shown.iter().enumerate() {
                        if suggestion.elsewhere && index > 0 && !shown[index - 1].elsewhere {
                            let (rule, _) =
                                ui.allocate_exact_size(vec2(ui.available_width(), 11.0), Sense::hover());
                            deco::rule(
                                ui.painter(),
                                pos2(rule.left() + 4.0, rule.center().y),
                                pos2(rule.right() - 4.0, rule.center().y),
                                palette.separator,
                                palette,
                            );
                        }
                        let (row, response) =
                            ui.allocate_exact_size(vec2(ui.available_width(), m.menu_item_h), Sense::click());
                        let lit = state.selected == Some(index) || response.hovered();
                        if lit {
                            ui.painter().rect_filled(row, CornerRadius::same(m.item_radius), palette.hover);
                        }
                        // Hover lights a row without picking it: the arrows
                        // and Enter keep their own choice.
                        if response.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        let icon = if suggestion.on_disk { Icon::Drive } else { Icon::Folder };
                        paint(
                            ui.painter(),
                            Rect::from_center_size(
                                pos2(row.left() + m.path_box_pad + 7.0, row.center().y),
                                vec2(m.icon_glyph - 2.0, m.icon_glyph - 2.0),
                            ),
                            icon,
                            palette.text_tertiary,
                        );
                        let text = Rect::from_min_max(
                            pos2(row.left() + 34.0, row.top()),
                            pos2(row.right() - 10.0, row.bottom()),
                        );
                        let max_place_w = (text.width() * 0.55).max(0.0);
                        let place_rect = Rect::from_min_max(pos2((text.right() - max_place_w).max(text.left()), text.top()), text.max);
                        let place = deco::label_right(
                            ui,
                            place_rect,
                            &suggestion.place,
                            palette.text_font(12.5),
                            palette.text_tertiary,
                        );
                        let name = Rect::from_min_max(text.min, pos2((place.left() - 16.0).max(text.left() + 1.0), text.bottom()));
                        deco::label_in(ui, name, &suggestion.name, palette.text_font(13.0), palette.text);
                        if response.clicked() {
                            picked = Some(suggestion.path.clone());
                        }
                    }
                });
        });
    List { rect: Some(area.response.rect), picked }
}
