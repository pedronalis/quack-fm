//! The new-tag editor: a popover beside the sidebar with the name, twelve
//! suggested colours and a custom one (hue, lightness and hex).
//!
//! It is an `Area` of its own, not a popup menu: a text field inside an egui
//! popup loses the keyboard. Escape and a click outside close it.

use egui::{Align2, Color32, CornerRadius, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use crate::color::{self, LIGHTNESS, SATURATION, SUGGESTED};
use crate::deco;
use crate::icons::{Icon, paint};
use crate::theme::Palette;

const WIDTH: f32 = 268.0;
const PAD: f32 = 12.0;
const SWATCH: f32 = 20.0;

pub struct TagEditor {
    /// The top-left corner the popover hangs from.
    pub anchor: Pos2,
    name: String,
    pick: ColorPick,
    fresh: bool,
    /// The popover's rect last frame, for telling a click outside.
    rect: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TagEditorAction {
    Create { name: String, color: String },
    Cancel,
}

impl TagEditor {
    /// A blank editor; the colour is the first suggestion no tag uses yet.
    pub fn new(anchor: Pos2, used: &[String]) -> Self {
        let pick = SUGGESTED.iter().find(|hex| !used.iter().any(|u| u.eq_ignore_ascii_case(hex))).unwrap_or(&SUGGESTED[0]);
        let color = color::parse_hex(pick).unwrap_or(Color32::GRAY);
        Self { anchor, name: String::new(), pick: ColorPick::new(color), fresh: true, rect: None }
    }
}

/// A colour being chosen: a suggestion, or a custom one from the strips or
/// a typed hex.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorPick {
    pub color: Color32,
    /// The custom swatch is the chosen one: the strips and the hex show.
    pub custom: bool,
    hue: f32,
    saturation: f32,
    lightness: f32,
    hex: String,
}

impl ColorPick {
    /// Starts at `color`; custom when it is none of the suggestions.
    pub fn new(color: Color32) -> Self {
        let custom = !SUGGESTED.iter().any(|hex| color::parse_hex(hex) == Some(color));
        let mut pick =
            Self { color, custom, hue: 0.0, saturation: 0.45, lightness: 0.6, hex: String::new() };
        pick.set_color(color, custom);
        pick
    }

    pub fn set_color(&mut self, color: Color32, custom: bool) {
        self.color = color;
        self.custom = custom;
        let (hue, saturation, lightness) = color::to_hsl(color);
        if saturation > 0.0 {
            self.hue = hue;
        }
        self.saturation = saturation;
        self.lightness = lightness;
        self.hex = color::to_hex(color)[1..].to_owned();
    }

    /// A strip moved: the colour follows the strips, saturation kept in range.
    pub fn follow_strips(&mut self) {
        self.saturation = self.saturation.clamp(*SATURATION.start(), *SATURATION.end());
        self.color = color::from_hsl(self.hue, self.saturation, self.lightness);
        self.hex = color::to_hex(self.color)[1..].to_owned();
    }
}

pub fn show(ctx: &egui::Context, palette: &Palette, editor: &mut TagEditor) -> Option<TagEditorAction> {
    let (escape, enter, pressed, pointer) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::Escape),
            i.key_pressed(egui::Key::Enter),
            i.pointer.any_pressed(),
            i.pointer.interact_pos(),
        )
    });
    if escape {
        return Some(TagEditorAction::Cancel);
    }
    if pressed && editor.rect.zip(pointer).is_some_and(|(rect, pointer)| !rect.contains(pointer)) {
        return Some(TagEditorAction::Cancel);
    }

    let set = crate::tag_set::get(ctx);
    let name = qk_core::tags::clean_name(&editor.name);
    let taken = name.as_ref().is_some_and(|name| set.iter().any(|(tag, _)| tag.name.eq_ignore_ascii_case(name)));
    let ready = name.is_some() && !taken;
    let mut action = None;

    let area = egui::Area::new(Id::unique("quack-tag-editor"))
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
                    ui.add_space(14.0);
                    swatches(ui, palette, editor);
                    if editor.pick.custom {
                        ui.add_space(14.0);
                        rule(ui, palette);
                        ui.add_space(14.0);
                        picker(ui, palette, &mut editor.pick, "editor");
                    }
                    ui.add_space(14.0);
                    rule(ui, palette);
                    ui.add_space(12.0);
                    if footer(ui, palette, ready, tr!("Create", "Criar")) && ready {
                        action = Some(TagEditorAction::Create {
                            name: name.clone().unwrap_or_default(),
                            color: color::to_hex(editor.pick.color),
                        });
                    }
                });
        });
    editor.rect = Some(area.response.rect);
    if action.is_none() && enter && ready {
        action = Some(TagEditorAction::Create { name: name.unwrap_or_default(), color: color::to_hex(editor.pick.color) });
    }
    action
}

