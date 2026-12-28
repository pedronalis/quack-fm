//! The trash as a place: what was deleted, where it came from and when, with
//! Restore and Empty Trash at the top.

use egui::{CornerRadius, CursorIcon, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::{Entry, EntryKind};

use crate::deco;
use crate::icons::{Icon, paint};
use crate::theme::Palette;
use crate::thumbs::{self, ThumbCache};

/// One trashed item as the list draws it.
pub struct TrashRow {
    /// The item inside the trash, under its original name.
    pub entry: Entry,
    /// "~/Documents/Clients/Acme".
    pub from: String,
    /// "Today, 13:41".
    pub deleted: String,
    pub size: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrashAction {
    Select(usize),
    /// Double click: a closer look, since a trashed file does not open.
    Look(usize),
    Restore,
    Empty,
}

/// `summary` is "23 items · 4.2 GB"; `None` while the trash is being read.
/// `reveal` scrolls the selected row into view (it moved by keyboard).
pub fn show(
    ui: &mut Ui,
    palette: &Palette,
    rows: &[TrashRow],
    summary: Option<&str>,
    selected: Option<usize>,
    reveal: bool,
    thumbs: &mut ThumbCache,
) -> Option<TrashAction> {
    let m = &palette.m;
    let full = ui.max_rect();
    let mut action = None;
    let inner = Rect::from_min_max(
        pos2(full.left() + m.page_pad, full.top() + 18.0),
        pos2(full.right() - m.page_pad, full.bottom()),
    );

    // Title and size on the left, the two actions on the right.
    let head = Rect::from_min_size(inner.min, vec2(inner.width(), m.page_bar_h));
    let title = deco::label_in(ui, head, tr!("Trash", "Lixeira"), palette.medium_font(13.5), palette.text);
    if let Some(summary) = summary.filter(|_| !rows.is_empty()) {
        let meta = Rect::from_min_max(pos2(title.right() + 12.0, head.top()), head.max);
        deco::label_in(ui, meta, summary, palette.text_font(12.5), palette.text_tertiary);
    }
    let empty = bar_button(ui, palette, head.right(), head, None, tr!("Empty Trash", "Esvaziar Lixeira"), !rows.is_empty());
    let restore = bar_button(
        ui,
        palette,
        empty.rect.left() - 8.0,
        head,
        Some(Icon::Restore),
        tr!("Restore", "Restaurar"),
        selected.is_some(),
    );
    if restore.clicked {
        action = Some(TrashAction::Restore);
    }
    if empty.clicked {
        action = Some(TrashAction::Empty);
    }

    let body_top = head.bottom() + 12.0;
    if summary.is_some() && rows.is_empty() {
        let body = Rect::from_min_max(pos2(full.left(), body_top), full.max);
        deco::empty_state(ui, body, palette, Some(Icon::Trash), tr!("The Trash is empty", "Lixeira vazia"), "");
        return action;
    }

    // Column titles; "Deleted" is the order, newest first.
    let header =
        Rect::from_min_size(pos2(inner.left(), body_top), vec2(inner.width(), palette.m.list_header_h));
    let head_cells = cells(palette, header.shrink2(vec2(12.0, 0.0)));
    let font = palette.label_font();
    deco::label_in(ui, head_cells.name, tr!("Name", "Nome"), font.clone(), palette.text_tertiary);
    deco::label_in(ui, head_cells.from, tr!("Original location", "Local original"), font.clone(), palette.text_tertiary);
    let drawn = deco::label_in(ui, head_cells.deleted, tr!("Deleted", "Apagado"), font.clone(), palette.text_secondary);
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(drawn.right() + 9.0, drawn.center().y), Vec2::splat(11.0)),
        Icon::ChevronDown,
        palette.text_secondary,
    );
    deco::label_right(ui, head_cells.size, tr!("Size", "Tamanho"), font, palette.text_tertiary);
    deco::rule(
        ui.painter(),
        pos2(header.left(), header.bottom() - 0.5),
        pos2(header.right(), header.bottom() - 0.5),
        palette.separator,
        palette,
    );

    let body = Rect::from_min_max(pos2(full.left(), header.bottom()), full.max);
    let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
    let scroll = egui::ScrollArea::vertical().id_salt("quack-trash").auto_shrink([false, false]);
    // Rows touch: show_rows counts their height with this spacing.
    body_ui.spacing_mut().item_spacing = Vec2::ZERO;
    scroll.show_rows(&mut body_ui, palette.m.row_h, rows.len(), |ui, range| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        // Where the selected row sits in the list, drawn or not; the list
        // scrolls only as far as it takes to show it.
        let first_top = ui.cursor().top();
        if let Some(index) = selected.filter(|_| reveal) {
            let top = first_top + (index as f32 - range.start as f32) * m.row_h;
            let target = Rect::from_min_size(pos2(ui.max_rect().left(), top), vec2(1.0, m.row_h));
            ui.scroll_to_rect_animation(target, None, egui::style::ScrollAnimation::none());
            // The scroll lands on the next frame: draw it.
            ui.ctx().request_repaint();
        }
        for index in range {
            let item = &rows[index];
            let (line, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), palette.m.row_h), Sense::click());
            let row = Rect::from_min_max(pos2(inner.left(), line.top()), pos2(inner.right(), line.bottom()));
            let is_selected = selected == Some(index);
            let painter = ui.painter().clone();
            let hover_id = egui::Id::unique(("quack-hover", &item.entry.path));
            deco::row_bg(ui, &painter, row, palette, is_selected, (hover_id, response.hovered()));
            if !is_selected {
                deco::rule(
                    &painter,
                    pos2(row.left(), row.bottom() - 0.5),
                    pos2(row.right(), row.bottom() - 0.5),
                    palette.separator,
                    palette,
                );
            }

            let c = cells(palette, row.shrink2(vec2(12.0, 0.0)));
            let art = Rect::from_center_size(pos2(c.name.left() + 14.0, row.center().y), vec2(26.0, 18.0));
            if item.entry.kind == EntryKind::Dir || !thumbs::paint(ui, palette, thumbs, &item.entry, art, true) {
                // The trashed folder is no longer a place: its plain folder.
                let kind = crate::art::for_name(&item.entry.display_name(), item.entry.kind);
                crate::art::paint(&painter, Rect::from_center_size(art.center(), Vec2::splat(20.0)), kind);
            }
            let name = Rect::from_min_max(
                pos2(c.name.left() + 42.0, row.top()),
                pos2(c.name.right() - 12.0, row.bottom()),
            );
            deco::label_in(ui, name, &item.entry.display_name(), palette.text_font(13.0), palette.text);
            let meta = palette.text_font(13.0);
            deco::label_in(ui, c.from, &item.from, meta.clone(), palette.text_secondary);
            deco::label_in(ui, c.deleted, &item.deleted, meta.clone(), palette.text_secondary);
            deco::label_right(ui, c.size, &item.size, meta, palette.text_secondary);

            if response.double_clicked() {
                action = Some(TrashAction::Look(index));
            } else if response.clicked() || response.secondary_clicked() {
                action = Some(TrashAction::Select(index));
            }
        }
    });
    action
}

