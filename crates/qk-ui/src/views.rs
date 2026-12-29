//! List and icon grid views. Both operate on the focused directory's entries and
//! share selection state with the columns view, so switching views keeps the
//! current selection and the keyboard keeps working.

use egui::{Align, Color32, CornerRadius, CursorIcon, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};

use qk_core::{
    DateStyle, DirSize, Entry, EntryKind, ListColumn, SortKey, SortOrder, format_count,
    format_size, kind_label,
};

use std::collections::{BTreeSet, HashMap};
use qk_core::date_labels::{DateClock, DisplayDay};
use crate::sections::Sections;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::art;
use crate::deco;
use crate::icons::{Icon, paint};
use crate::marquee::{self, Viewport};
use crate::menu::{self, MenuAction, MenuContext};
use crate::preview_cache::PreviewCache;
use crate::rename::{self, InlineEdit};
use crate::theme::Palette;
use crate::thumbs::{self, ThumbCache};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewAction {
    Select(usize),
    /// Right click: selects the row unless it is already part of the selection.
    Point(usize),
    Open(usize),
    /// The wheel button on an item: a folder opens in a tab behind this one.
    OpenInBackground(usize),
    Expand(usize),
    SortBy(SortKey),
    /// A row's context menu; right click also selects the row.
    Menu {
        index: usize,
        action: MenuAction,
    },
    BackgroundMenu(MenuAction),
    /// Items let go on a folder.
    Drop(crate::dnd::Dropped),
    /// The selection rectangle: the items it touches this frame.
    Marquee { items: BTreeSet<usize>, started: bool },
    /// A list column's edge dragged (`None`: double clicked back).
    ResizeColumn { column: ListColumn, width: Option<u16> },
}

/// The row of an edit that has not been brought into view yet; marks it done.
pub(crate) fn edit_target(edit: Option<&mut InlineEdit>, entries: &[Entry]) -> Option<usize> {
    let edit = edit.filter(|e| e.scroll_pending)?;
    let index = entries.iter().position(|e| e.path == edit.path)?;
    edit.scroll_pending = false;
    Some(index)
}

/// Right click on a row: selects it and offers the item menu.
fn item_menu(
    response: &egui::Response,
    palette: &Palette,
    cx: MenuContext,
    (entries, selected): (&[Entry], &BTreeSet<usize>),
    index: usize,
    out: &mut Option<ViewAction>,
) {
    let entry = &entries[index];
    if response.secondary_clicked() {
        *out = Some(ViewAction::Point(index));
    }
    if response.middle_clicked() {
        *out = Some(ViewAction::OpenInBackground(index));
    }
    response.context_menu(|ui| {
        let count = menu::target_count(entries, selected, index);
        let target = menu::MenuTarget {
            is_dir: entry.is_dir(),
            broken_symlink: entry.kind == EntryKind::Symlink && entry.link_target.is_some(),
            path: &entry.path,
            tags: &entry.tags,
            count,
            selected_count: if selected.contains(&index) { selected.len() } else { 1 },
        };
        let picked = if cx.recent { menu::recent_menu(ui, palette, cx, target) } else { menu::row_menu(ui, palette, cx, target) };
        if let Some(action) = picked {
            *out = Some(ViewAction::Menu { index, action });
        }
    });
}

/// The empty-space menu, on whatever the rows left uncovered (none in
/// Recents). Its response also starts the selection rectangle.
fn background_menu(
    ui: &mut Ui,
    palette: &Palette,
    cx: MenuContext,
    rect: Rect,
    out: &mut Option<ViewAction>,
) -> egui::Response {
    let response = ui.interact(rect, ui.scope_id().with("quack-view-background"), Sense::click_and_drag());
    if cx.recent {
        return response;
    }
    response.context_menu(|ui| {
        if let Some(action) = menu::background_menu(ui, palette, cx) {
            *out = Some(ViewAction::BackgroundMenu(action));
        }
    });
    response
}

fn band_action(band: Option<marquee::Band>) -> Option<ViewAction> {
    band.map(|b| ViewAction::Marquee { items: b.items, started: b.started })
}

/// Nothing to show: an empty folder, or Recents with nothing in it.
fn empty_view(ui: &Ui, rect: Rect, palette: &Palette, cx: MenuContext) {
    if cx.recent {
        deco::empty_state(ui, rect, palette, Some(Icon::Restore), tr!("No recent files", "Nenhum arquivo recente"), "");
    } else {
        deco::empty_state(ui, rect, palette, Some(Icon::Folder), tr!("Empty folder", "Pasta vazia"), tr!("Paste or drag files here.", "Cole ou arraste arquivos para cá."));
    }
}

/// Side padding of the content area around both views.
const PAD_X: f32 = 22.0;

/// "48 items" for folders, the size for files.
fn size_text(entry: &Entry) -> String {
    match entry.kind {
        EntryKind::Dir => entry.children.map(format_count).unwrap_or_default(),
        _ => entry.size.map(format_size).unwrap_or_default(),
    }
}

/// Updated by the status worker, so drawing never queries the local timezone.
pub fn set_date_clock(ctx: &egui::Context, clock: DateClock) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique("date-clock"), clock));
}

pub fn display_day(ctx: &egui::Context) -> DisplayDay {
    ctx.data(|data| data.get_temp::<DateClock>(egui::Id::unique("date-clock")))
        .unwrap_or_default().day(SystemTime::now())
}

/// What the list shows besides the names, from Settings › List.
pub struct ListLook<'a> {
    /// The columns after the name, in order.
    pub columns: &'a [ListColumn],
    pub dates: DateStyle,
    /// Cached folder sizes in bytes,
    /// when the list shows bytes instead of item counts.
    pub folder_bytes: Option<&'a HashMap<PathBuf, DirSize>>,
    /// Filled while drawing: the folders on screen, for their sizes in bytes.
    pub visible_dirs: Vec<PathBuf>,
    /// The name being renamed in place, if it is in this folder.
    pub edit: Option<&'a mut InlineEdit>,
    /// Columns dragged to a width of their own, at standard text size.
    pub widths: &'a std::collections::BTreeMap<ListColumn, u16>,
}

/// Space between two columns.
const COLUMN_GAP: f32 = 20.0;

/// A column's width and whether its text sits on the right.
fn column_shape(column: ListColumn, dates: DateStyle) -> (f32, bool) {
    let date_w = if dates == DateStyle::Full { 132.0 } else { 116.0 };
    match column {
        ListColumn::Added | ListColumn::Modified | ListColumn::Created | ListColumn::Accessed => (date_w, false),
        ListColumn::Size => (96.0, true),
        ListColumn::Kind => (150.0, false),
        ListColumn::Tags => (64.0, false),
        ListColumn::Duration => (72.0, true),
        ListColumn::Dimensions => (104.0, true),
    }
}