/// The name, with the chosen colour's dot before it.
fn name_field(ui: &mut Ui, palette: &Palette, editor: &mut TagEditor) {
    let width = ui.available_width();
    let (field, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let radius = CornerRadius::same(8);
    let painter = ui.painter();
    painter.rect_filled(field.expand(3.0), CornerRadius::same(11), palette.text.gamma_multiply(0.07));
    painter.rect_filled(field, radius, palette.content);
    painter.rect_stroke(field, radius, Stroke::new(1.0, palette.text_tertiary), StrokeKind::Inside);
    painter.circle_filled(pos2(field.left() + 15.0, field.center().y), 5.0, editor.pick.color);

    let text_rect = Rect::from_min_max(pos2(field.left() + 29.0, field.top()), pos2(field.right() - 8.0, field.bottom()));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    let response = child.add(
        egui::TextEdit::singleline(&mut editor.name)
            .id(Id::unique("quack-tag-editor-name"))
            .frame(egui::Frame::NONE)
            .font(palette.medium_font(13.0))
            .text_color(palette.text)
            .hint_text(egui::RichText::new(tr!("Tag name", "Nome da tag")).color(palette.text_tertiary))
            .char_limit(qk_core::tags::MAX_NAME_CHARS)
            .align(Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(text_rect.width())
            .min_size(vec2(0.0, field.height())),
    );
    // The name keeps the keyboard unless the hex field has it.
    // The name keeps the keyboard while nothing else (the hex) has taken it.
    if editor.fresh || ui.memory(|m| m.focused().is_none()) {
        editor.fresh = false;
        response.request_focus();
    }
}

/// Two rows of six suggestions, a hairline, and the custom swatch.
fn swatches(ui: &mut Ui, palette: &Palette, editor: &mut TagEditor) {
    let width = ui.available_width() - 4.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width + 4.0, 2.0 * SWATCH + 10.0), Sense::hover());
    let left = rect.left() + 2.0;
    let gap = (width - 7.0 * SWATCH - 1.0) / 7.0;
    let column_x = |column: usize| left + column as f32 * (SWATCH + gap) + SWATCH / 2.0;

    for (index, hex) in SUGGESTED.iter().enumerate() {
        let Some(color) = color::parse_hex(hex) else { continue };
        let center = pos2(column_x(index % 6), rect.top() + SWATCH / 2.0 + (index / 6) as f32 * (SWATCH + 10.0));
        let on = !editor.pick.custom && editor.pick.color == color;
        if swatch(ui, palette, center, ("suggested", index), Some(color), on).clicked() {
            editor.pick.set_color(color, false);
        }
    }

    let divider_x = column_x(5) + SWATCH / 2.0 + gap + 0.5;
    ui.painter().line_segment(
        [pos2(divider_x, rect.top()), pos2(divider_x, rect.bottom())],
        Stroke::new(1.0, palette.separator),
    );
    let center = pos2(rect.right() - 2.0 - SWATCH / 2.0, rect.center().y);
    let fill = editor.pick.custom.then_some(editor.pick.color);
    if swatch(ui, palette, center, ("custom", 0), fill, editor.pick.custom).on_hover_text(tr!("Custom", "Personalizada")).clicked() {
        editor.pick.custom = true;
        editor.pick.follow_strips();
    }
}

