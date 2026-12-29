//! The pane at the right of the window: a preview of the selected item, or
//! everything known about it. The pixels come from the [`PreviewCache`].

use std::path::{Path, PathBuf};

use egui::{CornerRadius, Pos2, Rect, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use qk_core::perms::{self, Access, Class};
use qk_core::{
    Entry, EntryKind, format_count, format_datetime, format_relative, format_size, kind_label,
};

use crate::art;
use crate::deco;
use crate::icons::{Icon, paint};
use crate::menu::{self, MenuAction};
use crate::preview_cache::{PreviewBody, PreviewCache};
use crate::rename::{self, InlineEdit};
use crate::status_bar::grouped;
use crate::theme::Palette;
use crate::thumbs::{self, ThumbCache};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneTab {
    #[default]
    Preview,
    Info,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PaneAction {
    SetTab(PaneTab),
    Open,
    /// Opens the item with this app (by desktop id).
    OpenWith(String),
    /// "Other app…": the app picker for the item.
    OpenWithOther,
    QuickLook,
    Rename,
    Copy,
    /// Adds the tag (by id) to every selected item.
    Tag(String),
    Trash,
    /// A trashed item goes back where it came from.
    Restore,
    /// A trashed item is deleted for good.
    Purge,
    /// Info: who may do what, changed for one class.
    SetAccess(Class, Access),
    /// Info: flip owner execute bit (`0o100`) on a regular file.
    ToggleExec,
    /// Info: apply all 3 permission classes (`mode & 0o777`) recursively under a directory (skips symlinks).
    ApplyAccessRecursive(u32),
    /// Broken symlink: open inline target editor modal.
    EditSymlink,
    /// Broken symlink: move/unlink the dangling link.
    RemoveSymlink,
    /// Broken symlink: copy the raw link target string.
    CopySymlinkTarget,
    ComputeHash,
    CopyHash,
    CopySha256,
    CopyPath,
    OpenInfo,
    /// Toggles the tag (by id) on the one item shown.
    ToggleTag(String),
    /// Open the new-tag editor; the tag goes onto the selection.
    NewTag,
    /// The pin: the pane stays open, the folder in it when nothing is selected.
    TogglePin,
    /// The picture's height while its divider is dragged.
    ArtHeight(f32),
    /// The divider was let go: save the height.
    ArtHeightDone,
    /// The divider was double-clicked: back to the standard height.
    ArtHeightReset,
}

/// The file's BLAKE3 and SHA-256 digests, as far as they are known.
#[derive(Clone, Copy, Debug, Default)]
pub enum Integrity<'a> {
    #[default]
    NotAsked,
    Computing,
    Done { blake3: &'a str, sha256: &'a str },
    Failed(&'a str),
}

pub fn show(
    ui: &mut Ui,
    palette: &Palette,
    entry: &Entry,
    cache: &mut PreviewCache,
    thumbs: &mut ThumbCache,
    tab: PaneTab,
    look: PaneLook<'_>,
) -> Option<PaneAction> {
    let m = &palette.m;
    let rect = ui.max_rect();
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.pane);
    deco::rule(
        painter,
        pos2(rect.left() + 0.5, rect.top()),
        pos2(rect.left() + 0.5, rect.bottom()),
        palette.separator,
        palette,
    );

    let inner = Rect::from_min_max(
        pos2(rect.left() + m.page_pad, rect.top() + m.pane_pad_v[0]),
        pos2(rect.right() - m.page_pad, rect.bottom() - m.pane_pad_v[1]),
    );
    let mut action = None;
    let active = if tab == PaneTab::Preview { 0 } else { 1 };
    if let Some(index) = deco::segmented(ui, palette, inner.min, "pane", &[tr!("Preview", "Prévia"), tr!("Info", "Informações")], active)
    {
        action = Some(PaneAction::SetTab(if index == 0 { PaneTab::Preview } else { PaneTab::Info }));
    }
    if pin_button(ui, palette, pos2(inner.right(), inner.top() + 1.0), look.pinned) {
        action = Some(PaneAction::TogglePin);
    }
    let body = Rect::from_min_max(pos2(inner.left(), inner.top() + m.pane_tabs_h), inner.max);
    let mut look = look;
    let picked = match tab {
        PaneTab::Preview => preview_tab(ui, palette, entry, cache, thumbs, body, look),
        PaneTab::Info => info_tab(ui, palette, entry, cache, body, &mut look),
    };
    action.or(picked)
}

/// What the pane leaves to the view beside it: the gallery already shows the
/// picture large, and renames in the pane's title.
#[derive(Default)]
pub struct PaneLook<'a> {
    pub without_art: bool,
    pub edit: Option<&'a mut InlineEdit>,
    pub integrity: Integrity<'a>,
    /// The entry's tags are read from disk (a listed item, not a search hit):
    /// only then does Info offer them.
    pub tags_known: bool,
    pub pinned: bool,
    /// The picture's height in Preview; 0 is the standard one.
    pub art_h: f32,
}

/// The pin at the right of the tabs; lit while the pane is fixed.
fn pin_button(ui: &Ui, palette: &Palette, top_right: Pos2, on: bool) -> bool {
    let rect = Rect::from_min_size(pos2(top_right.x - palette.m.pane_pin, top_right.y), Vec2::splat(palette.m.pane_pin));
    let response = ui
        .interact(rect, egui::Id::unique("quack-pane-pin"), egui::Sense::click())
        .on_hover_text(if on { tr!("Unpin panel", "Soltar painel") } else { tr!("Pin panel", "Fixar painel") });
    if on || response.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(palette.m.item_radius + 2), palette.raised);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if on || response.hovered() { palette.text } else { palette.text_tertiary };
    paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(15.0)), Icon::Pin, color);
    response.clicked()
}

/// A section's name over its rows.
fn section_title(ui: &Ui, palette: &Palette, body: Rect, y: &mut f32, title: &str) {
    *y += palette.m.info_line_h;
    let line = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), palette.m.info_line_h));
    deco::label_in(ui, line, title, palette.label_font(), palette.text_tertiary);
    *y += palette.m.info_line_h + 2.0;
}

