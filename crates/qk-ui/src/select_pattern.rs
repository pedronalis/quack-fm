//! Select by pattern (Ctrl+S): a pattern typed over the folder, the
//! selection following it as it is typed; and the type-to-find pill.

use egui::{CornerRadius, Pos2, Rect, Vec2, pos2, vec2};

use crate::deco;
use crate::disk_dialogs::{footer_h, text_field_in};
use crate::theme::Palette;

pub struct SelectPattern {
    pub text: String,
    /// What the pattern picks, of how many: "3 de 12".
    pub count: (usize, usize),
    fresh: bool,
}

impl SelectPattern {
    pub fn new(total: usize) -> Self {
        Self { text: String::new(), count: (0, total), fresh: true }
    }
}

pub enum SelectAction {
    /// The pattern changed: select what it matches now.
    Changed(String),
    /// Keep the selection.
    Apply,
    /// Select what the pattern does not match, and keep that.
    Invert,
    /// Back to the selection from before.
    Cancel,
}

/// A small panel, 400 wide, centred on `center_x` with its bottom at
/// `bottom`: no scrim, the rows it picks stay in sight.
pub fn select_pattern(ctx: &egui::Context, palette: &Palette, state: &mut SelectPattern, center_x: f32, bottom: f32) -> Option<SelectAction> {
    let (escape, enter) = deco::modal_keys(ctx, "quack-select-pattern");
    if escape {
        return Some(SelectAction::Cancel);
    }
    let width = 400.0;
    let height = 18.0 + palette.m.path_box_h + 14.0 + 30.0 + 16.0;
    let at = pos2(center_x - width / 2.0, bottom - height);
    let before = state.text.clone();
    let response = egui::Modal::new(egui::Id::unique("quack-select-pattern"))
        .backdrop_color(egui::Color32::TRANSPARENT)
        .area(egui::Area::new(egui::Id::unique("quack-select-pattern-area")).order(egui::Order::Foreground).fixed_pos(at))
        .frame(deco::panel_frame(palette).inner_margin(egui::Margin { left: 18, right: 18, top: 18, bottom: 16 }))
        .show(ctx, |ui| {
            let inner = width - 36.0;
            ui.set_width(inner);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (row, _) = ui.allocate_exact_size(vec2(inner, palette.m.path_box_h), egui::Sense::hover());
            let count = trf!("{} of {}", "{} de {}", state.count.0, state.count.1);
            let count_rect = deco::label_right(ui, row, &count, palette.text_font(12.0), palette.text_tertiary);
            let field = Rect::from_min_max(row.min, pos2(count_rect.left() - 10.0, row.bottom()));
            text_field_in(ui, palette, field, &mut state.text, false, &mut state.fresh, palette.text_font(12.0));
            ui.add_space(14.0);
            match footer_h(ui, palette, inner, 30.0, &[(tr!("Select", "Selecionar"), true, true), (tr!("Invert", "Inverter"), false, true)]) {
                Some(0) => Some(SelectAction::Apply),
                Some(1) => Some(SelectAction::Invert),
                _ if enter => Some(SelectAction::Apply),
                _ => None,
            }
        });
    response.inner.or_else(|| (state.text != before).then(|| SelectAction::Changed(state.text.clone())))
}

/// What was typed to find an item, in a pill at `bottom_left` with a caret.
pub fn type_ahead_pill(ctx: &egui::Context, palette: &Palette, bottom_left: Pos2, text: &str) {
    let font = palette.medium_font(13.0);
    let text_w = ctx.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font.clone(), palette.text).size().x);
    let rect = Rect::from_min_size(bottom_left - vec2(0.0, 30.0), vec2(12.0 + text_w + 2.0 + 12.0, 30.0));
    let radius = CornerRadius::same(palette.m.item_radius);
    egui::Area::new(egui::Id::unique("quack-type-ahead")).order(egui::Order::Foreground).fixed_pos(rect.min).interactable(false).show(ctx, |ui| {
        let painter = ui.painter();
        painter.add(deco::float_shadow(palette, 6, 16).as_shape(rect, radius));
        painter.rect_filled(rect, radius, palette.raised);
        let text_rect = Rect::from_min_max(pos2(rect.left() + 12.0, rect.top()), rect.max);
        let drawn = deco::label_in(ui, text_rect, text, font, palette.text);
        let caret = Rect::from_center_size(pos2(drawn.right() + 1.0, rect.center().y), vec2(1.0, 15.0));
        ui.painter().rect_filled(caret, 0.0, palette.text);
    });
}