fn column_sort(column: ListColumn) -> Option<SortKey> {
    match column {
        ListColumn::Added => Some(SortKey::Added),
        ListColumn::Size => Some(SortKey::Size),
        ListColumn::Kind => Some(SortKey::Kind),
        ListColumn::Modified => Some(SortKey::Modified),
        ListColumn::Created => Some(SortKey::Created),
        ListColumn::Accessed => Some(SortKey::Accessed),
        ListColumn::Tags | ListColumn::Duration | ListColumn::Dimensions => None,
    }
}

/// The name's cell and one cell per column. `scale` is the text size: wider
/// text, wider columns, as long as the name keeps a third of the row.
fn cells(row: Rect, scale: f32, look: &ListLook) -> (Rect, [Rect; ListColumn::ALL.len()]) {
    let mut shapes = [(0.0, false); ListColumn::ALL.len()];
    for (out, shape) in shapes.iter_mut().zip(look
        .columns
        .iter()
        .map(|c| {
            let (w, right) = column_shape(*c, look.dates);
            (look.widths.get(c).map_or(w, |&w| f32::from(w)), right)
        })) { *out = shape; }
    let shapes = &shapes[..look.columns.len()];
    let fixed: f32 = shapes.iter().map(|(w, _)| w + COLUMN_GAP).sum();
    let scale = if fixed > 0.0 { scale.min(row.width() * 2.0 / 3.0 / fixed).max(0.0) } else { scale };
    let mut right = row.right();
    let mut rects = [Rect::NOTHING; ListColumn::ALL.len()];
    for (i, (w, _)) in shapes.iter().enumerate().rev() {
        rects[i] = Rect::from_min_max(pos2(right - w * scale, row.top()), pos2(right, row.bottom()));
        right -= (w + COLUMN_GAP) * scale;
    }
    let name = Rect::from_min_max(row.min, pos2(right + COLUMN_GAP * scale, row.bottom()));
    (name, rects)
}