/// A folder's make-up: one bar split by bytes, then a line per kind.
fn breakdown(ui: &Ui, palette: &Palette, body: Rect, y: &mut f32, kinds: &[(String, usize, u64)]) {
    let shades = [palette.text, palette.text_secondary, palette.text_tertiary, palette.separator_strong];
    let shade = |i: usize| shades[i.min(shades.len() - 1)];
    let total: u64 = kinds.iter().map(|(_, _, bytes)| bytes).sum();
    if total > 0 {
        let bar = Rect::from_min_size(pos2(body.left(), *y + 8.0), vec2(body.width(), 6.0));
        let gap = 2.0;
        let sized: Vec<(usize, u64)> = kinds.iter().enumerate().filter(|(_, k)| k.2 > 0).map(|(i, k)| (i, k.2)).collect();
        let room = bar.width() - gap * (sized.len().saturating_sub(1)) as f32;
        // Every kind shows, however small; the biggest gives up the room.
        let mut widths: Vec<f32> = sized.iter().map(|(_, bytes)| (room * *bytes as f32 / total as f32).max(3.0)).collect();
        let over = widths.iter().sum::<f32>() - room;
        if let Some(widest) = widths.iter_mut().max_by(|a, b| a.total_cmp(b)) {
            *widest = (*widest - over).max(3.0);
        }
        let mut x = bar.left();
        for ((i, _), w) in sized.iter().zip(widths) {
            let piece = Rect::from_min_size(pos2(x, bar.top()), vec2(w, bar.height()));
            ui.painter().rect_filled(piece, CornerRadius::same(2), shade(*i));
            x += w + gap;
        }
        *y += 20.0;
    }
    for (i, (name, _, bytes)) in kinds.iter().enumerate() {
        let row = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), palette.m.pane_row_h));
        let dot = Rect::from_center_size(pos2(row.left() + 4.0, row.center().y), Vec2::splat(8.0));
        ui.painter().rect_filled(dot, CornerRadius::same(2), shade(i));
        deco::label_in(ui, row.with_min_x(row.left() + 16.0), name, palette.text_font(12.5), palette.text);
        if *bytes > 0 {
            deco::label_right(ui, row, &format_size(*bytes), palette.text_font(12.0), palette.text_tertiary);
        }
        deco::rule(ui.painter(), pos2(row.left(), row.bottom() - 0.5), pos2(row.right(), row.bottom() - 0.5), palette.separator, palette);
        *y += row.height();
    }
}

/// The brightness histogram: a soft hill with its outline.
fn paint_histogram(ui: &Ui, palette: &Palette, rect: Rect, bins: &[f32; 64]) {
    let step = rect.width() / (bins.len() - 1) as f32;
    let top: Vec<Pos2> =
        bins.iter().enumerate().map(|(i, v)| pos2(rect.left() + i as f32 * step, rect.bottom() - v * rect.height())).collect();
    // Filled column by column: the hill is not convex.
    // A corner on the floor is left out: a polygon with a repeated point
    // draws a stray edge.
    let floor = rect.bottom() - 0.01;
    for pair in top.windows(2) {
        let mut column = vec![pair[0], pair[1]];
        if pair[1].y < floor {
            column.push(pos2(pair[1].x, rect.bottom()));
        }
        if pair[0].y < floor {
            column.push(pos2(pair[0].x, rect.bottom()));
        }
        if column.len() > 2 {
            ui.painter().add(egui::Shape::convex_polygon(column, palette.text_tertiary.gamma_multiply(0.45), Stroke::NONE));
        }
    }
    ui.painter().add(egui::Shape::line(top, Stroke::new(1.0, palette.text_secondary)));
}

/// The bar under the picture: dragged, it sets the picture's height.
fn art_divider(ui: &Ui, palette: &Palette, rect: Rect, art_top: f32, most: f32) -> Option<PaneAction> {
    let response = ui.interact(rect, egui::Id::unique("quack-pane-art-divider"), egui::Sense::click_and_drag());
    let hot = response.hovered() || response.dragged();
    if hot {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    let y = rect.center().y;
    let line = if hot { palette.text_tertiary } else { palette.separator };
    deco::rule(ui.painter(), pos2(rect.left(), y), pos2(rect.right(), y), line, palette);
    let pill = Rect::from_center_size(rect.center(), vec2(32.0, 4.0));
    ui.painter().rect_filled(pill.expand2(vec2(4.0, 2.0)), CornerRadius::same(4), palette.pane);
    ui.painter().rect_filled(pill, CornerRadius::same(2), if hot { palette.text } else { palette.separator_strong });
    if response.double_clicked() {
        return Some(PaneAction::ArtHeightReset);
    }
    if response.drag_stopped() {
        return Some(PaneAction::ArtHeightDone);
    }
    let at = response.interact_pointer_pos().filter(|_| response.dragged())?;
    let min_art = palette.m.pane_art_min;
    Some(PaneAction::ArtHeight((at.y - art_top - rect.height() * 0.5).clamp(min_art, most.max(min_art))))
}

/// The pane for several selected items: their pictures stacked, the list
/// with sizes, and what can be done to all of them at once.
pub fn show_multi(
    ui: &mut Ui,
    palette: &Palette,
    entries: &[&Entry],
    thumbs: &mut ThumbCache,
) -> Option<PaneAction> {
    let m = &palette.m;
    let rect = ui.max_rect();
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.pane);
    deco::rule(
        painter,
        pos2(rect.left() + 0.5, rect.top()),
        pos2(rect.left() + 0.5, rect.bottom()),
        palette.separator,
        palette,
    );
    let body = Rect::from_min_max(
        pos2(rect.left() + m.page_pad, rect.top() + m.pane_pad_v[0]),
        pos2(rect.right() - m.page_pad, rect.bottom() - m.pane_pad_v[1]),
    );
    let mut action = None;

    let head = Rect::from_min_size(body.min, vec2(body.width(), 30.0));
    deco::label_in(
        ui,
        head,
        &trf!("{} selected", "{} selecionados", entries.len()),
        palette.text_font(12.5),
        palette.text_secondary,
    );
    let look = Rect::from_center_size(pos2(head.right() - 12.0, head.center().y), Vec2::splat(26.0));
    if deco::icon_button(ui, palette, look, "pane-multi-look", Icon::Expand, true).clicked() {
        action = Some(PaneAction::QuickLook);
    }

    // Buttons sit at the bottom; the pictures give up height before the list
    // or the two-file comparison disappears, down to a third of their size.
    let step = m.pane_button_h + m.pane_button_gap;
    let buttons_top = body.bottom() - 2.0 * step - m.pane_button_h;
    let text_h = 20.0 + 24.0 + 18.0 + 14.0;
    let min_rows_h = if entries.len() == 2 { 4.0 * m.pane_row_h + 8.0 } else { m.pane_row_h };
    let room = buttons_top - 12.0 - head.bottom() - 6.0 - text_h - min_rows_h;
    let stack_h = room.clamp(m.pane_stack_h / 3.0, m.pane_stack_h);
    let scale = stack_h / m.pane_stack_h;

    // Up to three loose pictures, no card behind them; the first selected sits
    // in front and the others peek out up and to the right.
    let stack = Rect::from_min_size(pos2(body.left(), head.bottom() + 6.0), vec2(body.width(), stack_h));
    let card = vec2(m.pane_card[0], m.pane_card[1]) * scale;
    let shown = entries.len().min(3);
    for (k, entry) in entries.iter().take(shown).enumerate().rev() {
        let offset = vec2(m.pane_card_step[0], -m.pane_card_step[1]) * (k as f32 - 1.0) * scale;
        let area = Rect::from_center_size(stack.center() + offset, card);
        let art = Rect::from_center_size(area.center(), Vec2::splat(card.min_elem() * 0.85));
        if entry.kind == EntryKind::Dir {
            thumbs::paint_folder(ui, thumbs, entry, art);
        } else if !thumbs::paint(ui, palette, thumbs, entry, area, false) {
            art::paint_entry(ui.painter(), art, entry);
        }
    }

    let mut y = stack.bottom() + 20.0;
    let title = deco::line(
        ui,
        &trf!("{} items", "{} itens", entries.len()),
        palette.medium_font(17.0),
        palette.text,
        body.width(),
    );
    let title_h = title.size().y;
    ui.painter().galley(pos2(body.left(), y), title, palette.text);
    y += title_h + 3.0;
    let total: u64 = entries.iter().filter(|e| e.kind != EntryKind::Dir).filter_map(|e| e.size).sum();
    let folders = entries.iter().filter(|e| e.kind == EntryKind::Dir).count();
    let total_line = match folders {
        0 => trf!("{} in total", "{} no total", format_size(total)),
        n if n == entries.len() => trf!("{n} folders", "{n} pastas"),
        n => {
            let folders = crate::status_bar::count(n, tr!("folder", "pasta"), tr!("folders", "pastas"));
            trf!("{} in total, plus {folders}", "{} no total, mais {folders}", format_size(total))
        }
    };
    let sub = deco::line(ui, &total_line, palette.text_font(12.5), palette.text_tertiary, body.width());
    let sub_h = sub.size().y;
    ui.painter().galley(pos2(body.left(), y), sub, palette.text_tertiary);
    y += sub_h + 14.0;

    if entries.len() == 2 {
        crate::compare_view::two_files(ui, palette, entries[0], entries[1], body, &mut y);
    } else {
        name_rows(ui, palette, body, y, entries, buttons_top - 12.0);
    }

    let button = |index: usize| {
        Rect::from_min_size(
            pos2(body.left(), buttons_top + index as f32 * step),
            vec2(body.width(), m.pane_button_h),
        )
    };
    if deco::wide_button(ui, palette, button(0), "pane-multi-copy", tr!("Copy", "Copiar"), "Ctrl C", false).clicked() {
        action = Some(PaneAction::Copy);
    }
    let tag = deco::wide_button(ui, palette, button(1), "pane-multi-tag", tr!("Add tag", "Adicionar tag"), "", false);
    egui::Popup::menu(&tag)
        .align(egui::RectAlign::TOP_START)
        .width(body.width())
        .frame(deco::panel_frame(palette))
        .show(|ui| {
            let mut picked = None;
            menu::tag_dots(ui, palette, &[], &mut picked);
            match picked {
                Some(MenuAction::ToggleTag(id)) => action = Some(PaneAction::Tag(id)),
                Some(MenuAction::NewTag) => action = Some(PaneAction::NewTag),
                _ => {}
            }
        });
    if deco::wide_button(ui, palette, button(2), "pane-multi-trash", tr!("Move to Trash", "Mover para a Lixeira"), "Del", false)
        .clicked()
    {
        action = Some(PaneAction::Trash);
    }
    action
}