struct Cells {
    name: Rect,
    from: Rect,
    deleted: Rect,
    size: Rect,
}

fn cells(palette: &Palette, row: Rect) -> Cells {
    let size_w = palette.m.trash_size_w;
    let deleted_w = palette.m.trash_deleted_w;
    let name_w = (row.width() - size_w - deleted_w) * 0.47;
    let x0 = row.left();
    let x1 = x0 + name_w;
    let x3 = row.right() - size_w;
    let x2 = x3 - deleted_w;
    let span = |a: f32, b: f32| Rect::from_min_max(pos2(a, row.top()), pos2(b, row.bottom()));
    Cells {
        name: span(x0, x1),
        from: span(x1, x2 - 12.0),
        deleted: span(x2, x3),
        size: span(x3, row.right()),
    }
}

struct BarButton {
    rect: Rect,
    clicked: bool,
}

/// An outlined button for the bar above the list, sized to its label and
/// ending at `right`; dimmed when it has nothing to act on.
fn bar_button(
    ui: &Ui,
    palette: &Palette,
    right: f32,
    bar: Rect,
    icon: Option<Icon>,
    label: &str,
    enabled: bool,
) -> BarButton {
    let color = if enabled { palette.text } else { palette.text_disabled };
    let text = deco::line(ui, label, palette.medium_font(12.5), color, bar.width());
    let icon_w = if icon.is_some() { 20.0 } else { 0.0 };
    let width = text.size().x + icon_w + 28.0;
    let rect = Rect::from_min_max(pos2(right - width, bar.top()), pos2(right, bar.bottom()));
    let response = ui.interact(rect, egui::Id::unique(("quack-bar-button", label)), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let radius = CornerRadius::same(palette.m.item_radius + 2);
    if enabled && response.hovered() {
        ui.painter().rect_filled(rect, radius, palette.hover);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    ui.painter().rect_stroke(rect, radius, Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    let left = rect.left() + 14.0;
    if let Some(icon) = icon {
        paint(
            ui.painter(),
            Rect::from_center_size(pos2(left + 6.0, rect.center().y), Vec2::splat(13.0)),
            icon,
            color,
        );
    }
    ui.painter().galley(pos2(left + icon_w, rect.center().y - text.size().y * 0.5), text, color);
    BarButton { rect, clicked: enabled && response.clicked() }
}
