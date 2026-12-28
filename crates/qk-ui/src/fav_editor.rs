//! A favorite's name and icon: a popover beside the sidebar, like the
//! new-tag editor, with the name on top and the 24 icons below.
//!
//! An `Area` of its own, not a popup menu: a text field inside an egui popup
//! loses the keyboard. Escape and a click outside close it.

use egui::{Align2, CornerRadius, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::PlaceIcon;

use crate::deco;
use crate::icons::{paint, place_icon};
use crate::tag_editor::{footer, rule};
use crate::theme::Palette;

const WIDTH: f32 = 262.0;
const PAD: f32 = 12.0;
const CELL: f32 = 32.0;
const COLUMNS: usize = 6;

pub struct FavEditor {
    /// The top-left corner the popover hangs from.
    pub anchor: Pos2,
    /// Which favorite, by its place in the list.
    pub index: usize,
    name: String,
    icon: PlaceIcon,
    fresh: bool,
    rect: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FavEditorAction {
    Save { name: String, icon: PlaceIcon },
    Cancel,
}

impl FavEditor {
    pub fn new(anchor: Pos2, index: usize, name: &str, icon: PlaceIcon) -> Self {
        Self { anchor, index, name: name.to_owned(), icon, fresh: true, rect: None }
    }
}

pub fn show(ctx: &egui::Context, palette: &Palette, editor: &mut FavEditor) -> Option<FavEditorAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-fav-editor");
    let (pressed, pointer) = ctx.input(|i| (i.pointer.any_pressed(), i.pointer.interact_pos()));
    if escape {
        return Some(FavEditorAction::Cancel);
    }
    if pressed && editor.rect.zip(pointer).is_some_and(|(rect, pointer)| !rect.contains(pointer)) {
        return Some(FavEditorAction::Cancel);
    }

    let name = qk_core::favorites::clean_name(&editor.name);
    let ready = name.is_some();
    let mut action = None;

    let area = egui::Area::new(Id::unique("quack-fav-editor"))
        .order(egui::Order::Foreground)
        .fixed_pos(editor.anchor)
        .constrain(true)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(palette.floating)
                .stroke(Stroke::new(palette.m.rule, palette.separator_strong))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(PAD as i8)
                .shadow(deco::float_shadow(palette, 18, 44))
                .show(ui, |ui| {
                    ui.set_width(WIDTH - 2.0 * PAD);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    name_field(ui, palette, editor);
                    ui.add_space(12.0);
                    icons(ui, palette, editor);
                    ui.add_space(14.0);
                    rule(ui, palette);
                    ui.add_space(12.0);
                    if footer(ui, palette, ready, tr!("Save", "Salvar")) && ready {
                        action = Some(FavEditorAction::Save { name: name.clone().unwrap_or_default(), icon: editor.icon });
                    }
                });
        });
    editor.rect = Some(area.response.rect);
    if action.is_none() && enter && ready {
        action = Some(FavEditorAction::Save { name: name.unwrap_or_default(), icon: editor.icon });
    }
    action
}

/// The name, with the chosen icon before it.
fn name_field(ui: &mut Ui, palette: &Palette, editor: &mut FavEditor) {
    let width = ui.available_width();
    let (field, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let radius = CornerRadius::same(8);
    let painter = ui.painter();
    painter.rect_filled(field.expand(3.0), CornerRadius::same(11), palette.text.gamma_multiply(0.07));
    painter.rect_filled(field, radius, palette.content);
    painter.rect_stroke(field, radius, Stroke::new(1.0, palette.text_tertiary), StrokeKind::Inside);
    paint(
        painter,
        Rect::from_center_size(pos2(field.left() + 16.0, field.center().y), Vec2::splat(15.0)),
        place_icon(editor.icon),
        palette.text,
    );

    let text_rect = Rect::from_min_max(pos2(field.left() + 32.0, field.top()), pos2(field.right() - 8.0, field.bottom()));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    let response = child.add(
        egui::TextEdit::singleline(&mut editor.name)
            .id(Id::unique("quack-fav-editor-name"))
            .frame(egui::Frame::NONE)
            .font(palette.medium_font(13.0))
            .text_color(palette.text)
            .hint_text(egui::RichText::new(tr!("Name", "Nome")).color(palette.text_tertiary))
            .char_limit(qk_core::favorites::NAME_MAX)
            .align(Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(text_rect.width())
            .min_size(vec2(0.0, field.height())),
    );
    if editor.fresh || ui.memory(|m| m.focused().is_none()) {
        editor.fresh = false;
        response.request_focus();
    }
}

/// Four rows of six; the chosen one is a filled tile.
fn icons(ui: &mut Ui, palette: &Palette, editor: &mut FavEditor) {
    let width = ui.available_width();
    let rows = PlaceIcon::PICKER.len().div_ceil(COLUMNS);
    let gap_y = 6.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, rows as f32 * CELL + (rows - 1) as f32 * gap_y), Sense::hover());
    let gap_x = (width - COLUMNS as f32 * CELL) / (COLUMNS - 1) as f32;
    for (index, icon) in PlaceIcon::PICKER.iter().enumerate() {
        let (row, column) = (index / COLUMNS, index % COLUMNS);
        let cell = Rect::from_min_size(
            pos2(rect.left() + column as f32 * (CELL + gap_x), rect.top() + row as f32 * (CELL + gap_y)),
            Vec2::splat(CELL),
        );
        let response = ui.interact(cell, Id::unique(("quack-fav-icon", index)), Sense::click());
        let on = editor.icon == *icon;
        let painter = ui.painter();
        let color = if on {
            painter.rect_filled(cell, CornerRadius::same(8), palette.text);
            palette.content
        } else if response.hovered() {
            painter.rect_filled(cell, CornerRadius::same(8), palette.raised);
            palette.text
        } else {
            palette.text_secondary
        };
        paint(painter, Rect::from_center_size(cell.center(), Vec2::splat(17.0)), place_icon(*icon), color);
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if response.clicked() {
            editor.icon = *icon;
        }
    }
}