/// The pane for an item in the trash: its picture, where it came from and
/// when it was deleted, and the two ways out of the trash.
pub fn show_trashed(
    ui: &mut Ui,
    palette: &Palette,
    entry: &Entry,
    cache: &mut PreviewCache,
    from: &str,
    deleted: &str,
    size: &str,
) -> Option<PaneAction> {
    let m = &palette.m;
    let rect = ui.max_rect();
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.pane);
    deco::rule(
        painter,
        pos2(rect.left() + 0.5, rect.top()),
        pos2(rect.left() + 0.5, rect.bottom()),
        palette.separator,
        palette,
    );
    let body = Rect::from_min_max(
        pos2(rect.left() + m.page_pad, rect.top() + m.pane_pad_v[0]),
        pos2(rect.right() - m.page_pad, rect.bottom() - m.pane_pad_v[1]),
    );
    let mut action = None;
    let look = Rect::from_center_size(pos2(body.right() - 12.0, body.top() + 15.0), Vec2::splat(26.0));
    if deco::icon_button(ui, palette, look, "pane-trash-look", Icon::Expand, true).clicked() {
        action = Some(PaneAction::QuickLook);
    }

    let art = Rect::from_min_size(pos2(body.left(), body.top() + m.pane_tabs_h), vec2(body.width(), m.pane_art_h));
    paint_art(ui, palette, entry, cache, art);
    let mut y = art.bottom() + 22.0;
    let name = wrap_title(ui, &entry.display_name(), palette.medium_font(17.0), palette.text, body.width());
    let name_h = name.size().y;
    ui.painter().galley(pos2(body.left(), y), name, palette.text);
    y += name_h + 3.0;
    let kind =
        deco::line(ui, &kind_label(entry), palette.text_font(12.5), palette.text_tertiary, body.width());
    let kind_h = kind.size().y;
    ui.painter().galley(pos2(body.left(), y), kind, palette.text_tertiary);
    y += kind_h + 14.0;

    let step = m.pane_button_h + m.pane_button_gap;
    let buttons_top = body.bottom() - step - m.pane_button_h;
    let rows =
        [(tr!("From", "Veio de"), from.to_string()), (tr!("Deleted", "Apagado"), deleted.to_string()), (tr!("Size", "Tamanho"), size.to_string())];
    data_rows(ui, palette, body, &mut y, &rows, buttons_top - 12.0);

    let button = |index: usize| {
        Rect::from_min_size(
            pos2(body.left(), buttons_top + index as f32 * step),
            vec2(body.width(), m.pane_button_h),
        )
    };
    if deco::wide_button(ui, palette, button(0), "pane-restore", tr!("Restore", "Restaurar"), "Ctrl Z", true).clicked() {
        action = Some(PaneAction::Restore);
    }
    if deco::wide_button(ui, palette, button(1), "pane-purge", tr!("Delete permanently", "Apagar definitivamente"), "Shift Del", false)
        .clicked()
    {
        action = Some(PaneAction::Purge);
    }
    action
}

/// Name and size of each selected item between hairlines; what does not fit
/// becomes one last "mais N" row. Nothing when not even one row fits.
fn name_rows(ui: &Ui, palette: &Palette, body: Rect, top: f32, entries: &[&Entry], limit: f32) {
    let painter = ui.painter();
    let row_h = palette.m.pane_row_h;
    let fits = ((limit - top) / row_h).floor().max(0.0) as usize;
    if fits == 0 {
        return;
    }
    let listed = if entries.len() <= fits { entries.len() } else { fits - 1 };
    let rest = entries.len() - listed;
    deco::rule(
        painter,
        pos2(body.left(), top + 0.5),
        pos2(body.right(), top + 0.5),
        palette.separator,
        palette,
    );
    let row = |left: &str, right: &str, y: f32| {
        let rect = Rect::from_min_size(pos2(body.left(), y), vec2(body.width(), row_h));
        let size = deco::label_right(ui, rect, right, palette.text_font(13.0), palette.text_tertiary);
        let name = Rect::from_min_max(rect.min, pos2(size.left() - 10.0, rect.bottom()));
        deco::label_in(ui, name, left, palette.text_font(13.0), palette.text);
        deco::rule(
            painter,
            pos2(rect.left(), rect.bottom() - 0.5),
            pos2(rect.right(), rect.bottom() - 0.5),
            palette.separator,
            palette,
        );
    };
    let mut y = top;
    for entry in entries.iter().take(listed) {
        row(&entry.display_name(), &size_line(entry), y);
        y += row_h;
    }
    if rest > 0 {
        row(&trf!("{rest} more", "mais {rest}"), "", y);
    }
}

