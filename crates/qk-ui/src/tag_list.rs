//! Settings › Tags: every tag in its display order, with how many files
//! carry it. Drag a row to reorder; click it to rename and recolour it in
//! place; ⋯ (or the bin while editing) deletes it after the app asks.

use egui::{Align2, Color32, CornerRadius, CursorIcon, Id, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::{Config, TagDef};

use crate::color::{self, SUGGESTED};
use crate::deco;
use crate::icons::{Icon, paint};
use crate::settings::{Page, SettingsAction, SettingsView, outline_button};
use crate::status_bar;
use crate::tag_editor::{self, ColorPick};
use crate::theme::Palette;

const HEADER_H: f32 = 30.0;
const ROW_H: f32 = 40.0;
/// The swatches under the row being edited.
const SWATCHES_H: f32 = 35.0;
/// The hue and lightness strips and the hex, when the custom colour is open.
const PICKER_H: f32 = 98.0;
const SWATCH: f32 = 18.0;

/// The tag being edited, kept in egui's memory between frames.
#[derive(Clone, Debug, PartialEq)]
struct Editing {
    id: String,
    name: String,
    pick: ColorPick,
    fresh: bool,
}

fn editing_id() -> Id {
    Id::unique("quack-tag-list-editing")
}

fn drag_id() -> Id {
    Id::unique("quack-tag-list-drag")
}

/// Where each part of a row sits, from its rect.
struct Columns {
    grip: egui::Pos2,
    dot: egui::Pos2,
    name_left: f32,
    count_right: f32,
    menu: Rect,
}

fn columns(row: Rect) -> Columns {
    let y = row.top() + ROW_H / 2.0;
    let menu = Rect::from_center_size(pos2(row.right() - 20.0, y), Vec2::splat(24.0));
    Columns {
        grip: pos2(row.left() + 19.0, y),
        dot: pos2(row.left() + 43.0, y),
        name_left: row.left() + 60.0,
        count_right: menu.left() - 12.0,
        menu,
    }
}

pub(crate) fn show(page: &mut Page, config: &mut Config, view: &SettingsView) {
    let palette = page.palette;
    let ctx = page.ui.ctx().clone();
    let mut editing: Option<Editing> = ctx.data(|d| d.get_temp(editing_id()));
    // A tag deleted or gone while edited ends its edit.
    if editing.as_ref().is_some_and(|e| !config.tags.iter().any(|t| t.id == e.id)) {
        editing = None;
    }

    let extra = |e: &Editing| SWATCHES_H + if e.pick.custom { PICKER_H } else { 0.0 };
    let edit_h = editing.as_ref().map_or(0.0, extra);
    let rows_h = ROW_H * config.tags.len().max(1) as f32 + edit_h;
    let (frame, _) = page.ui.allocate_exact_size(vec2(page.width, HEADER_H + rows_h), Sense::hover());
    let painter = page.ui.painter().clone();
    let radius = CornerRadius::same(palette.m.panel_radius);
    painter.rect_filled(frame, radius, palette.sidebar);
    painter.rect_stroke(frame, radius, Stroke::new(palette.m.rule, palette.separator), StrokeKind::Inside);

    let header = Rect::from_min_size(frame.min, vec2(frame.width(), HEADER_H));
    let cols = columns(header);
    let label = |rect: Rect, text: &str, right: bool| {
        let font = palette.text_font(11.0);
        if right {
            deco::label_right(page.ui, rect, text, font, palette.text_tertiary);
        } else {
            deco::label_in(page.ui, rect, text, font, palette.text_tertiary);
        }
    };
    label(Rect::from_min_max(pos2(cols.name_left, header.top()), header.max), tr!("Name", "Nome"), false);
    label(Rect::from_min_max(header.min, pos2(cols.count_right, header.bottom())), tr!("Files", "Arquivos"), true);
    deco::rule(
        &painter,
        pos2(header.left(), header.bottom() - 0.5),
        pos2(header.right(), header.bottom() - 0.5),
        palette.separator,
        palette,
    );

    if config.tags.is_empty() {
        let empty = Rect::from_min_max(pos2(cols.name_left, header.bottom()), frame.max);
        deco::label_in(page.ui, empty, tr!("No tags", "Nenhuma tag"), palette.text_font(13.0), palette.text_tertiary);
    }

    // Dragging: only while nothing is edited, so every row is one height.
    let count = config.tags.len();
    let dragging: Option<usize> = ctx
        .data(|d| d.get_temp::<usize>(drag_id()))
        .filter(|&i| editing.is_none() && i < count);
    if dragging.is_none() {
        ctx.data_mut(|d| d.remove::<usize>(drag_id()));
    }
    let pointer_y = ctx.pointer_interact_pos().map(|p| p.y);
    let top = header.bottom();
    let landing = dragging
        .zip(pointer_y)
        .map(|(_, y)| (((y - top) / ROW_H - 0.5).round().max(0.0) as usize).min(count.saturating_sub(1)));
    let slot = |i: usize| match (dragging, landing) {
        (Some(from), Some(to)) => {
            let k = if i > from { i - 1 } else { i };
            if k >= to { k + 1 } else { k }
        }
        _ => i,
    };

    let mut y = top;
    let mut start_edit: Option<usize> = None;
    let mut released = false;
    let mut edit_done = false;
    for (i, tag) in config.tags.iter_mut().enumerate() {
        let is_edited = editing.as_ref().is_some_and(|e| e.id == tag.id);
        let height = if is_edited { ROW_H + edit_h } else { ROW_H };
        let row_y = if dragging.is_some() { top + slot(i) as f32 * ROW_H } else { y };
        y += height;
        let row = Rect::from_min_size(pos2(frame.left(), row_y), vec2(frame.width(), height));
        if i + 1 < count && dragging.is_none() {
            deco::rule(
                &painter,
                pos2(row.left(), row.bottom() - 0.5),
                pos2(row.right(), row.bottom() - 0.5),
                palette.separator,
                palette,
            );
        }
        if dragging == Some(i) {
            continue;
        }
        let line = Rect::from_min_size(row.min, vec2(row.width(), ROW_H));
        let cols = columns(line);
        let tag_count = view.tag_counts.get(&tag.bit).copied();

        if let (true, Some(edit)) = (is_edited, editing.as_mut()) {
            painter.rect_filled(row.shrink(1.0), CornerRadius::ZERO, palette.selection);
            grip(&painter, palette, cols.grip);
            dot(&painter, cols.dot, edit.pick.color, 5.0);
            let (done, delete) = edit_row(page, row, &cols, tag, tag_count, edit);
            if delete {
                page.act(SettingsAction::DeleteTag(tag.id.clone()));
            }
            edit_done |= done;
            continue;
        }

        let response =
            page.ui.interact(line, Id::unique(("quack-tag-row", &tag.id)), Sense::click_and_drag());
        let menu_hovered = page.ui.rect_contains_pointer(cols.menu);
        if response.hovered() && dragging.is_none() {
            painter.rect_filled(line.shrink(1.0), CornerRadius::same(palette.m.panel_radius - 1), palette.hover);
        }
        row_face(page.ui, &painter, palette, line, tag, tag_count);
        if let Some(choice) = row_menu(page.ui, palette, cols.menu, &tag.id) {
            match choice {
                MenuChoice::Edit => start_edit = Some(i),
                MenuChoice::Delete => page.act(SettingsAction::DeleteTag(tag.id.clone())),
            }
        }
        if response.clicked() && !menu_hovered {
            start_edit = Some(i);
        }
        if response.drag_started() && !menu_hovered && editing.is_none() {
            ctx.data_mut(|d| d.insert_temp(drag_id(), i));
        }
        if response.drag_stopped() {
            released = true;
        }
        if response.hovered() && !menu_hovered {
            ctx.set_cursor_icon(if editing.is_none() { CursorIcon::Grab } else { CursorIcon::PointingHand });
        }
    }

    if let (Some(from), Some(y)) = (dragging, pointer_y) {
        let to = landing.unwrap_or(from);
        let layer = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, drag_id()));
        let line_y = top + to as f32 * ROW_H;
        layer.line_segment(
            [pos2(frame.left() + 6.0, line_y), pos2(frame.right() - 6.0, line_y)],
            Stroke::new(2.0, palette.text),
        );
        let lifted = Rect::from_min_size(pos2(frame.left() + 10.0, y - ROW_H * 0.5 + 10.0), vec2(frame.width() - 6.0, ROW_H));
        layer.add(deco::float_shadow(palette, 8, 20).as_shape(lifted, CornerRadius::same(7)));
        layer.rect_filled(lifted, CornerRadius::same(7), palette.raised);
        if let Some(tag) = config.tags.get(from) {
            row_face(page.ui, &layer, palette, lifted, tag, view.tag_counts.get(&tag.bit).copied());
        }
        ctx.set_cursor_icon(CursorIcon::Grabbing);
        if released || !ctx.input(|i| i.pointer.any_down()) {
            ctx.data_mut(|d| d.remove::<usize>(drag_id()));
            if to != from && from < config.tags.len() {
                let moved = config.tags.remove(from);
                config.tags.insert(to.min(config.tags.len()), moved);
            }
        }
    } else if dragging.is_some() && !ctx.input(|i| i.pointer.any_down()) {
        ctx.data_mut(|d| d.remove::<usize>(drag_id()));
    }

    if edit_done {
        editing = None;
    }
    if let Some(i) = start_edit {
        let tag = &config.tags[i];
        let color = color::parse_hex(&tag.color).unwrap_or(Color32::GRAY);
        editing = Some(Editing { id: tag.id.clone(), name: tag.name.clone(), pick: ColorPick::new(color), fresh: true });
    }
    ctx.data_mut(|d| match editing {
        Some(e) => {
            d.insert_temp(editing_id(), e);
        }
        None => d.remove::<Editing>(editing_id()),
    });

    page.gap(10.0);
    let (line, _) = page.ui.allocate_exact_size(vec2(page.width, palette.m.info_button_h), Sense::hover());
    if config.tags.len() < qk_core::tags::MAX_TAGS
        && outline_button(page.ui, palette, line.min, tr!("New tag", "Nova tag"), Some(Icon::Plus), true)
    {
        page.act(SettingsAction::NewTag);
    }
}