/// "0:42" or "1:02:03".
fn length_text(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

fn cell_text(entry: &Entry, column: ListColumn, look: &ListLook, thumbs: &ThumbCache, day: DisplayDay) -> String {
    match column {
        ListColumn::Added | ListColumn::Modified | ListColumn::Created | ListColumn::Accessed => {
            entry.date_text(column, look.dates, day)
        }
        ListColumn::Size => match (entry.kind, look.folder_bytes) {
            (EntryKind::Dir, Some(sizes)) => match sizes.get(&entry.path) {
                Some(size) => match size.capped {
                    false => format_size(size.bytes),
                    true => trf!("over {}", "mais de {}", format_size(size.bytes)),
                },
                _ => "…".to_string(),
            },
            _ => size_text(entry),
        },
        ListColumn::Kind => kind_label(entry),
        ListColumn::Tags => String::new(),
        // A thumbnail made after the listing brings the length with it.
        ListColumn::Duration => entry
            .media
            .as_ref()
            .and_then(|m| m.length_ms)
            .or_else(|| thumbs.length_ms(&entry.path, entry.mtime))
            .map(length_text)
            .unwrap_or_default(),
        ListColumn::Dimensions => {
            entry.media.as_ref().and_then(|m| m.size).map(|(w, h)| format!("{w} × {h}")).unwrap_or_default()
        }
    }
}

/// The end of the selection the keyboard moved: Shift+Down grows its last
/// item, Shift+Up its first; a single item is itself.
fn moved_end(ui: &Ui, id: egui::Id, selected: &BTreeSet<usize>) -> Option<usize> {
    let ends = selected.first().copied().zip(selected.last().copied());
    let seen: Option<(usize, usize)> = ui.data(|d| d.get_temp(id.with("ends")));
    if let Some(ends) = ends {
        ui.data_mut(|d| d.insert_temp(id.with("ends"), ends));
    }
    let (first, last) = ends?;
    match seen {
        Some((seen_first, seen_last)) if first != seen_first && last == seen_last => Some(first),
        _ => Some(last),
    }
}

pub fn list_view(
    ui: &mut Ui,
    palette: &Palette,
    entries: &[Entry],
    selected: &BTreeSet<usize>,
    cx: MenuContext,
    thumbs: &mut ThumbCache,
    look: &mut ListLook,
) -> Option<ViewAction> {
    let day = display_day(ui.ctx());
    let sort = (cx.sort, cx.order);
    let mut action = None;
    let full = ui.max_rect();
    // Two lists can be on screen (two panes): their widgets must not share ids.
    let scope = ui.scope_id();
    // Before the rows, so they win hit-testing.
    let mut background = None;
    let empty = background_menu(ui, palette, cx, full, &mut background);
    let inner = Rect::from_min_max(
        pos2(full.left() + PAD_X, full.top() + 18.0),
        pos2(full.right() - PAD_X, full.bottom()),
    );

    // Header: clickable column titles; the active one carries the order chevron.
    let header = Rect::from_min_size(inner.min, vec2(inner.width(), palette.m.list_header_h));
    let (head_name, head) = cells(header.shrink2(vec2(12.0, 0.0)), palette.text_scale, look);
    let font = palette.label_font();
    let heads = std::iter::once((tr!("Name", "Nome"), head_name, Some(SortKey::Name), false)).chain(
        look.columns.iter().zip(&head).map(|(c, rect)| (c.label(), *rect, column_sort(*c), column_shape(*c, look.dates).1)),
    );
    for (label, rect, key, right) in heads {
        let sense = if key.is_some() { Sense::click() } else { Sense::hover() };
        let response = ui.interact(rect, scope.with("quack-list-head").with(label), sense);
        let active = key == Some(sort.0);
        let color = if response.hovered() && key.is_some() {
            palette.text
        } else if active {
            palette.text_secondary
        } else {
            palette.text_tertiary
        };
        let drawn = if right {
            deco::label_right(ui, rect, label, font.clone(), color)
        } else {
            deco::label_in(ui, rect, label, font.clone(), color)
        };
        if active {
            let chevron = if sort.1 == SortOrder::Ascending { Icon::ChevronDown } else { Icon::ChevronUp };
            let at = if right { drawn.left() - 9.0 } else { drawn.right() + 9.0 };
            paint(
                ui.painter(),
                Rect::from_center_size(pos2(at, rect.center().y), Vec2::splat(11.0)),
                chevron,
                color,
            );
        }
        let Some(key) = key else { continue };
        if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if response.clicked() {
            action = Some(ViewAction::SortBy(key));
        }
    }
    // A grip on each column's left edge, made after the titles so it wins
    // there. Text size scales the widths: the one kept is at standard size.
    // A narrow window squeezes the cells further; the pointer still reads
    // at text size, so the width follows the hand and never runs off.
    let ratio = palette.text_scale;
    let span = header.shrink2(vec2(0.0, header.height() / 4.0)).y_range();
    for ((column, rect), i) in look.columns.iter().zip(&head).zip(0..) {
        let gap = rect.width() * COLUMN_GAP / look.widths.get(column).map_or(column_shape(*column, look.dates).0, |&w| f32::from(w));
        let x = rect.left() - gap * 0.5;
        let grip = crate::grip::edge(ui, palette, scope.with(("quack-list-grip", i)), x, span, crate::grip::Side::Both);
        if grip.hovered() || grip.dragged() {
            ui.painter().vline(x, span, Stroke::new(palette.hairline(), palette.text_tertiary));
        }
        if grip.double_clicked() {
            action = Some(ViewAction::ResizeColumn { column: *column, width: None });
        } else if let Some(at) = grip.interact_pointer_pos().filter(|_| grip.dragged()) {
            let width = ((rect.right() - at.x - gap * 0.5) / ratio).round().max(1.0) as u16;
            action = Some(ViewAction::ResizeColumn { column: *column, width: Some(width) });
        }
    }
    deco::rule(
        ui.painter(),
        pos2(header.left(), header.bottom() - 0.5),
        pos2(header.right(), header.bottom() - 0.5),
        palette.separator,
        palette,
    );

    let body = Rect::from_min_max(pos2(full.left(), header.bottom()), full.max);
    if entries.is_empty() {
        empty_view(ui, body, palette, cx);
        return action.or(background);
    }

    let mut chosen = None;
    let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body));
    let band_id = scope.with("quack-marquee-list");
    let mut scroll = egui::ScrollArea::vertical().id_salt("quack-list-view").auto_shrink([false, false]);
    let folder = entries.first().and_then(|e| e.path.parent());
    let follow_id = scope.with(("quack-follow-list", folder));
    let row_h = palette.m.row_h;
    let sections = Sections::new(cx.headings(entries, day), entries.len(), 1, row_h, 0.0, LIST_HEAD_H);
    if let Some(index) = edit_target(look.edit.as_deref_mut(), entries) {
        scroll = scroll.vertical_scroll_offset((sections.top_of(index) - body.height() * 0.4).max(0.0));
    } else if let Some(offset) = marquee::take_scroll(ui, band_id) {
        scroll = scroll.vertical_scroll_offset(offset.y);
    } else if let Some(offset) = crate::follow::offset(
        ui,
        follow_id,
        moved_end(ui, follow_id, selected).map(|index| sections.top_of(index)),
        crate::follow::Rows { row_h, view_h: body.height() },
    ) {
        scroll = scroll.vertical_scroll_offset(offset);
    }
    let tags_column = look.columns.contains(&ListColumn::Tags);
    let shown = scroll.show_viewport(&mut body_ui, |ui, viewport| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let origin = ui.max_rect().min;
        ui.set_min_size(vec2(ui.available_width(), sections.height));
        let area = Rect::from_min_max(pos2(inner.left(), origin.y), pos2(inner.right(), origin.y));
        sections.paint_headings(ui, palette, area, viewport.min.y, viewport.max.y);
        for (top, index) in sections.rows(viewport.min.y, viewport.max.y).flat_map(|(top, items)| items.map(move |index| (top, index))) {
            let entry = &entries[index];
            let line = Rect::from_min_size(pos2(origin.x, origin.y + top), vec2(ui.available_width(), row_h));
            let row_click = ui.interact(line, scope.with(("quack-list-row", index)), Sense::click());
            let row = Rect::from_min_max(pos2(inner.left(), line.top()), pos2(inner.right(), line.bottom()));
            let (name_cell, column_cells) = cells(row.shrink2(vec2(12.0, 0.0)), palette.text_scale, look);
            // The name carries the file; a drag from the other columns draws
            // the selection rectangle, like the Finder's list.
            let display_name = entry.display_name();
            let s = palette.m.item;
            let tag_colors = deco::tag_colors(ui.ctx(), &entry.tags);
            let tag_width = deco::tag_dots_width(&tag_colors);
            let git_badge = crate::git_badges::get(ui.ctx(), &entry.path);
            let git_reserve = if git_badge.is_some() { crate::git_badges::BADGE_SPACE } else { 0.0 };
            let broken_link = entry.kind == EntryKind::Symlink && entry.link_target.is_some();
            let broken_x = name_cell.right() - 10.0 - git_reserve - 78.0;
            let show_broken_pill = broken_link && broken_x > name_cell.left() + 120.0;
            let broken_reserve = if show_broken_pill { 84.0 } else { 0.0 };
            let tag_reserve = if tag_width > 0.0 && !tags_column { tag_width + 8.0 } else { 0.0 } + git_reserve + broken_reserve;
            let name_rect = Rect::from_min_max(
                pos2(name_cell.left() + 14.0 * s + 28.0, row.top()),
                pos2((name_cell.right() - 12.0 - tag_reserve).max(name_cell.left() + 14.0 * s + 36.0), row.bottom()),
            );
            let editing_this = look.edit.as_deref().is_some_and(|e| e.path == entry.path);
            let name_layout = (!editing_this).then(|| {
                deco::line_middle(ui, &display_name, palette.text_font(13.0), palette.text, name_rect.width())
            });
            let name_w = name_layout.as_ref().map_or(name_rect.width(), |(g, _)| g.size().x);
            let grab_right = (name_cell.left() + 14.0 * s + 28.0 + name_w + 8.0).min(name_cell.right());
            let grab_rect = Rect::from_min_max(row.min, pos2(grab_right, row.bottom()));
            let grab = ui.interact(grab_rect, scope.with(("quack-list-grab", index)), Sense::click_and_drag());
            let response = grab.union(row_click.clone());
            let is_selected = selected.contains(&index);
            let drag = crate::dnd::item(ui, palette, &grab, entries, selected, index);
            if let Some(dropped) = drag.dropped.clone() {
                chosen = Some(ViewAction::Drop(dropped));
            } else if entry.is_dir() && crate::dnd::spring_hover(ui, scope.with(("quack-list-spring", &entry.path)), drag.here, 0.6) {
                chosen = Some(ViewAction::Open(index));
            }
            let painter = ui.painter().clone();
            let painter = &painter;
            if is_selected {
                painter.rect_filled(row, CornerRadius::same(palette.m.item_radius), palette.selection);
                deco::focus_ring(painter, row, CornerRadius::same(palette.m.item_radius), palette);
            } else {
                let hover_id = scope.with(("quack-hover", &entry.path));
                if let Some(fill) = deco::hover_fill(ui, palette, hover_id, response.hovered()) {
                    painter.rect_filled(row, CornerRadius::same(palette.m.item_radius), fill);
                }
                deco::rule(
                    painter,
                    pos2(row.left(), row.bottom() - 0.5),
                    pos2(row.right(), row.bottom() - 0.5),
                    palette.separator,
                    palette,
                );
            }
            drag.ring(painter, palette, row, palette.m.item_radius);

            if entry.kind == EntryKind::Dir && look.folder_bytes.is_some() {
                look.visible_dirs.push(entry.path.clone());
            }
            let art = Rect::from_center_size(pos2(name_cell.left() + 14.0 * s, row.center().y), vec2(28.0, 20.0) * s);
            drag.faint(ui, |ui| {
                if entry.kind == EntryKind::Dir
                    || !thumbs::paint(
                        ui,
                        palette,
                        thumbs,
                        entry,
                        Rect::from_center_size(art.center(), vec2(26.0, 18.0) * s),
                        true,
                    )
                {
                    art::paint_entry(ui.painter(), Rect::from_center_size(art.center(), Vec2::splat(20.0 * s)), entry);
                }
                if entry.link_target.is_some() {
                    deco::link_badge(ui.painter(), palette, Rect::from_center_size(art.center(), Vec2::splat(20.0 * s)));
                }
            });
            if let Some(symbol) = git_badge {
                crate::git_badges::paint(painter, palette, pos2(name_cell.right() - 10.0, row.center().y), symbol);
            }
            if show_broken_pill {
                let b_rect = Rect::from_min_size(pos2(broken_x, row.center().y - 8.5), vec2(78.0, 17.0));
                painter.rect_filled(b_rect, CornerRadius::same(4), palette.raised);
                painter.rect_stroke(b_rect, CornerRadius::same(4), Stroke::new(palette.hairline(), palette.separator_strong), egui::StrokeKind::Inside);
                deco::label_center(ui, b_rect, tr!("broken link", "link quebrado"), palette.text_font(10.0), palette.text_secondary);
            }
            let editing = look.edit.as_deref_mut().filter(|e| e.path == entry.path);
            let drawn = match editing {
                Some(editing) => {
                    let rect = Rect::from_min_max(
                        pos2(name_rect.left() - 6.0, row.top() + 5.0),
                        pos2(name_cell.right() - 12.0, row.bottom() - 5.0),
                    );
                    rename::field(ui, palette, rect, editing, false);
                    rect
                }
                None => {
                    let (galley, truncated) = name_layout.unwrap_or_else(|| {
                        deco::line_middle(ui, &display_name, palette.text_font(13.0), palette.text, name_rect.width())
                    });
                    let pos = pos2(name_rect.left(), name_rect.center().y - galley.size().y * 0.5);
                    let drawn = Rect::from_min_size(pos, galley.size());
                    drag.faint(ui, |ui| ui.painter().galley(pos, galley, palette.text));
                    if truncated {
                        response.clone().on_hover_text(display_name.as_ref());
                    }
                    drawn
                },
            };
            let width = tag_width;
            if width > 0.0 && !tags_column {
                let right_limit = name_cell.right() - 10.0 - git_reserve - broken_reserve;
                let right_x = (drawn.right() + 8.0 + width).min(right_limit);
                if right_x - width >= drawn.right() + 2.0 || right_limit >= name_cell.left() + 14.0 * s + 36.0 {
                    deco::tag_dots(
                        painter,
                        palette,
                        pos2(right_x.max(name_cell.left() + width), row.center().y),
                        &tag_colors,
                    );
                }
            }

            let meta = palette.text_font(13.0);
            for (column, rect) in look.columns.iter().zip(&column_cells) {
                if *column == ListColumn::Tags {
                    if width > 0.0 {
                        deco::tag_dots(painter, palette, pos2(rect.left() + width, row.center().y), &tag_colors);
                    }
                    continue;
                }
                let text = cell_text(entry, *column, look, thumbs, day);
                if column_shape(*column, look.dates).1 {
                    deco::label_right(ui, *rect, &text, meta.clone(), palette.text_secondary);
                } else {
                    deco::label_in(ui, *rect, &text, meta.clone(), palette.text_secondary);
                }
            }
            drag.end(ui);

            if response.clicked() {
                chosen = Some(ViewAction::Select(index));
            }
            if response.double_clicked() {
                chosen = Some(ViewAction::Open(index));
            }
            item_menu(&response, palette, cx, (entries, selected), index, &mut chosen);
        }
    });
    crate::follow::store(ui, follow_id, shown.state.clamped_offset().y);
    let view = Viewport { rect: shown.inner_rect, offset: shown.state.clamped_offset() };
    let band = marquee::track(ui, palette, band_id, &empty, view, |r| {
        sections.rows(r.min.y, r.max.y).flat_map(|(_, items)| items).collect()
    });

    action.or(chosen).or(band_action(band)).or(background)
}