fn preview_tab(
    ui: &mut Ui,
    palette: &Palette,
    entry: &Entry,
    cache: &mut PreviewCache,
    thumbs: &mut ThumbCache,
    body: Rect,
    look: PaneLook<'_>,
) -> Option<PaneAction> {
    let m = &palette.m;
    let mut action = None;
    let top = if look.without_art {
        body.top() + 4.0
    } else {
        let most = body.height() - m.pane_facts_min;
        let wanted = if look.art_h > 0.0 { look.art_h } else { m.pane_art_h };
        let art_h = wanted.min(most).max(m.pane_art_min.min(most));
        let art = Rect::from_min_size(body.min, vec2(body.width(), art_h));
        if entry.kind == EntryKind::Dir {
            thumbs::paint_folder(ui, thumbs, entry, Rect::from_center_size(art.center(), Vec2::splat(m.pane_icon)));
        } else {
            paint_art(ui, palette, entry, cache, art);
        }
        let divider = Rect::from_min_size(pos2(body.left() - m.page_pad, art.bottom() + 4.0), vec2(body.width() + 2.0 * m.page_pad, 13.0));
        action = art_divider(ui, palette, divider, art.top(), most);
        divider.bottom()
    };
    // Below the picture everything scrolls; the buttons come last.
    let facts = Rect::from_min_max(pos2(body.left() - m.page_pad, top), pos2(body.right() + m.page_pad, body.bottom() + m.pane_pad_v[1]));
    let mut scroll_ui = ui.new_child(egui::UiBuilder::new().max_rect(facts));
    egui::ScrollArea::vertical().id_salt("quack-pane-facts").auto_shrink([false, false]).show(&mut scroll_ui, |ui| {
        let origin = ui.min_rect().top();
        let body = Rect::from_min_max(pos2(body.left(), origin), pos2(body.right(), origin + 100_000.0));
        let end = facts_body(ui, palette, entry, cache, body, look, &mut action);
        ui.allocate_space(vec2(facts.width(), end - origin + palette.m.pane_pad_v[1]));
    });
    action
}

/// Name, kind and facts from `body.top()`, then the buttons; returns where
/// they end.
fn facts_body(
    ui: &mut Ui,
    palette: &Palette,
    entry: &Entry,
    cache: &mut PreviewCache,
    body: Rect,
    look: PaneLook<'_>,
    action: &mut Option<PaneAction>,
) -> f32 {
    let mut y = body.top() + 14.0;
    let name = wrap_title(ui, &entry.display_name(), palette.medium_font(17.0), palette.text, body.width());
    let name_h = name.size().y;
    match look.edit.filter(|e| e.path == entry.path) {
        Some(edit) => {
            let field =
                Rect::from_min_size(pos2(body.left() - 6.0, y - 4.0), vec2(body.width() + 6.0, name_h + 8.0));
            rename::field(ui, palette, field, edit, false);
        }
        None => {
            ui.painter().galley(pos2(body.left(), y), name, palette.text);
        }
    }
    y += name_h + 3.0;
    let kind =
        deco::line(ui, &kind_label(entry), palette.text_font(12.5), palette.text_tertiary, body.width());
    let kind_h = kind.size().y;
    ui.painter().galley(pos2(body.left(), y), kind, palette.text_tertiary);
    y += kind_h + 14.0;

    let preview = cache.get(&entry.path, 0);
    let facts = preview.map(|p| p.facts.clone()).unwrap_or_default();
    let mut rows: Vec<(&str, String)> = Vec::new();
    if let Some(preview) = preview {
        let label = match preview.body {
            PreviewBody::Archive(_) | PreviewBody::Torrent(_) => tr!("Contents", "Conteúdo"),
            _ => tr!("Dimensions", "Dimensões"),
        };
        // A book or a font says what it is; its picture's size says nothing.
        match &facts.about {
            Some((_, about)) => rows.extend(about.iter().map(|(label, value)| (label.as_str(), value.clone()))),
            // A picture's size is in its own section.
            None if !facts.details.iter().any(|(title, _)| title == tr!("Image", "Imagem")) => {
                rows.extend(dimensions(&preview.body).map(|d| (label, d)))
            }
            None => {}
        }
    }
    let general_title = tr!("General", "Geral");
    // A folder's own "General" (its length, its newest item) goes first.
    if let Some((_, general)) = facts.details.iter().find(|(title, _)| title == general_title) {
        rows.extend(general.iter().map(|(label, value)| (label.as_str(), value.clone())));
    }
    rows.push((tr!("Size", "Tamanho"), size_line(entry)));
    if let Some(created) = facts.created {
        rows.push((tr!("Created", "Criado"), format_datetime(created)));
    }
    if let Some(modified) = entry.mtime.or(facts.modified) {
        rows.push((tr!("Modified", "Modificado"), format_relative(modified)));
    }

    let m = &palette.m;
    let sectioned = !facts.breakdown.is_empty() || facts.details.iter().any(|(title, _)| title != general_title);
    if !facts.breakdown.is_empty() {
        section_title(ui, palette, body, &mut y, tr!("Contents", "Conteúdo"));
        breakdown(ui, palette, body, &mut y, &facts.breakdown);
    }
    for (title, section) in facts.details.iter().filter(|(title, _)| title != general_title) {
        section_title(ui, palette, body, &mut y, title);
        if title == tr!("Image", "Imagem") {
            if let Some(histogram) = &facts.histogram {
                paint_histogram(ui, palette, Rect::from_min_size(pos2(body.left(), y + 4.0), vec2(body.width(), m.pane_hist_h)), histogram);
                y += m.pane_hist_h + 8.0;
            }
        }
        let section: Vec<(&str, String)> = section.iter().map(|(label, value)| (label.as_str(), value.clone())).collect();
        data_rows(ui, palette, body, &mut y, &section, f32::INFINITY);
    }
    if sectioned {
        section_title(ui, palette, body, &mut y, tr!("General", "Geral"));
    }
    data_rows(ui, palette, body, &mut y, &rows, f32::INFINITY);

    let step = m.pane_button_h + m.pane_button_gap;
    let mut buttons_top = y + 18.0;
    if let Some(PreviewBody::Nothing(message)) = preview.map(|p| &p.body) {
        if !message.is_empty() {
            let mut job = egui::text::LayoutJob::simple(
                message.clone(),
                palette.text_font(12.5),
                palette.text_secondary,
                body.width(),
            );
            job.wrap.max_rows = 4;
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            let h = galley.size().y;
            ui.painter().galley(pos2(body.left(), y + 10.0), galley, palette.text_secondary);
            let copy_path = Rect::from_min_size(pos2(body.left(), y + 10.0 + h + 10.0), vec2(body.width(), m.pane_button_h));
            if deco::wide_button(ui, palette, copy_path, "pane-denied-copy-path", tr!("Copy path", "Copiar caminho"), "", false).clicked() {
                *action = Some(PaneAction::CopyPath);
            }
            let open_info = Rect::from_min_size(pos2(body.left(), copy_path.bottom() + m.pane_button_gap), vec2(body.width(), m.pane_button_h));
            if deco::wide_button(ui, palette, open_info, "pane-denied-info", tr!("Info", "Informações"), "Ctrl I", false).clicked() {
                *action = Some(PaneAction::OpenInfo);
            }
            buttons_top = open_info.bottom() + 14.0;
        }
    }
    let open = Rect::from_min_size(pos2(body.left(), buttons_top), vec2(body.width(), m.pane_button_h));
    let quick =
        Rect::from_min_size(pos2(body.left(), buttons_top + step), vec2(body.width(), m.pane_button_h));
    let apps = (entry.kind != EntryKind::Dir)
        .then(|| crate::app_picker::menu_apps(ui.ctx(), &entry.path))
        .flatten()
        .filter(|apps| !apps.is_empty());
    match apps {
        Some(apps) => open_with_button(ui, palette, open, &apps, action),
        None => {
            if deco::wide_button(ui, palette, open, "pane-open", tr!("Open", "Abrir"), "Enter", true).clicked() {
                *action = Some(PaneAction::Open);
            }
        }
    }
    if deco::wide_button(ui, palette, quick, "pane-look", "Quick Look", tr!("Space", "Espaço"), false).clicked() {
        *action = Some(PaneAction::QuickLook);
    }
    quick.bottom()
}