/// A row at rest: grip, dot, name, file count.
fn row_face(ui: &Ui, painter: &egui::Painter, palette: &Palette, line: Rect, tag: &TagDef, count: Option<i64>) {
    let cols = columns(line);
    grip(painter, palette, cols.grip);
    dot(painter, cols.dot, crate::tag_set::color_of(tag), 5.0);
    let mut name = Rect::from_min_max(pos2(cols.name_left, line.top()), pos2(cols.count_right - 64.0, line.bottom()));
    if let Some(count) = count {
        let text = status_bar::grouped(count.max(0) as usize);
        let rect = Rect::from_min_max(pos2(cols.count_right - 64.0, line.top()), pos2(cols.count_right, line.bottom()));
        let galley = deco::line(ui, &text, palette.text_font(12.0), palette.text_tertiary, 64.0);
        let pos = pos2(rect.right() - galley.size().x, rect.center().y - galley.size().y * 0.5);
        painter.galley(pos, galley, palette.text_tertiary);
    } else {
        name.max.x = cols.count_right;
    }
    let galley = deco::line(ui, &tag.name, palette.text_font(13.0), palette.text, name.width());
    painter.galley(pos2(name.left(), name.center().y - galley.size().y * 0.5), galley, palette.text);
}

fn grip(painter: &egui::Painter, palette: &Palette, center: egui::Pos2) {
    paint(painter, Rect::from_center_size(center, Vec2::splat(14.0)), Icon::Grip, palette.text_tertiary.gamma_multiply(0.55));
}