pub fn icons_view(
    ui: &mut Ui,
    palette: &Palette,
    entries: &[Entry],
    selected: &BTreeSet<usize>,
    cx: MenuContext,
    thumbs: &mut ThumbCache,
    mut edit: Option<&mut InlineEdit>,
) -> Option<ViewAction> {
    let mut action = None;
    let full = ui.max_rect();
    let mut background = None;
    let empty = background_menu(ui, palette, cx, full, &mut background);
    if entries.is_empty() {
        empty_view(ui, full, palette, cx);
        return background;
    }

    let inner_w = full.width() - 2.0 * PAD_X;
    let per_row = ((inner_w / palette.m.icon_cell).floor() as usize).max(1);
    let cell_w = inner_w / per_row as f32;
    let cell_h = icon_cell_h(ui, palette);
    let today = display_day(ui.ctx());
    let headings = cx.headings(entries, today);
    let top = if headings.is_empty() { ICONS_TOP } else { ICONS_HEAD_TOP };
    let sections = Sections::new(headings, entries.len(), per_row, cell_h, top, ICONS_HEAD_H);

    let scope = ui.scope_id();
    let band_id = scope.with("quack-marquee-icons");
    let mut scroll = egui::ScrollArea::vertical().id_salt(scope.with("quack-icons-view")).auto_shrink([false, false]);
    let folder = entries.first().and_then(|e| e.path.parent());
    let follow_id = scope.with(("quack-follow-icons", folder));
    let follow = moved_end(ui, follow_id, selected).map(|index| sections.top_of(index));
    let follow_rows = crate::follow::Rows { row_h: cell_h, view_h: full.height() };
    if let Some(index) = edit_target(edit.as_deref_mut(), entries) {
        let offset = sections.top_of(index) - full.height() * 0.3;
        scroll = scroll.vertical_scroll_offset(offset.max(0.0));
    } else if let Some(offset) = marquee::take_scroll(ui, band_id) {
        scroll = scroll.vertical_scroll_offset(offset.y);
    } else if let Some(offset) = crate::follow::offset(ui, follow_id, follow, follow_rows) {
        scroll = scroll.vertical_scroll_offset(offset);
    }
    // The space above the first row is part of the content: the rows drawn
    // are worked out with it, so none is left out at the bottom.
    let shown = scroll.show_viewport(ui, |ui, viewport| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let origin = ui.max_rect().min;
        ui.set_min_size(vec2(ui.available_width(), sections.height));
        let area = Rect::from_min_max(pos2(full.left() + PAD_X, origin.y), pos2(full.right() - PAD_X, origin.y));
        sections.paint_headings(ui, palette, area, viewport.min.y, viewport.max.y);
        for (row_top, items) in sections.rows(viewport.min.y, viewport.max.y) {
            for (slot, index) in items.enumerate() {
                let entry = &entries[index];
                let cell = Rect::from_min_size(
                    pos2(full.left() + PAD_X + slot as f32 * cell_w, origin.y + row_top),
                    vec2(cell_w, cell_h),
                );
                let editing = edit.as_deref_mut().filter(|e| e.path == entry.path);
                let state = CellState {
                    index,
                    selected: selected.contains(&index),
                    edit: editing,
                    entries,
                    marked: selected,
                    day: today,
                };
                if let Some(a) = icon_cell(ui, palette, cx, thumbs, cell, entry, scope, state) {
                    action = Some(a);
                }
            }
        }
    });

    crate::follow::store(ui, follow_id, shown.state.clamped_offset().y);

    // A cell's card is what the band has to touch (in content coordinates).
    let view = Viewport { rect: shown.inner_rect, offset: shown.state.clamped_offset() };
    let hits = |band: Rect| {
        let mut marked = BTreeSet::new();
        for (row_top, items) in sections.rows(band.min.y, band.max.y) {
            for (slot, index) in items.enumerate() {
                let left = full.left() - view.rect.left() + PAD_X + slot as f32 * cell_w;
                let card = Rect::from_min_max(
                    pos2(left + 5.0, row_top),
                    pos2(left + cell_w - 5.0, row_top + cell_h - ICONS_ROW_GAP),
                );
                if card.intersects(band) {
                    marked.insert(index);
                }
            }
        }
        marked
    };
    let band = marquee::track(ui, palette, band_id, &empty, view, hits);

    action.or(band_action(band)).or(background)
}