/// "Open with <app>" with the default app's icon, and a chevron with the
/// file's other apps above it.
fn open_with_button(
    ui: &Ui,
    palette: &Palette,
    rect: Rect,
    apps: &[qk_core::apps::DesktopApp],
    action: &mut Option<PaneAction>,
) {
    let chevron_w = 40.0;
    let main = Rect::from_min_max(rect.min, pos2(rect.right() - chevron_w, rect.bottom()));
    let chevron = Rect::from_min_max(pos2(main.right(), rect.top()), rect.max);
    let open = ui.interact(main, egui::Id::unique("quack-pane-open"), egui::Sense::click());
    let more = ui.interact(chevron, egui::Id::unique("quack-pane-open-with"), egui::Sense::click());
    let painter = ui.painter();
    let hover = palette.primary_fill.gamma_multiply(0.9);
    let left = CornerRadius { nw: 8, sw: 8, ne: 0, se: 0 };
    let right = CornerRadius { nw: 0, sw: 0, ne: 8, se: 8 };
    painter.rect_filled(main, left, if open.hovered() { hover } else { palette.primary_fill });
    painter.rect_filled(chevron, right, if more.hovered() { hover } else { palette.primary_fill });
    let ink = palette.primary_text;
    painter.line_segment(
        [pos2(chevron.left(), rect.top() + 8.0), pos2(chevron.left(), rect.bottom() - 8.0)],
        Stroke::new(palette.hairline(), ink.gamma_multiply(0.25)),
    );
    let app = &apps[0];
    let mut text_left = main.left() + 14.0;
    if let Some(icon) = crate::app_picker::app_icon(ui.ctx(), &app.id) {
        let at = Rect::from_min_size(pos2(text_left, rect.center().y - 9.0), Vec2::splat(18.0));
        painter.image(icon.id(), at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
        text_left += 26.0;
    }
    let key = deco::keycap(ui, palette, pos2(main.right() - 10.0, rect.center().y), "Enter", ink);
    let label = Rect::from_min_max(pos2(text_left, rect.top()), pos2(key.left() - 8.0, rect.bottom()));
    deco::label_in(ui, label, &trf!("Open with {}", "Abrir com {}", app.name), palette.medium_font(13.0), ink);
    paint(painter, Rect::from_center_size(chevron.center(), Vec2::splat(14.0)), Icon::ChevronUp, ink);
    if open.hovered() || more.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if open.clicked() {
        *action = Some(PaneAction::Open);
    }
    egui::Popup::menu(&more).align(egui::RectAlign::TOP_END).width(rect.width()).show(|ui| {
        menu::begin(ui, palette);
        for (index, app) in apps.iter().take(6).enumerate() {
            if menu::app_item(ui, palette, app, if index == 0 { tr!("Default", "Padrão") } else { "" }) {
                *action = Some(PaneAction::OpenWith(app.id.clone()));
            }
        }
        menu::divider(ui, palette);
        let mut picked = None;
        menu::item(ui, palette, None, tr!("Other app…", "Outro aplicativo…"), "", true, MenuAction::OpenWithOther, &mut picked);
        if picked.is_some() {
            *action = Some(PaneAction::OpenWithOther);
        }
    });
}

fn info_tab(
    ui: &mut Ui,
    palette: &Palette,
    entry: &Entry,
    cache: &mut PreviewCache,
    body: Rect,
    look: &mut PaneLook<'_>,
) -> Option<PaneAction> {
    let mut action = None;
    // The name, in a field: clicking it renames.
    let field = Rect::from_min_size(body.min, vec2(body.width(), palette.m.pane_name_h));
    if let Some(edit) = look.edit.as_deref_mut().filter(|e| e.path == entry.path) {
        let painter = ui.painter();
        painter.rect_filled(field, CornerRadius::same(palette.m.icon_button_radius), palette.content);
        painter.rect_stroke(field, CornerRadius::same(palette.m.icon_button_radius), Stroke::new(palette.hairline(), palette.text_tertiary), StrokeKind::Inside);
        rename::field(ui, palette, field.shrink2(vec2(6.0, 0.0)), edit, false);
    } else {
        let response = ui.interact(field, egui::Id::unique((ui.ctx().viewport_id(), "quack-pane-name")), egui::Sense::click());
        let painter = ui.painter();
        painter.rect_filled(field, CornerRadius::same(palette.m.icon_button_radius), palette.content);
        let border = if response.hovered() { palette.text_tertiary } else { palette.separator_strong };
        painter.rect_stroke(field, CornerRadius::same(palette.m.icon_button_radius), Stroke::new(palette.hairline(), border), StrokeKind::Inside);
        deco::label_in(
            ui,
            field.shrink2(vec2(12.0, 0.0)),
            &entry.display_name(),
            palette.medium_font(13.5),
            palette.text,
        );
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
        if response.clicked() {
            action = Some(PaneAction::Rename);
        }
    }

    // The rest scrolls when the window is too short for it; its height is
    // last frame's, measured as it was drawn.
    let area = Rect::from_min_max(pos2(body.left(), field.bottom() + 14.0), body.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
    let height_id = egui::Id::unique("quack-info-height");
    let height = ui.data(|d| d.get_temp::<f32>(height_id)).unwrap_or(area.height());
    let preview = cache.get(&entry.path, 0);
    egui::ScrollArea::vertical().id_salt("quack-info").auto_shrink([false, false]).show(&mut child, |ui| {
        let (sheet, _) = ui.allocate_exact_size(vec2(area.width(), height), egui::Sense::hover());
        let page = Rect::from_min_max(sheet.min, pos2(sheet.right(), f32::INFINITY));
        let mut y = sheet.top() + 6.0;
        if let Some(picked) = info_sheet(ui, palette, entry, preview, look, page, &mut y) {
            action = Some(picked);
        }
        ui.data_mut(|d| d.insert_temp(height_id, y - sheet.top() + 12.0));
    });
    action
}

/// Everything below the name, from `*y` down; `*y` ends under the last line.
fn info_sheet(
    ui: &mut Ui,
    palette: &Palette,
    entry: &Entry,
    preview: Option<&crate::preview_cache::Preview>,
    look: &PaneLook<'_>,
    body: Rect,
    y: &mut f32,
) -> Option<PaneAction> {
    let mut action = None;
    let m = &palette.m;
    let no_facts = crate::preview_cache::FileFacts::default();
    let facts = preview.map_or(&no_facts, |p| &p.facts);
    let limit = f32::INFINITY;

    section(ui, palette, body, y, tr!("General", "Geral"));
    let size = match (entry.kind, facts.bytes.or(entry.size)) {
        (EntryKind::Dir, _) | (_, None) => size_line(entry),
        (_, Some(bytes)) if bytes >= 1000 => {
            format!("{} ({} bytes)", format_size(bytes), grouped(bytes as usize))
        }
        (_, Some(bytes)) => format_size(bytes),
    };
    let mut rows: Vec<(&str, String)> = vec![(tr!("Type", "Tipo"), kind_label(entry)), (tr!("Size", "Tamanho"), size)];
    if let Some(parent) = entry.path.parent() {
        rows.push((tr!("Where", "Onde"), home_relative(parent)));
    }
    if let Some(target) = &entry.link_target {
        rows.push((tr!("Points to", "Aponta para"), target.display().to_string()));
        if entry.kind == EntryKind::Symlink {
            rows.push((tr!("Status", "Estado"), tr!("broken link", "link quebrado").to_string()));
        }
    }
    if let Some(created) = facts.created {
        rows.push((tr!("Created", "Criado"), format_datetime(created)));
    }
    if let Some(modified) = entry.mtime.or(facts.modified) {
        rows.push((tr!("Modified", "Modificado"), format_datetime(modified)));
    }
    if let Some(accessed) = facts.accessed {
        rows.push((tr!("Opened", "Aberto"), format_relative(accessed)));
    }
    data_rows_at(ui, palette, body, y, &rows, limit, palette.m.info_row_h);

    if entry.kind == EntryKind::Symlink && entry.link_target.is_some() {
        *y += 8.0;
        let badge_rect = Rect::from_min_size(pos2(body.left(), *y), vec2(104.0, 20.0));
        ui.painter().rect_filled(badge_rect, CornerRadius::same(5), palette.raised);
        ui.painter().rect_stroke(badge_rect, CornerRadius::same(5), Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
        deco::label_center(ui, badge_rect, tr!("broken link", "link quebrado"), palette.text_font(11.0), palette.text_secondary);
        *y = badge_rect.bottom() + 8.0;
        let mut row_y = *y;
        for (salt, label, act) in [
            ("info-symlink-edit", tr!("Edit link target", "Editar destino do link"), PaneAction::EditSymlink),
            ("info-symlink-copy", tr!("Copy target", "Copiar destino"), PaneAction::CopySymlinkTarget),
            ("info-symlink-remove", tr!("Remove broken link", "Remover link quebrado"), PaneAction::RemoveSymlink),
        ] {
            let mut tmp_y = row_y;
            let resp = small_button(ui, palette, pos2(body.left(), row_y), salt, label, &mut tmp_y);
            if resp.clicked() {
                action = Some(act);
            }
            row_y = tmp_y + 6.0;
        }
        *y = row_y;
    }

    if let Some(body_kind) = preview.map(|p| &p.body) {
        let extra: Option<(&str, Vec<(&str, String)>)> = match body_kind {
            // What the file says about itself (a book, a font) comes first:
            // their picture is a cover or a sample, not the file.
            _ if facts.about.is_some() => facts.about.as_ref().map(|(title, rows)| {
                (title.as_str(), rows.iter().map(|(label, value)| (label.as_str(), value.clone())).collect())
            }),
            PreviewBody::Image { .. } | PreviewBody::Animated { .. } => {
                let mut rows: Vec<(&str, String)> =
                    dimensions(body_kind).map(|v| (tr!("Dimensions", "Dimensões"), v)).into_iter().collect();
                rows.extend(facts.color.clone().map(|c| (tr!("Color", "Cor"), c)));
                Some((tr!("Image", "Imagem"), rows))
            }
            PreviewBody::Pdf { .. } => dimensions(body_kind).map(|v| (tr!("Document", "Documento"), vec![(tr!("Pages", "Páginas"), v)])),
            PreviewBody::Text { lines, .. } => Some((tr!("Text", "Texto"), vec![(tr!("Lines", "Linhas"), grouped(*lines))])),
            PreviewBody::Markdown(doc) => Some((tr!("Text", "Texto"), vec![(tr!("Lines", "Linhas"), grouped(doc.lines))])),
            PreviewBody::Archive(tree) => Some((
                tr!("Contents", "Conteúdo"),
                vec![
                    (tr!("Items", "Itens"), crate::archive_view::count_line(tree.count, tree.partial)),
                    (tr!("Uncompressed", "Descompactado"), format_size(tree.total)),
                ],
            )),
            PreviewBody::Torrent(torrent) => Some((
                "Torrent",
                vec![
                    (tr!("Files", "Arquivos"), crate::archive_view::files_line(torrent.file_count())),
                    ("Total", format_size(torrent.total)),
                    (tr!("Trackers", "Rastreadores"), grouped(torrent.trackers.len())),
                    ("Hash", torrent.hash_hex()),
                ],
            )),
            _ => None,
        };
        if let Some((title, rows)) = extra.filter(|(_, rows)| !rows.is_empty()) {
            *y += m.info_gap;
            section(ui, palette, body, y, title);
            data_rows_at(ui, palette, body, y, &rows, limit, palette.m.info_row_h);
        }
    }

    if let Some(mode) = facts.mode {
        *y += m.info_gap;
        section(ui, palette, body, y, tr!("Permissions", "Permissões"));
        let classes = [
            (tr!("Owner", "Dono"), facts.owner.as_deref(), Class::Owner),
            (tr!("Group", "Grupo"), facts.group.as_deref(), Class::Group),
            (tr!("Others", "Outros"), None, Class::Others),
        ];
        for (label, name, class) in classes {
            if let Some(access) = access_row(ui, palette, body, y, label, name, perms::access(mode, class)) {
                action = Some(PaneAction::SetAccess(class, access));
            }
        }
        if entry.kind == EntryKind::File {
            *y += 8.0;
            let is_exec = mode & 0o100 != 0;
            let exec_label = if is_exec { tr!("Executable (+x): yes", "Executável (+x): sim") } else { tr!("Executable (+x): no", "Executável (+x): não") };
            let mut tmp_y = *y;
            if small_button(ui, palette, pos2(body.left(), *y), "info-toggle-exec", exec_label, &mut tmp_y).clicked() {
                action = Some(PaneAction::ToggleExec);
            }
            *y = tmp_y;
        } else if entry.kind == EntryKind::Dir {
            *y += 8.0;
            let mut tmp_y = *y;
            if small_button(ui, palette, pos2(body.left(), *y), "info-perms-recursive", tr!("Apply to subfolders", "Aplicar às subpastas"), &mut tmp_y).clicked() {
                action = Some(PaneAction::ApplyAccessRecursive(mode & 0o777));
            }
            *y = tmp_y;
        }
    }

    if look.tags_known {
        *y += m.info_gap;
        section(ui, palette, body, y, "Tags");
        // The dots wrap onto as many lines as the tags need.
        let mut x = body.left() + m.tag_ring_r;
        let set = crate::tag_set::get(ui.ctx());
        for (tag, color) in set.iter() {
            if x + m.tag_ring_r > body.right() && x > body.left() + m.tag_ring_r {
                x = body.left() + m.tag_ring_r;
                *y += m.tag_dot_step;
            }
            let center = pos2(x, *y + m.tag_ring_r);
            let hit = Rect::from_center_size(center, Vec2::splat(m.tag_dot_step));
            let response = ui
                .interact(hit, egui::Id::unique(("quack-info-tag", &tag.id)), egui::Sense::click())
                .on_hover_text(&tag.name);
            let on = entry.tags.contains(&tag.id);
            ui.painter().circle_filled(center, m.tag_dot_r, color);
            if on || response.hovered() {
                let ring = if on { palette.text } else { palette.text_tertiary };
                ui.painter().circle_stroke(center, m.tag_ring_r, Stroke::new(1.2, ring));
            }
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked() {
                action = Some(PaneAction::ToggleTag(tag.id.clone()));
            }
            x += m.tag_dot_step;
        }
        if set.len() < qk_core::tags::MAX_TAGS {
            if x + m.tag_ring_r > body.right() {
                x = body.left() + m.tag_ring_r;
                *y += m.tag_dot_step;
            }
            let center = pos2(x, *y + m.tag_ring_r);
            let hit = Rect::from_center_size(center, Vec2::splat(m.tag_dot_step));
            let response = ui
                .interact(hit, egui::Id::unique("quack-info-tag-new"), egui::Sense::click())
                .on_hover_text(tr!("New tag", "Nova tag"));
            let color = if response.hovered() { palette.text } else { palette.text_tertiary };
            ui.painter().circle_stroke(center, m.tag_dot_r, Stroke::new(1.2, color));
            crate::icons::paint(ui.painter(), Rect::from_center_size(center, Vec2::splat(m.tag_dot_r * 1.6)), crate::icons::Icon::Plus, color);
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked() {
                action = Some(PaneAction::NewTag);
            }
        }
        *y += 2.0 * m.tag_ring_r;
    }

    // Only a file has contents to hash (a link is checked by the worker:
    // a pipe or a device behind it is refused, never read).
    if matches!(entry.kind, EntryKind::File | EntryKind::Symlink) {
        *y += m.info_gap;
        section(ui, palette, body, y, tr!("Integrity · BLAKE3 / SHA-256", "Integridade · BLAKE3 / SHA-256"));
        match look.integrity {
            Integrity::NotAsked => {
                if small_button(ui, palette, pos2(body.left(), *y + 2.0), "info-hash", tr!("Compute", "Calcular"), y)
                    .clicked()
                {
                    action = Some(PaneAction::ComputeHash);
                }
            }
            Integrity::Computing | Integrity::Failed(_) => {
                let text = match look.integrity {
                    Integrity::Failed(error) => trf!("Could not compute: {error}", "Não deu para calcular: {error}"),
                    _ => tr!("Computing…", "Calculando…").to_string(),
                };
                let line = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), m.info_line_h));
                deco::label_in(ui, line, &text, palette.text_font(12.5), palette.text_tertiary);
                *y = line.bottom();
            }
            Integrity::Done { blake3, sha256 } => {
                let lbl = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), m.info_line_h));
                deco::label_in(ui, lbl, "BLAKE3", palette.label_font(), palette.text_tertiary);
                *y += m.info_line_h;
                let groups: Vec<&str> =
                    (0..blake3.len()).step_by(8).map(|i| &blake3[i..(i + 8).min(blake3.len())]).collect();
                for line in groups.chunks(4) {
                    let rect = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), m.info_line_h));
                    deco::label_in(ui, rect, &line.join(" "), palette.mono_font(11.0), palette.text_secondary);
                    *y += m.info_line_h;
                }
                let mut copy_y = *y + 6.0;
                if small_button(ui, palette, pos2(body.left(), copy_y), "info-hash-copy", tr!("Copy BLAKE3", "Copiar BLAKE3"), &mut copy_y).clicked() {
                    action = Some(PaneAction::CopyHash);
                }
                *y = copy_y + 10.0;

                let lbl2 = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), m.info_line_h));
                deco::label_in(ui, lbl2, "SHA-256", palette.label_font(), palette.text_tertiary);
                *y += m.info_line_h;
                let groups2: Vec<&str> =
                    (0..sha256.len()).step_by(8).map(|i| &sha256[i..(i + 8).min(sha256.len())]).collect();
                for line in groups2.chunks(4) {
                    let rect = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), m.info_line_h));
                    deco::label_in(ui, rect, &line.join(" "), palette.mono_font(11.0), palette.text_secondary);
                    *y += m.info_line_h;
                }
                let mut copy2_y = *y + 6.0;
                if small_button(ui, palette, pos2(body.left(), copy2_y), "info-sha256-copy", tr!("Copy SHA-256", "Copiar SHA-256"), &mut copy2_y).clicked() {
                    action = Some(PaneAction::CopySha256);
                }
                *y = copy2_y + 12.0;

                // Compare field persisted per entry in egui temp data.
                let cmp_id = egui::Id::unique(("quack-hash-cmp", &entry.path));
                let mut expected: String = ui.ctx().data(|d| d.get_temp(cmp_id)).unwrap_or_default();
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(
                    Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), 28.0)),
                ));
                child.add(
                    egui::TextEdit::singleline(&mut expected)
                        .id(cmp_id.with("edit"))
                        .hint_text(tr!("Compare hash", "Comparar hash"))
                        .font(palette.mono_font(11.0))
                        .desired_width(body.width())
                        .margin(egui::Margin::symmetric(8, 5)),
                );
                ui.ctx().data_mut(|d| d.insert_temp(cmp_id, expected.clone()));
                *y += 32.0;
                let norm: String = expected.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
                if !norm.is_empty() {
                    let (msg, color) = if norm == blake3.to_ascii_lowercase() {
                        (tr!("Matches (BLAKE3)", "Confere (BLAKE3)"), palette.text)
                    } else if norm == sha256.to_ascii_lowercase() {
                        (tr!("Matches (SHA-256)", "Confere (SHA-256)"), palette.text)
                    } else {
                        (tr!("Does not match", "Não confere"), palette.danger)
                    };
                    let res = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), m.info_line_h));
                    deco::label_in(ui, res, msg, palette.medium_font(12.0), color);
                    *y += m.info_line_h;
                }
            }
        }
    }
    action
}