fn dot(painter: &egui::Painter, center: egui::Pos2, color: Color32, r: f32) {
    painter.circle_filled(center, r, color);
    painter.circle_stroke(center, r - 0.5, Stroke::new(1.0, Color32::from_black_alpha(64)));
}

enum MenuChoice {
    Edit,
    Delete,
}

/// The ⋯ at the row's end: Rename, Color, Delete.
fn row_menu(ui: &mut Ui, palette: &Palette, rect: Rect, id: &str) -> Option<MenuChoice> {
    let response = deco::icon_button(ui, palette, rect, &format!("tag-menu-{id}"), Icon::Dots, true);
    let mut choice = None;
    egui::Popup::menu(&response).width(palette.m.menu_w).show(|ui| {
        crate::menu::begin(ui, palette);
        for (icon, label, pick) in [
            (Icon::Pen, tr!("Rename", "Renomear"), MenuChoice::Edit),
            (Icon::Tag, tr!("Color", "Cor"), MenuChoice::Edit),
            (Icon::Trash, tr!("Delete", "Apagar"), MenuChoice::Delete),
        ] {
            if crate::menu::row(ui, palette, Some(icon), label, true).0.clicked() {
                choice = Some(pick);
                ui.close();
            }
        }
    });
    choice
}

/// The row being edited: the name field, the bin, the swatches under it and,
/// for a custom colour, the strips. Returns (done, delete).
fn edit_row(
    page: &mut Page,
    row: Rect,
    cols: &Columns,
    tag: &mut TagDef,
    count: Option<i64>,
    edit: &mut Editing,
) -> (bool, bool) {
    let palette = page.palette;
    let ui = &mut *page.ui;

    // The name field, from just left of the name column to the count's.
    let field = Rect::from_min_max(
        pos2(cols.name_left - 9.0, cols.dot.y - 14.0),
        pos2(cols.count_right - 76.0, cols.dot.y + 14.0),
    );
    let radius = CornerRadius::same(7);
    ui.painter().rect_filled(field, radius, palette.content);
    ui.painter().rect_stroke(field, radius, Stroke::new(1.0, palette.separator_strong), StrokeKind::Inside);
    let key = deco::keycap(ui, palette, pos2(field.right() - 6.0, field.center().y), "Enter", palette.text_tertiary);
    let text_rect = Rect::from_min_max(pos2(field.left() + 8.0, field.top()), pos2(key.left() - 6.0, field.bottom()));
    // Before the field: a single-line edit consumes the Enter that ends it.
    let (escape, enter) = ui.ctx().input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    let response = child.add(
        egui::TextEdit::singleline(&mut edit.name)
            .id(Id::unique(("quack-tag-list-name", &tag.id)))
            .frame(egui::Frame::NONE)
            .font(palette.medium_font(13.0))
            .text_color(palette.text)
            .char_limit(qk_core::tags::MAX_NAME_CHARS)
            .align(Align2([egui::Align::Min, egui::Align::Center]))
            .desired_width(text_rect.width())
            .min_size(vec2(0.0, field.height())),
    );
    // The name keeps the keyboard while nothing else (the hex, the new-tag
    // popover) has taken it.
    if edit.fresh {
        edit.fresh = false;
        response.request_focus();
    }

    if let Some(count) = count {
        let rect = Rect::from_min_max(pos2(cols.count_right - 64.0, field.top()), pos2(cols.count_right, field.bottom()));
        deco::label_right(ui, rect, &status_bar::grouped(count.max(0) as usize), palette.text_font(12.0), palette.text_tertiary);
    }
    let delete = deco::icon_button(ui, palette, cols.menu, &format!("tag-delete-{}", tag.id), Icon::Trash, true)
        .on_hover_text(tr!("Delete", "Apagar"))
        .clicked();

    // Swatches: the twelve, a hairline, the custom one.
    let y = row.top() + ROW_H + 2.0 + SWATCH / 2.0;
    let mut x = cols.name_left + SWATCH / 2.0;
    for (index, hex) in SUGGESTED.iter().enumerate() {
        let Some(color) = color::parse_hex(hex) else { continue };
        let on = !edit.pick.custom && edit.pick.color == color;
        if tag_editor::swatch_sized(ui, palette, pos2(x, y), SWATCH, ("list", index), Some(color), on).clicked() {
            edit.pick.set_color(color, false);
        }
        x += SWATCH + 10.0;
    }
    // x is one step past the last swatch: the hairline sits in the gap after it.
    ui.painter().line_segment(
        [pos2(x - 11.0, y - SWATCH / 2.0), pos2(x - 11.0, y + SWATCH / 2.0)],
        Stroke::new(1.0, palette.separator_strong),
    );
    x += 7.0;
    let fill = edit.pick.custom.then_some(edit.pick.color);
    if tag_editor::swatch_sized(ui, palette, pos2(x, y), SWATCH, ("list-custom", 0), fill, edit.pick.custom)
        .on_hover_text(tr!("Custom", "Personalizada"))
        .clicked()
    {
        edit.pick.custom = true;
        edit.pick.follow_strips();
    }
    let hex_id = tag_editor::hex_id("list");
    let was_hex_focused = ui.memory(|m| m.has_focus(hex_id));
    if edit.pick.custom {
        let area = Rect::from_min_size(pos2(cols.name_left, y + SWATCH / 2.0 + 14.0), vec2(244.0, PICKER_H - 14.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
        child.spacing_mut().item_spacing = Vec2::ZERO;
        tag_editor::picker(&mut child, palette, &mut edit.pick, "list");
    }
    let is_hex_focused = ui.memory(|m| m.has_focus(hex_id));

    // The colour applies once picked (a strip on release); the name on Enter.
    let hex = color::to_hex(edit.pick.color);
    if tag.color != hex && !ui.ctx().input(|i| i.pointer.any_down()) {
        tag.color = hex;
    }
    // Whether the field surrendered the key this frame or still holds it,
    // Enter and Escape count only when they were meant for it.
    let mine = response.lost_focus() || response.has_focus() || was_hex_focused || is_hex_focused;
    let mut done = mine && escape;
    if mine && enter {
        let name = qk_core::tags::clean_name(&edit.name);
        let set = crate::tag_set::get(ui.ctx());
        let taken = name.as_ref().is_some_and(|n| {
            set.iter().any(|(other, _)| other.id != tag.id && other.name.eq_ignore_ascii_case(n))
        });
        if let (Some(name), false) = (name, taken) {
            tag.name = name;
            done = true;
        }
    }
    (done, delete)
}