pub(crate) fn swatch(ui: &Ui, palette: &Palette, center: Pos2, salt: (&str, usize), fill: Option<Color32>, on: bool) -> egui::Response {
    swatch_sized(ui, palette, center, SWATCH, salt, fill, on)
}

/// A round colour to pick, `size` across; with no fill, the "+" for a custom one.
pub(crate) fn swatch_sized(
    ui: &Ui,
    palette: &Palette,
    center: Pos2,
    size: f32,
    salt: (&str, usize),
    fill: Option<Color32>,
    on: bool,
) -> egui::Response {
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    let response = ui.interact(rect, Id::unique(("quack-tag-swatch", salt)), Sense::click());
    let a11y_label = if fill.is_some() { tr!("Tag color", "Cor da tag") } else { tr!("Custom color", "Cor personalizada") };
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, a11y_label));
    let painter = ui.painter();
    let r = size / 2.0;
    match fill {
        Some(color) => {
            painter.circle_filled(center, r, color);
            painter.circle_stroke(center, r - 0.5, Stroke::new(1.0, Color32::from_black_alpha(64)));
        }
        None => {
            let color = if response.hovered() { palette.text } else { palette.text_tertiary };
            painter.circle_stroke(center, r - 0.75, Stroke::new(1.5, color));
            paint(painter, Rect::from_center_size(center, Vec2::splat(size * 0.55)), Icon::Plus, color);
        }
    }
    if on {
        painter.circle_stroke(center, r + 2.5, Stroke::new(1.0, palette.text_secondary));
    } else if response.hovered() && fill.is_some() {
        painter.circle_stroke(center, r + 2.75, Stroke::new(1.5, palette.text_tertiary));
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

pub(crate) fn hex_id(salt: &str) -> Id {
    Id::unique(("quack-tag-hex", salt))
}

/// Hue and lightness strips, and the hex. `salt` keeps two pickers apart.
pub(crate) fn picker(ui: &mut Ui, palette: &Palette, editor: &mut ColorPick, salt: &str) {
    let width = ui.available_width();
    let hue_colors: Vec<Color32> = (0..=12).map(|i| color::from_hsl(i as f32 * 30.0, 0.45, 0.6)).collect();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 12.0), Sense::click_and_drag());
    gradient(ui, rect, &hue_colors);
    if let Some(t) = strip_pick(&response, rect) {
        editor.hue = t * 360.0;
        editor.follow_strips();
    }
    knob(ui, palette, rect, editor.hue / 360.0, color::from_hsl(editor.hue, 0.45, 0.6));

    ui.add_space(12.0);
    let (lo, hi) = (*LIGHTNESS.start(), *LIGHTNESS.end());
    let saturation = editor.saturation.clamp(*SATURATION.start(), *SATURATION.end());
    let lum_colors: Vec<Color32> =
        (0..=8).map(|i| color::from_hsl(editor.hue, saturation, lo + (hi - lo) * i as f32 / 8.0)).collect();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 12.0), Sense::click_and_drag());
    gradient(ui, rect, &lum_colors);
    if let Some(t) = strip_pick(&response, rect) {
        editor.lightness = lo + (hi - lo) * t;
        editor.follow_strips();
    }
    knob(ui, palette, rect, (editor.lightness - lo) / (hi - lo), editor.color);

    ui.add_space(12.0);
    let (field, _) = ui.allocate_exact_size(vec2(104.0, 28.0), Sense::hover());
    let radius = CornerRadius::same(7);
    ui.painter().rect_filled(field, radius, palette.content);
    ui.painter().rect_stroke(field, radius, Stroke::new(palette.m.rule, palette.separator_strong), StrokeKind::Inside);
    let hash = Rect::from_min_max(pos2(field.left() + 9.0, field.top()), pos2(field.left() + 20.0, field.bottom()));
    deco::label_in(ui, hash, "#", palette.text_font(13.0), palette.text_tertiary);
    let text_rect = Rect::from_min_max(pos2(field.left() + 21.0, field.top()), pos2(field.right() - 6.0, field.bottom()));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    let response = child.add(
        egui::TextEdit::singleline(&mut editor.hex)
            .id(hex_id(salt))
            .frame(egui::Frame::NONE)
            .font(palette.text_font(13.0))
            .text_color(palette.text)
            .char_limit(7)
            .align(Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(text_rect.width())
            .min_size(vec2(0.0, field.height())),
    );
    // A typed hex is taken as it is, outside the strips' saturation.
    if response.changed() {
        if let Some(typed) = color::parse_hex(&editor.hex) {
            let hex = std::mem::take(&mut editor.hex);
            editor.set_color(typed, true);
            editor.hex = hex;
        }
    }
}