/// An outlined button sized to its label, at `origin`; `*y` moves under it.
fn small_button(
    ui: &Ui,
    palette: &Palette,
    origin: Pos2,
    salt: &str,
    label: &str,
    y: &mut f32,
) -> egui::Response {
    let width =
        deco::line(ui, label, palette.medium_font(13.0), palette.text, 300.0).size().x + 2.0 * 14.0 + 6.0;
    let rect = Rect::from_min_size(origin, vec2(width, palette.m.info_button_h));
    *y = rect.bottom();
    deco::wide_button(ui, palette, rect, salt, label, "", false)
}

/// "Owner  ana  [Read and write ⌄]": the class, who it is, and a menu of
/// the three accesses. Returns the access picked.
fn access_row(
    ui: &mut Ui,
    palette: &Palette,
    body: Rect,
    y: &mut f32,
    label: &str,
    name: Option<&str>,
    access: Access,
) -> Option<Access> {
    let m = &palette.m;
    let row = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), m.access_h + 10.0));
    let font = palette.text_font(12.5);
    let text_w = deco::line(ui, access.label(), font.clone(), palette.text, body.width()).size().x;
    // Label, a gap, the chevron's room.
    let button_w = 10.0 + text_w + 28.0;
    let button = Rect::from_min_max(
        pos2(row.right() - button_w, row.center().y - m.access_h * 0.5),
        pos2(row.right(), row.center().y + m.access_h * 0.5),
    );
    deco::label_in(
        ui,
        Rect::from_min_size(row.min, vec2(m.info_label_w, row.height())),
        label,
        palette.text_font(12.0),
        palette.text_tertiary,
    );
    if let Some(name) = name {
        let value = Rect::from_min_max(
            pos2(body.left() + m.info_label_w + 6.0, row.top()),
            pos2(button.left() - 8.0, row.bottom()),
        );
        deco::label_in(ui, value, name, palette.text_font(13.0), palette.text);
    }
    let response = ui.interact(button, egui::Id::unique(("quack-access", label)), egui::Sense::click());
    let radius = CornerRadius::same(m.item_radius);
    if response.hovered() {
        ui.painter().rect_filled(button, radius, palette.hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.painter().rect_stroke(button, radius, Stroke::new(palette.hairline(), palette.separator_strong), StrokeKind::Inside);
    deco::label_in(ui, button.shrink2(vec2(10.0, 0.0)), access.label(), font, palette.text);
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(button.right() - 14.0, button.center().y), Vec2::splat(10.0)),
        Icon::ChevronDown,
        palette.text_tertiary,
    );
    let mut picked = None;
    egui::Popup::menu(&response).frame(deco::panel_frame(palette)).show(|ui| {
        menu::begin(ui, palette);
        for option in Access::ALL {
            let (item, _) =
                menu::row(ui, palette, (option == access).then_some(Icon::Check), option.label(), true);
            if item.clicked() {
                if option != access {
                    picked = Some(option);
                }
                ui.close();
            }
        }
    });
    *y = row.bottom();
    picked
}