/// Space above the first row of icons.
const ICONS_TOP: f32 = 18.0;
/// The same when the first row has a heading over it.
const ICONS_HEAD_TOP: f32 = 9.0;
/// A group's heading, in the list and among the icons.
const LIST_HEAD_H: f32 = 32.0;
const ICONS_HEAD_H: f32 = 24.0;
/// Side of a file or folder's art in the icon view, at item scale 1.
const ART_ICON: f32 = 92.0;
/// Side of the art on the gallery's stage.
const ART_STAGE: f32 = 200.0;
/// Space between two rows of icon cards.
const ICONS_ROW_GAP: f32 = 10.0;
/// A card's room under the metadata line.
const ICONS_CARD_FOOT: f32 = 14.0;

/// A row of icons: the art, two lines of name and the metadata as the fonts
/// set them (text keeps the size chosen in Appearance), then the gap, so a
/// card never runs into the row under it.
fn icon_cell_h(ui: &Ui, palette: &Palette) -> f32 {
    let (name, meta) = ui.fonts_mut(|f| (f.row_height(&palette.text_font(13.0)), f.row_height(&palette.text_font(11.5))));
    let text = 2.0 * name + 4.0 + meta + ICONS_CARD_FOOT;
    (Palette::ICON_ART_H * palette.m.item + text + ICONS_ROW_GAP).ceil().max(palette.m.icon_cell_h)
}

/// Where a cell stands: its index, whether it is selected, and the name
/// field when it is being renamed.
struct CellState<'a> {
    index: usize,
    selected: bool,
    edit: Option<&'a mut InlineEdit>,
    /// The folder's items and the marked ones, for what a drag carries.
    entries: &'a [Entry],
    marked: &'a BTreeSet<usize>,
    day: DisplayDay,
}