fn gradient(ui: &Ui, rect: Rect, colors: &[Color32]) {
    // A rounded strip: the stops as a triangle mesh, the ends as caps.
    let r = rect.height() / 2.0;
    let inner = rect.shrink2(vec2(r, 0.0));
    let mut mesh = egui::Mesh::default();
    let last = colors.len().saturating_sub(1).max(1) as f32;
    for (i, color) in colors.iter().enumerate() {
        let x = inner.left() + inner.width() * i as f32 / last;
        mesh.colored_vertex(pos2(x, rect.top()), *color);
        mesh.colored_vertex(pos2(x, rect.bottom()), *color);
        if i > 0 {
            let base = (2 * i) as u32;
            mesh.add_triangle(base - 2, base - 1, base);
            mesh.add_triangle(base - 1, base, base + 1);
        }
    }
    let painter = ui.painter();
    painter.circle_filled(pos2(inner.left(), rect.center().y), r, colors[0]);
    painter.circle_filled(pos2(inner.right(), rect.center().y), r, colors[colors.len() - 1]);
    painter.add(egui::Shape::mesh(mesh));
    painter.rect_stroke(rect, CornerRadius::same(r as u8), Stroke::new(1.0, Color32::from_black_alpha(64)), StrokeKind::Inside);
}

/// Where along the strip the pointer pressed or dragged, 0..=1.
fn strip_pick(response: &egui::Response, rect: Rect) -> Option<f32> {
    if !(response.clicked() || response.dragged() || response.is_pointer_button_down_on()) {
        return None;
    }
    let pointer = response.interact_pointer_pos()?;
    let r = rect.height() / 2.0;
    Some(((pointer.x - rect.left() - r) / (rect.width() - 2.0 * r)).clamp(0.0, 1.0))
}

fn knob(ui: &Ui, palette: &Palette, rect: Rect, t: f32, fill: Color32) {
    let r = rect.height() / 2.0;
    let center = pos2(rect.left() + r + (rect.width() - 2.0 * r) * t.clamp(0.0, 1.0), rect.center().y);
    let painter = ui.painter();
    painter.circle_filled(center + vec2(0.0, 1.0), 8.0, Color32::from_black_alpha(90));
    painter.circle_filled(center, 7.0, fill);
    painter.circle_stroke(center, 6.0, Stroke::new(2.0, palette.text));
}

pub(crate) fn rule(ui: &mut Ui, palette: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().line_segment([rect.left_center(), rect.right_center()], Stroke::new(1.0, palette.separator));
}

/// Esc on the left, `label` (Create, Save) on the right; true when it was clicked.
pub(crate) fn footer(ui: &mut Ui, palette: &Palette, ready: bool, label: &str) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    let esc_w = deco::line(ui, "Esc", palette.text_font(10.5), palette.text, 60.0).size().x + 10.0;
    deco::keycap(ui, palette, pos2(rect.left() + esc_w, rect.center().y), "Esc", palette.text_tertiary);
    let label_w = deco::line(ui, label, palette.medium_font(13.0), palette.text, 100.0).size().x;
    let enter_w = deco::line(ui, "Enter", palette.text_font(10.5), palette.text, 60.0).size().x + 10.0;
    let button = Rect::from_min_max(pos2(rect.right() - label_w - enter_w - 40.0, rect.top()), rect.max);
    let response = deco::wide_button(ui, palette, button, "tag-editor-create", label, "Enter", true);
    if !ready {
        ui.painter().rect_filled(button, CornerRadius::same(8), palette.floating.gamma_multiply(0.5));
    }
    response.clicked()
}