fn section(ui: &Ui, palette: &Palette, body: Rect, y: &mut f32, title: &str) {
    let rect = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), 22.0));
    deco::label_in(ui, rect, title, palette.label_font(), palette.text_tertiary);
    *y += 24.0;
}

/// Label and value rows between hairlines; values wrap to two lines.
fn wrap_title(ui: &Ui, text: &str, font: egui::FontId, color: egui::Color32, max_width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, max_width.max(1.0));
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(1.0),
        max_rows: 3,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.painter().layout_job(job)
}

fn data_rows(ui: &Ui, palette: &Palette, body: Rect, y: &mut f32, rows: &[(&str, String)], limit: f32) {
    data_rows_at(ui, palette, body, y, rows, limit, palette.m.pane_row_h);
}

/// [`data_rows`] with its own row height: Info packs them tighter.
fn data_rows_at(
    ui: &Ui,
    palette: &Palette,
    body: Rect,
    y: &mut f32,
    rows: &[(&str, String)],
    limit: f32,
    row_h: f32,
) {
    let painter = ui.painter();
    let label_w = palette.m.info_label_w;
    let value_left = body.left() + label_w + 6.0;
    for (label, value) in rows {
        let mut job = egui::text::LayoutJob::simple(
            value.clone(),
            palette.text_font(13.0),
            palette.text,
            body.right() - value_left,
        );
        job.wrap.max_rows = 2;
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let height = row_h.max(galley.size().y + 16.0);
        if *y + height > limit {
            break;
        }
        let row = Rect::from_min_size(pos2(body.left(), *y), vec2(body.width(), height));
        deco::label_in(
            ui,
            Rect::from_min_size(row.min, vec2(label_w, height)),
            label,
            palette.text_font(12.0),
            palette.text_tertiary,
        );
        painter.galley(pos2(value_left, row.center().y - galley.size().y * 0.5), galley, palette.text);
        deco::rule(
            painter,
            pos2(row.left(), row.bottom() - 0.5),
            pos2(row.right(), row.bottom() - 0.5),
            palette.separator,
            palette,
        );
        *y += height;
    }
}