#[allow(clippy::too_many_arguments)]
fn icon_cell(
    ui: &mut Ui,
    palette: &Palette,
    cx: MenuContext,
    thumbs: &mut ThumbCache,
    cell: Rect,
    entry: &Entry,
    scope: egui::Id,
    state: CellState<'_>,
) -> Option<ViewAction> {
    let CellState { index, selected: is_selected, edit, entries, marked, day } = state;
    let card = cell.shrink2(vec2(5.0, 0.0));

    // Name: up to two centered lines, then the metadata line under it.
    let text_w = card.width() - 20.0;
    let font = if is_selected { palette.medium_font(13.0) } else { palette.text_font(13.0) };
    let display_name = entry.display_name();
    let mut job = egui::text::LayoutJob::simple(display_name.clone().into_owned(), font, palette.text, text_w);
    job.wrap.max_rows = 2;
    job.halign = Align::Center;
    let name = ui.fonts_mut(|f| f.layout_job(job));
    let name_elided = name.elided;
    // Recents dates its items by the visit.
    let date = if cx.recent { ListColumn::Accessed } else { ListColumn::Modified };
    let meta = [size_text(entry), entry.date_text(date, DateStyle::Relative, day)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>();
    let meta = deco::line(ui, &meta.join(" · "), palette.text_font(11.5), palette.text_tertiary, text_w);

    let s = palette.m.item;
    let art_h = Palette::ICON_ART_H * s;
    let art_center = pos2(card.center().x, card.top() + art_h * 0.5);
    let name_top = card.top() + art_h;
    let card_bottom = name_top + name.size().y + 4.0 + meta.size().y + ICONS_CARD_FOOT;
    let plate = Rect::from_min_max(card.min, pos2(card.right(), card_bottom.min(cell.bottom() - ICONS_ROW_GAP)));
    // Only the card answers: the space around it is empty space, where the
    // selection rectangle starts.
    let response =
        ui.interact(plate, scope.with(("quack-icon-cell", index)), Sense::click_and_drag());
    // The selection stays as it is while its items are carried; only what
    // is on the card fades.
    let plate_painter = ui.painter().clone();
    let drag = crate::dnd::item(ui, palette, &response, entries, marked, index);
    let mut out = None;
    if entry.is_dir() && crate::dnd::spring_hover(ui, scope.with(("quack-icon-spring", &entry.path)), drag.here, 0.6) {
        out = Some(ViewAction::Open(index));
    }
    let painter = ui.painter().clone();
    if is_selected {
        plate_painter.rect_filled(plate, CornerRadius::same(palette.m.icon_cell_radius), palette.selection);
        deco::focus_ring(&plate_painter, plate, CornerRadius::same(palette.m.icon_cell_radius), palette);
    } else if let Some(fill) =
        deco::hover_fill(ui, palette, scope.with(("quack-hover", &entry.path)), response.hovered())
    {
        painter.rect_filled(plate, CornerRadius::same(palette.m.icon_cell_radius), fill);
    }
    drag.ring(&painter, palette, plate, palette.m.icon_cell_radius);

    let tag_colors = deco::tag_colors(ui.ctx(), &entry.tags);
    deco::tag_dots(&painter, palette, pos2(card.right() - 14.0, card.top() + 16.0), &tag_colors);
    // The prototype's 4:3 well, less its margin.
    let art_area = Rect::from_center_size(art_center, vec2((card.width() - 18.0).min(132.0 * s), 96.0 * s));
    drag.faint(ui, |ui| {
        let art = Rect::from_center_size(art_center, Vec2::splat(ART_ICON * s));
        if entry.kind == EntryKind::Dir {
            thumbs::paint_folder(ui, thumbs, entry, art);
        } else if !thumbs::paint(ui, palette, thumbs, entry, art_area, false) {
            art::paint_entry(ui.painter(), art, entry);
        }
        if entry.link_target.is_some() {
            deco::link_badge(ui.painter(), palette, art);
        }
    });

    match edit {
        Some(edit) => {
            let field = Rect::from_center_size(
                pos2(card.center().x, name_top + 9.0),
                vec2(card.width() - 12.0, 26.0),
            );
            rename::field(ui, palette, field, edit, true);
        }
        None => {
            drag.faint(ui, |ui| ui.painter().galley(pos2(card.center().x, name_top), name.clone(), palette.text));
            if name_elided {
                response.clone().on_hover_text(display_name.as_ref());
            }
            let meta_pos = pos2(card.center().x - meta.size().x * 0.5, name_top + name.size().y + 4.0);
            painter.galley(meta_pos, meta, palette.text_tertiary);
        }
    }

    drag.end(ui);
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    item_menu(&response, palette, cx, (entries, marked), index, &mut out);
    if let Some(dropped) = drag.dropped {
        Some(ViewAction::Drop(dropped))
    } else if response.double_clicked() {
        Some(ViewAction::Open(index))
    } else if response.clicked() {
        Some(ViewAction::Select(index))
    } else {
        out
    }
}

/// One item large on the stage, arrows to step, and the folder as a strip of
/// small pictures underneath. The pane at the side carries the details.
#[allow(clippy::too_many_arguments)]
pub fn gallery_view(
    ui: &mut Ui,
    palette: &Palette,
    entries: &[Entry],
    selected: &BTreeSet<usize>,
    cursor: Option<usize>,
    cx: MenuContext,
    thumbs: &mut ThumbCache,
    previews: &mut PreviewCache,
) -> Option<ViewAction> {
    let m = &palette.m;
    let full = ui.max_rect();
    let mut background = None;
    background_menu(ui, palette, cx, full, &mut background);
    if entries.is_empty() {
        empty_view(ui, full, palette, cx);
        return background;
    }
    let mut action = None;
    let scope = ui.scope_id();
    let strip = Rect::from_min_max(pos2(full.left(), full.bottom() - m.gallery_strip_h), full.max);
    let stage = Rect::from_min_max(full.min, pos2(full.right(), strip.top()));
    // The band lives in the strip: made before its cells so they win clicks.
    let strip_empty = ui.interact(strip, scope.with("quack-gallery-strip-empty"), Sense::click_and_drag());
    let band_id = scope.with("quack-marquee-gallery");

    if let Some(index) = cursor.filter(|&i| i < entries.len()) {
        let entry = &entries[index];
        let well = Rect::from_min_max(
            pos2(stage.left() + 2.0 * m.gallery_arrow + 24.0, stage.top() + 28.0),
            pos2(stage.right() - 2.0 * m.gallery_arrow - 24.0, stage.bottom() - 20.0),
        );
        let response = ui.interact(well, scope.with("quack-gallery-stage"), Sense::click_and_drag());
        let drag = crate::dnd::item(ui, palette, &response, entries, selected, index);
        if let Some(dropped) = drag.dropped.clone() {
            action = Some(ViewAction::Drop(dropped));
        } else if entry.is_dir() && crate::dnd::spring_hover(ui, scope.with(("quack-stage-spring", &entry.path)), drag.here, 0.6) {
            action = Some(ViewAction::Open(index));
        }
        drag.faint(ui, |ui| {
            if let Some(texture) = previews.texture_for(ui.ctx(), &entry.path, 0, well.width().max(well.height()) * palette.ppp) {
                let rect = crate::preview_cache::fit_rect(&texture, well, palette.ppp);
                ui.painter().image(
                    texture.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else if entry.kind == EntryKind::Dir || !thumbs::paint(ui, palette, thumbs, entry, well, false) {
                art::paint_entry(ui.painter(), Rect::from_center_size(well.center(), Vec2::splat(ART_STAGE)), entry);
            }
        });
        drag.ring(ui.painter(), palette, well, m.icon_cell_radius);
        drag.end(ui);
        if response.double_clicked() {
            action = Some(ViewAction::Open(index));
        }
        item_menu(&response, palette, cx, (entries, selected), index, &mut action);

        let y = stage.center().y;
        let arrows = [
            (Icon::Back, stage.left() + m.gallery_arrow, index.checked_sub(1)),
            (Icon::Forward, stage.right() - m.gallery_arrow, Some(index + 1).filter(|&i| i < entries.len())),
        ];
        for (icon, x, target) in arrows {
            let rect = Rect::from_center_size(pos2(x, y), Vec2::splat(m.gallery_arrow));
            let response =
                ui.interact(rect, scope.with(("quack-gallery-arrow", x as i32)), Sense::click());
            let enabled = target.is_some();
            let painter = ui.painter();
            let fill = if response.hovered() && enabled { palette.hover } else { palette.content };
            painter.circle_filled(rect.center(), m.gallery_arrow * 0.5, fill);
            painter.circle_stroke(
                rect.center(),
                m.gallery_arrow * 0.5,
                Stroke::new(palette.hairline(), palette.separator_strong),
            );
            let color = if enabled { palette.text_secondary } else { palette.text_disabled };
            paint(painter, Rect::from_center_size(rect.center(), Vec2::splat(14.0)), icon, color);
            if enabled && response.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            if let (true, Some(target)) = (response.clicked(), target) {
                action = Some(ViewAction::Select(target));
            }
        }
    }

    deco::rule(
        ui.painter(),
        pos2(strip.left(), strip.top() + 0.5),
        pos2(strip.right(), strip.top() + 0.5),
        palette.separator,
        palette,
    );
    // Resolve the offset before virtualization: an offscreen cell is not painted.
    let folder = entries.first().and_then(|e| e.path.parent());
    let follow_id = scope.with(("quack-follow-gallery", folder));
    let cells = crate::follow::Rows { row_h: m.gallery_step, view_h: strip.width() - 2.0 * PAD_X };
    let mut strip_ui = ui.new_child(egui::UiBuilder::new().max_rect(strip.shrink2(vec2(PAD_X, 0.0))));
    let mut scroll = egui::ScrollArea::horizontal().id_salt(scope.with("quack-gallery-strip")).auto_shrink([false, false]);
    if let Some(offset) = marquee::take_scroll(ui, band_id) {
        scroll = scroll.horizontal_scroll_offset(offset.x);
    } else if let Some(offset) = crate::follow::offset(ui, follow_id, cursor.map(|index| index as f32 * m.gallery_step), cells) {
        scroll = scroll.horizontal_scroll_offset(offset);
    }
    let shown = scroll.show(
        &mut strip_ui,
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let cell = vec2(m.gallery_cell[0], m.gallery_cell[1]);
            let (row, _) = ui.allocate_exact_size(
                vec2(m.gallery_step * entries.len() as f32, strip.height()),
                Sense::hover(),
            );
            let range = strip_range(ui.clip_rect().left() - row.left(), ui.clip_rect().right() - row.left(), m.gallery_step, cell.x, entries.len());
            for index in range {
                let entry = &entries[index];
                let left = row.left() + index as f32 * m.gallery_step + (m.gallery_step - cell.x) * 0.5;
                let rect = Rect::from_min_size(pos2(left, row.center().y - cell.y * 0.5), cell);
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                // Drags too: a drag that starts on a picture is no band.
                let response =
                    ui.interact(rect, scope.with(("quack-gallery-cell", index)), Sense::click_and_drag());
                let drag = crate::dnd::item(ui, palette, &response, entries, selected, index);
                if let Some(dropped) = drag.dropped.clone() {
                    action = Some(ViewAction::Drop(dropped));
                } else if entry.is_dir() && crate::dnd::spring_hover(ui, scope.with(("quack-gallery-spring", &entry.path)), drag.here, 0.6) {
                    action = Some(ViewAction::Open(index));
                }
                let is_selected = selected.contains(&index);
                let radius = CornerRadius::same(m.icon_cell_radius);
                if is_selected {
                    ui.painter().rect_filled(rect, radius, palette.selection);
                    deco::focus_ring(ui.painter(), rect, radius, palette);
                } else if response.hovered() {
                    ui.painter().rect_filled(rect, radius, palette.hover);
                }
                drag.ring(ui.painter(), palette, rect, m.icon_cell_radius);
                let art = rect.shrink2(vec2(22.0, 12.0) * m.item);
                drag.faint(ui, |ui| {
                    if entry.kind == EntryKind::Dir || !thumbs::paint(ui, palette, thumbs, entry, art, false) {
                        art::paint_entry(ui.painter(), art, entry);
                    }
                    if entry.link_target.is_some() {
                        deco::link_badge(ui.painter(), palette, art);
                    }
                });
                drag.end(ui);
                if response.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if response.double_clicked() {
                    action = Some(ViewAction::Open(index));
                } else if response.clicked() {
                    action = Some(ViewAction::Select(index));
                }
                item_menu(&response, palette, cx, (entries, selected), index, &mut action);
            }
        },
    );

    let view = Viewport { rect: shown.inner_rect, offset: shown.state.clamped_offset() };
    crate::follow::store(ui, follow_id, shown.state.clamped_offset().x);
    let (step, cell, strip_h) = (m.gallery_step, vec2(m.gallery_cell[0], m.gallery_cell[1]), strip.height());
    let hits = |band: Rect| {
        strip_range(band.left(), band.right(), step, cell.x, entries.len())
            .filter(|&index| {
                let left = index as f32 * step + (step - cell.x) * 0.5;
                Rect::from_min_size(pos2(left, (strip_h - cell.y) * 0.5), cell).intersects(band)
            })
            .collect()
    };
    let band = marquee::track(ui, palette, band_id, &strip_empty, view, hits);

    action.or(band_action(band)).or(background)
}

/// Conservative cell bounds; exact intersection still decides painting/hit testing.
fn strip_range(left: f32, right: f32, step: f32, cell_width: f32, count: usize) -> std::ops::Range<usize> {
    let inset = (step - cell_width) * 0.5;
    let first = ((left - inset - cell_width) / step).floor().max(0.0) as usize;
    let end = (((right - inset) / step).ceil().max(0.0) as usize).saturating_add(1);
    first.min(count)..end.min(count)
}

/// A folder that could not be read: who owns it and two ways out.
pub fn denied_state(
    ui: &mut Ui,
    palette: &Palette,
    rect: Rect,
    name: &str,
    owner: Option<&str>,
) -> Option<MenuAction> {
    let detail = match owner {
        Some(owner) => trf!("The folder belongs to {owner}. Reading is not allowed.", "A pasta pertence a {owner}. Leitura negada."),
        None => tr!("Reading is not allowed.", "Leitura negada.").to_string(),
    };
    let title = trf!("No permission to open “{name}”", "Sem permissão para abrir “{name}”");
    // Lifted so the buttons share the vertical center with the text.
    let bottom =
        deco::empty_state(ui, rect.translate(vec2(0.0, -26.0)), palette, Some(Icon::Lock), &title, &detail);
    let font = palette.medium_font(13.0);
    let buttons = [
        (Icon::Copy, tr!("Copy path", "Copiar caminho"), MenuAction::CopyPath),
        (Icon::Terminal, tr!("Open in terminal", "Abrir no terminal"), MenuAction::OpenInTerminal),
    ];
    let widths: Vec<f32> = buttons
        .iter()
        .map(|(_, label, _)| deco::line(ui, label, font.clone(), palette.text, 300.0).size().x + 50.0)
        .collect();
    let total = widths.iter().sum::<f32>() + 8.0;
    let mut x = rect.center().x - total * 0.5;
    let mut picked = None;
    for ((icon, label, action), width) in buttons.into_iter().zip(widths) {
        let button = Rect::from_min_size(pos2(x, bottom + 14.0), vec2(width, 32.0));
        let response = deco::wide_button(ui, palette, button, label, "", "", false);
        paint(
            ui.painter(),
            Rect::from_center_size(pos2(button.left() + 20.0, button.center().y), Vec2::splat(14.0)),
            icon,
            palette.text_secondary,
        );
        deco::label_in(
            ui,
            Rect::from_min_max(pos2(button.left() + 36.0, button.top()), button.max),
            label,
            font.clone(),
            palette.text,
        );
        if response.clicked() {
            picked = Some(action);
        }
        x += width + 8.0;
    }
    picked
}

/// A disk that is not mounted: what it is and the button that mounts it (or
/// formats it when it has no filesystem), dimmed while the mount is on its way.
pub fn unmounted_state(
    ui: &mut Ui,
    palette: &Palette,
    rect: Rect,
    name: &str,
    detail: &str,
    has_fs: bool,
    busy: bool,
) -> bool {
    let title = if has_fs { trf!("{name} is not mounted", "{name} não está montado") } else { trf!("{name} is not formatted", "{name} sem formato") };
    let subtitle = if has_fs || detail.is_empty() {
        detail.to_string()
    } else {
        trf!("{detail} · Unformatted disk", "{detail} · Disco sem formato")
    };
    let bottom =
        deco::empty_state(ui, rect.translate(vec2(0.0, -26.0)), palette, Some(Icon::Drive), &title, &subtitle);
    let font = palette.medium_font(13.0);
    let (icon, label) = if !has_fs {
        (Icon::Drive, tr!("Format…", "Formatar…"))
    } else if busy {
        (Icon::Mount, tr!("Mounting…", "Montando…"))
    } else {
        (Icon::Mount, tr!("Mount", "Montar"))
    };
    let width = deco::line(ui, label, font.clone(), palette.primary_text, 300.0).size().x + 52.0;
    let button = Rect::from_min_size(pos2(rect.center().x - width * 0.5, bottom + 14.0), vec2(width, 32.0));
    let clicked = if has_fs && busy {
        // Inert while the mount is on its way: no hover, no hand, no click.
        ui.painter().rect_filled(button, CornerRadius::same(8), palette.primary_fill.gamma_multiply(0.45));
        false
    } else {
        deco::wide_button_icon(ui, palette, button, "quack-mount", Some(icon), label, "", true, true).clicked()
    };
    if has_fs && busy {
        paint(
            ui.painter(),
            Rect::from_center_size(pos2(button.left() + 21.0, button.center().y), Vec2::splat(14.0)),
            icon,
            palette.primary_text,
        );
        deco::label_in(
            ui,
            Rect::from_min_max(pos2(button.left() + 36.0, button.top()), button.max),
            label,
            font,
            palette.primary_text,
        );
    }
    clicked
}

/// First run, while the index is built: the mark, a greeting, the four
/// shortcuts worth knowing and the index's progress.
pub fn welcome(ui: &mut Ui, palette: &Palette, rect: Rect, scanned: usize) {
    let m = &palette.m;
    let keys = [
        (tr!("Look without opening", "Ver sem abrir"), tr!("Space", "Espaço")),
        (tr!("Search all disks", "Buscar em todos os discos"), "Ctrl F"),
        (tr!("Columns, list, icons and gallery", "Colunas, lista, ícones e galeria"), "Ctrl 1 – 4"),
        (tr!("Go to any folder", "Ir para qualquer pasta"), "Ctrl L"),
    ];
    let width = m.welcome_w.min(rect.width() - 48.0);
    let text = tr!(
        "Everything already works while your disks are being indexed. Global search will be ready in a few minutes.",
        "Enquanto o índice dos seus discos é montado, tudo já funciona. A busca global fica pronta em alguns minutos."
    );
    let mut job = egui::text::LayoutJob::simple(text.to_string(), palette.text_font(13.5), palette.text_tertiary, width);
    job.wrap.max_rows = 3;
    let paragraph = ui.fonts_mut(|f| f.layout_job(job));
    let title_font = palette.medium_font(m.welcome_title);
    let title_h = deco::line(ui, "Ag", title_font.clone(), palette.text, f32::INFINITY).size().y;
    let rows = keys.len() as f32 * m.welcome_row_h;
    let height = m.welcome_mark + m.welcome_gap + title_h + 6.0 + paragraph.size().y + 18.0 + rows + m.welcome_gap;
    let left = rect.center().x - width * 0.5;
    let mut y = rect.center().y - height * 0.5;
    let painter = ui.painter();

    if let Some(texture) = crate::tabs::mark(ui, m.welcome_mark) {
        let mark = Rect::from_min_size(pos2(left, y), Vec2::splat(m.welcome_mark));
        painter.image(texture.id(), mark, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), palette.text);
    }
    y += m.welcome_mark + m.welcome_gap;
    let title = Rect::from_min_size(pos2(left, y), vec2(width, title_h));
    deco::label_in(ui, title, tr!("Welcome to Quack", "Bem-vindo ao Quack"), title_font, palette.text);
    y += title_h + 6.0;
    let paragraph_h = paragraph.size().y;
    painter.galley(pos2(left, y), paragraph, palette.text_tertiary);
    y += paragraph_h + 18.0;

    for (label, key) in keys {
        let row = Rect::from_min_size(pos2(left, y), vec2(width, m.welcome_row_h));
        deco::rule(painter, row.left_top(), row.right_top(), palette.separator, palette);
        deco::label_in(ui, row, label, palette.text_font(13.0), palette.text_secondary);
        deco::keycap(ui, palette, pos2(row.right(), row.center().y), key, palette.text_tertiary);
        y += m.welcome_row_h;
    }
    deco::rule(painter, pos2(left, y), pos2(left + width, y), palette.separator, palette);
    y += m.welcome_gap;
    let bar = Rect::from_min_size(pos2(left, y - 1.0), vec2(width, 2.0));
    crate::status_bar::shuttle(painter, palette, bar, scanned);
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn reveal_scrolls_virtualized_icons_and_gallery_to_an_offscreen_item() {
        for gallery in [false, true] {
            let ctx = egui::Context::default();
            crate::theme::apply(&ctx, crate::theme::Look::from_config(&qk_core::Config::default()));
            let palette = Palette::new(true);
            let entries: Vec<_> = (0..120).map(|i| {
                let name = format!("item-{i:03}.txt");
                Entry::new(name.clone().into(), PathBuf::from("/d").join(name), EntryKind::File)
            }).collect();
            let selected = BTreeSet::from([119]);
            let mut thumbs = ThumbCache::default();
            let mut previews = PreviewCache::default();
            let menu = MenuContext { sort: SortKey::Name, order: SortOrder::default(),
                view: crate::ViewMode::Icons, show_hidden: false, can_paste: false, paste_count: 0, recent: false, can_undo: false, can_redo: false, split: false, group: None };
            let mut painted = false;
            // ScrollArea applies requested offsets on the next layout pass.
            for _ in 0..3 {
                let output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 500.0))), ..Default::default() }, |ui| {
                    ui.style_mut().animation_time = 0.0;
                    if gallery {
                        gallery_view(ui, &palette, &entries, &selected, Some(119), menu, &mut thumbs, &mut previews);
                    } else {
                        icons_view(ui, &palette, &entries, &selected, menu, &mut thumbs, None);
                    }
                });
                painted |= output.shapes.iter().any(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if !gallery => text.galley.text().contains("item-119"),
                    egui::epaint::Shape::Rect(rect) if gallery => rect.fill == palette.selection && rect.rect.center().y > 500.0 - palette.m.gallery_strip_h,
                    _ => false,
                });
                output.drop_without_applying_deltas();
            }
            assert!(painted, "the selected item must be painted in the virtualized {}", if gallery { "gallery strip" } else { "icon grid" });
        }
    }

    #[test]
    fn strip_range_matches_brute_force_intersection() {
        for count in [0, 1, 2, 10000] {
            for (step, width) in [(100.0, 80.0), (87.5, 60.0), (90.0, 120.0)] {
                for left in [-100.0, 0.0, 10.0, 90.0, 100.0, 734.5, 800000.0] {
                    let right = left + 700.0;
                    let band = Rect::from_min_max(pos2(left, 0.0), pos2(right, 100.0));
                    let intersects = |index: &usize| {
                        let x = *index as f32 * step + (step - width) * 0.5;
                        Rect::from_min_size(pos2(x, 0.0), vec2(width, 100.0)).intersects(band)
                    };
                    let expected: Vec<_> = (0..count).filter(intersects).collect();
                    let got: Vec<_> = strip_range(left, right, step, width, count).filter(intersects).collect();
                    assert_eq!(got, expected, "count={count} step={step} width={width} left={left}");
                }
            }
        }
        assert!(strip_range(0.0, 1000.0, 100.0, 80.0, 10000).len() < 13);
    }
}