fn size_line(entry: &Entry) -> String {
    match entry.kind {
        EntryKind::Dir => entry.children.map(format_count).unwrap_or_else(|| "—".to_string()),
        _ => entry.size.map(format_size).unwrap_or_else(|| "—".to_string()),
    }
}

/// "2400 × 3600 px" for pictures, "6 pages · A4" for PDFs.
fn dimensions(body: &PreviewBody) -> Option<String> {
    match body {
        PreviewBody::Image { source, .. } => Some(format!("{} × {} px", source[0], source[1])),
        PreviewBody::Animated { delays, source, .. } => {
            Some(trf!("{} × {} px · {} frames", "{} × {} px · {} quadros", source[0], source[1], delays.len()))
        }
        PreviewBody::Pdf { pages, paper, .. } => {
            let pages = if *pages == 1 { tr!("1 page", "1 página").to_string() } else { trf!("{pages} pages", "{pages} páginas") };
            Some(match paper {
                Some(paper) => format!("{pages} · {paper}"),
                None => pages,
            })
        }
        PreviewBody::Archive(tree) => Some(crate::archive_view::count_line(tree.count, tree.partial)),
        PreviewBody::Torrent(torrent) => Some(crate::archive_view::files_line(torrent.file_count())),
        _ => None,
    }
}

/// `~/Documents/Clients` for paths under the home folder.
pub fn home_relative(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The big picture at the top: the image itself, the folder, or the file's icon.
fn paint_art(ui: &Ui, palette: &Palette, entry: &Entry, cache: &mut PreviewCache, art: Rect) {
    let painter = ui.painter();
    let big = Rect::from_center_size(art.center(), Vec2::splat(palette.m.pane_icon));
    if entry.kind == EntryKind::Dir {
        art::paint_entry(painter, big, entry);
        return;
    }
    if let Some(texture) = cache.texture_for(ui.ctx(), &entry.path, 0, art.width().max(art.height()) * palette.ppp) {
        let rect = crate::preview_cache::fit_rect(&texture, art, palette.ppp);
        painter.image(
            texture.id(),
            rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        return;
    }
    match cache.get(&entry.path, 0).map(|p| &p.body) {
        Some(PreviewBody::Archive(tree)) => {
            crate::archive_view::tree_fit(ui, palette, &tree.entries, art.shrink2(vec2(0.0, 6.0)));
            return;
        }
        Some(PreviewBody::Torrent(torrent)) => {
            crate::archive_view::tree_fit(ui, palette, &torrent.files, art.shrink2(vec2(0.0, 6.0)));
            return;
        }
        Some(PreviewBody::Markdown(doc)) => {
            crate::markdown_view::paint_fit(ui, palette, doc, art.shrink2(vec2(0.0, 8.0)));
            return;
        }
        _ => {}
    }
    if let Some(PreviewBody::Text { body, .. }) = cache.get(&entry.path, 0).map(|p| &p.body) {
        let font = palette.mono_font(11.0);
        let mut y = art.top() + 8.0;
        for line in body.lines().take(14) {
            let galley = deco::line(ui, line, font.clone(), palette.text_secondary, art.width());
            let h = galley.size().y;
            painter.galley(pos2(art.left(), y), galley, palette.text_secondary);
            y += h + 3.0;
            if y > art.bottom() - h {
                break;
            }
        }
        return;
    }
    art::paint_entry(painter, big, entry);
}
