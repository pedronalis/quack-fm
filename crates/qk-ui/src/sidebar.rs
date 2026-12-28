//! Sidebar: Favorites, Disks, Tags, and Recents and the trash pinned side
//! by side at the bottom.

use std::path::{Path, PathBuf};

use egui::{CornerRadius, CursorIcon, Id, Rect, Sense, Ui, Vec2, pos2, vec2};

use qk_core::{EntryKind, Favorite, SpaceInfo, TagDef, format_size};

use crate::deco;
use crate::dnd;
use crate::icons::{Icon, paint, place_icon};
use crate::menu::{self, MenuAction};
use crate::theme::Palette;

#[derive(Default)]
pub struct SidebarState {
    pub selected: Option<PathBuf>,
    pub recent: bool,
    /// The tag (by id) whose files are listed, highlighted instead of a place.
    pub tag: Option<String>,
    /// The new-tag editor is open: its "+" stays lit.
    pub new_tag_open: bool,
    /// The focused folder: the disk that holds it is drawn as current.
    pub folder: Option<PathBuf>,
    /// The favorite whose popover is open: its row stays lit.
    pub editing: Option<usize>,
    /// A disk being renamed in its row; its `path` is the disk's.
    pub disk_rename: Option<crate::rename::InlineEdit>,
}

/// A disk row: mounted ones show their free space, and an eject button when
/// they can be taken out; unmounted ones are dimmed.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskView {
    pub label: String,
    /// Where it is mounted; the device itself while it is not.
    pub path: PathBuf,
    pub space: Option<SpaceInfo>,
    pub mounted: bool,
    /// `/dev/sdb2`, when `lsblk` saw it.
    pub device: Option<PathBuf>,
    /// "2 TB · NTFS · USB".
    pub detail: String,
    pub ejectable: bool,
    /// Not kept by the system for itself: it can be renamed and switched off.
    pub external: bool,
    /// An encrypted disk still locked: a password opens it.
    pub locked: bool,
    /// In bytes, when `lsblk` saw it.
    pub size: u64,
    /// "exfat", "vfat"…, when known.
    pub fstype: Option<String>,
    /// The whole disk it lives on (`/dev/sdb`), when `lsblk` saw it.
    pub disk: Option<PathBuf>,
    /// Opened only for reading: nothing on it can change.
    pub read_only: bool,
}

pub struct SidebarView<'a> {
    pub favorites: &'a [Favorite],
    pub disks: &'a [DiskView],
    pub network: &'a [qk_core::network::NetPlace],
    pub trash: Option<&'a Path>,
    pub trash_items: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SidebarAction {
    Disconnect(String),
    Recent,
    Open(PathBuf),
    /// A tag's files, by id.
    Tag(String),
    /// Unmount the disk mounted at this path.
    Eject(PathBuf),
    /// An unmounted disk, by device: its own place with Mount.
    Unmounted(PathBuf),
    /// An item of a disk's menu; `path` is the disk's row.
    Disk { path: PathBuf, action: MenuAction },
    /// The "+" beside Tags: open the new-tag editor hanging from this point.
    NewTag(egui::Pos2),
    /// An item of a favorite's menu; `at` is where its popover would hang.
    Favorite { index: usize, action: MenuAction, at: egui::Pos2 },
    /// Items let go on a favorite, disk, or network place: move or copy with Ctrl.
    Drop(dnd::Dropped),
    /// Items let go on the trash footer row.
    Trash(Vec<PathBuf>),
    /// Items let go on a tag row.
    TagDrop { paths: Vec<PathBuf>, tag_id: String },
    /// A folder let go between the favorites: it becomes one at slot `at`.
    DropFavorite { path: PathBuf, at: usize },
    /// A favorite dragged to the slot before `to` (`to` = len: last).
    MoveFavorite { from: usize, to: usize },
}

/// A favorite being dragged to a new place in the list.
struct Reorder(usize);

pub fn show(
    ui: &mut Ui,
    palette: &Palette,
    view: &SidebarView,
    state: &mut SidebarState,
) -> Option<SidebarAction> {
    let mut action = None;
    let full = ui.max_rect();
    // Short windows tighten spacing while respecting the user's configured row height.
    let compact = full.height() < 720.0;
    let row_h = palette.m.sidebar_row_h;
    let gap = if compact { 12.0 } else { 16.0 };
    let trash_count = (view.trash_items > 0).then(|| view.trash_items.to_string());
    let foot_font = palette.text_font(12.0);
    let side_by_side = view.trash.is_none() || {
        let half = full.width() * 0.5;
        let recent_w = deco::line(ui, tr!("Recents", "Recentes"), foot_font.clone(), palette.text, 200.0).size().x;
        let trash_w = deco::line(ui, tr!("Trash", "Lixeira"), foot_font.clone(), palette.text, 200.0).size().x;
        let count_w = trash_count
            .as_deref()
            .map_or(0.0, |c| deco::line(ui, c, palette.text_font(11.0), palette.text, 80.0).size().x + 6.0);
        // Each half has 6 outer + 26 icon/gap + 6 inner padding = 38 px (plus 4 px between plates).
        recent_w + 42.0 <= half && trash_w + count_w + 42.0 <= half
    };
    let foot_h = if side_by_side { (20.0 + row_h).max(44.0) } else { 20.0 + row_h * 2.0 };
    let list_rect = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - foot_h));

    let mut list_ui = ui.new_child(egui::UiBuilder::new().max_rect(list_rect));
    egui::ScrollArea::vertical().id_salt("quack-sidebar-scroll").auto_shrink([false, false]).show(
        &mut list_ui,
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let label = section_label(ui, palette, tr!("Favorites", "Favoritos"), 6.0);
            if let Some(a) = favorites(ui, palette, row_h, view.favorites, state, label) {
                action = Some(a);
            }

            if !view.disks.is_empty() {
                let label = section_label(ui, palette, tr!("Disks", "Discos"), gap);
                deco::label_right(
                    ui,
                    label.shrink2(vec2(18.0, 0.0)),
                    tr!("free", "livre"),
                    palette.text_font(11.0),
                    palette.text_tertiary.gamma_multiply(0.8),
                );
                let current = state.folder.as_deref().and_then(|folder| {
                    view.disks
                        .iter()
                        .filter(|disk| disk.mounted && folder.starts_with(&disk.path))
                        .max_by_key(|disk| disk.path.components().count())
                        .map(|disk| disk.path.as_path())
                });
                for disk in view.disks {
                    let selected = state.selected.as_deref() == Some(&disk.path);
                    let current = current == Some(disk.path.as_path());
                    if let Some(a) = disk_row(ui, palette, row_h, disk, selected, current, &mut state.disk_rename) {
                        action = Some(a);
                    }
                }
            }

            if !view.network.is_empty() {
                section_label(ui, palette, tr!("Network", "Rede"), gap);
                for place in view.network {
                    if let Some(picked) = network_row(ui, palette, row_h, place,
                        state.folder.as_deref().is_some_and(|p| p.starts_with(&place.path))) { action = Some(picked); }
                }
            }

            let label = section_label(ui, palette, "Tags", gap);
            if let Some(at) = add_button(ui, palette, label, state.new_tag_open) {
                action = Some(SidebarAction::NewTag(at));
            }
            let set = crate::tag_set::get(ui.ctx());
            for (tag, color) in set.iter() {
                if let Some(a) = tag_row(ui, palette, row_h, tag, color, state.tag.as_ref() == Some(&tag.id)) {
                    action = Some(a);
                }
            }
            ui.add_space(10.0);
        },
    );

    let carried = dnd::carried(ui.ctx());
    let (pointer, released) = ui.ctx().input(|i| (i.pointer.hover_pos(), i.pointer.primary_released()));
    let area = Rect::from_min_max(pos2(full.left(), full.bottom() - foot_h), full.max);
    deco::rule(
        ui.painter(),
        pos2(area.left() + 10.0, area.top() + 0.5),
        pos2(area.right() - 10.0, area.top() + 0.5),
        palette.separator,
        palette,
    );
    let row = area.shrink2(vec2(0.0, 10.0));
    let (recent, trash_rect) = if side_by_side {
        let half = if view.trash.is_some() { row.width() / 2.0 } else { row.width() };
        let r = Rect::from_min_max(row.min, pos2((row.left() + half).min(row.right()), row.bottom()));
        let t = Rect::from_min_max(pos2(row.left() + half, row.top()), row.max);
        (r, t)
    } else {
        let r = Rect::from_min_size(row.min, vec2(row.width(), row_h));
        let t = Rect::from_min_size(pos2(row.left(), row.top() + row_h), vec2(row.width(), row_h));
        (r, t)
    };
    if foot_row(ui, palette, recent, Icon::Restore, tr!("Recents", "Recentes"), state.recent, None, side_by_side) {
        action = Some(SidebarAction::Recent);
    }
    if let Some(trash) = view.trash {
        let rect = trash_rect;
        let selected = state.selected.as_deref() == Some(trash);
        if foot_row(ui, palette, rect, Icon::Trash, tr!("Trash", "Lixeira"), selected, trash_count.as_deref(), side_by_side) {
            action = Some(SidebarAction::Open(trash.to_path_buf()));
        }
        let drop_rect = rect.shrink2(vec2(if side_by_side { 6.0 } else { 10.0 }, 0.0));
        if let Some(c) = carried.as_ref().filter(|c| dnd::takes(trash, &c.paths)) {
            if dnd::drop_hit(ui, drop_rect, pointer) {
                dnd::drop_ring(ui.painter(), palette, drop_rect, 7);
                if released {
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    action = Some(SidebarAction::Trash(c.paths.clone()));
                }
            }
        }
    }

    action
}

/// The favorites: each opens on a click, has its own menu and drags to a new
/// place; items dragged in from a view drop into one, and a single folder
/// also between them (the edges of a row are "between", its middle "into").
fn favorites(
    ui: &mut Ui,
    palette: &Palette,
    row_h: f32,
    list: &[Favorite],
    state: &SidebarState,
    label: Rect,
) -> Option<SidebarAction> {
    let mut action = None;
    let reorder = egui::DragAndDrop::payload::<Reorder>(ui.ctx()).map(|r| r.0);
    let carried = dnd::carried(ui.ctx());
    // What is carried over the section: one of these favorites, or one folder
    // from a view that is not a favorite yet.
    let folder = carried
        .as_ref()
        .filter(|c| c.paths.len() == 1 && c.first.kind == EntryKind::Dir)
        .filter(|c| !list.iter().any(|f| f.path == c.paths[0]))
        .map(|c| c.paths[0].clone());
    let (pointer, released) = ui.ctx().input(|i| (i.pointer.hover_pos(), i.pointer.primary_released()));
    let mut into = false;
    let mut rows = Vec::with_capacity(list.len());
    for (index, favorite) in list.iter().enumerate() {
        let selected = state.selected.as_deref() == Some(&favorite.path) || state.editing == Some(index);
        let opacity = ui.opacity();
        if reorder == Some(index) {
            ui.multiply_opacity(palette.m.dragged_opacity);
        }
        let (response, rect) =
            place_row_sense(ui, palette, row_h, place_icon(favorite.icon), &favorite.name, selected, None, Sense::click_and_drag());
        ui.set_opacity(opacity);
        rows.push(rect);
        dnd::external_region(ui, rect, &favorite.path, true);
        let fav_id = Id::unique((ui.ctx().viewport_id(), ("quack-fav-drop", index)));
        if let Some(carried) = carried.as_ref().filter(|c| dnd::takes(&favorite.path, &c.paths)) {
            let zone = if folder.is_some() { rect.shrink2(vec2(0.0, rect.height() * 0.25)) } else { rect };
            if dnd::drop_hit(ui, zone, pointer) {
                into = true;
                dnd::drop_ring(ui.painter(), palette, rect, 7);
                if released {
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    let target = favorite.path.clone();
                    action = Some(SidebarAction::Drop(dnd::Dropped { paths: carried.paths.clone(), target }));
                } else if dnd::spring_hover(ui, fav_id, true, 0.6) {
                    action = Some(SidebarAction::Open(favorite.path.clone()));
                }
            } else {
                dnd::spring_hover(ui, fav_id, false, 0.6);
            }
        } else {
            dnd::spring_hover(ui, fav_id, false, 0.6);
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            egui::DragAndDrop::set_payload(ui.ctx(), Reorder(index));
        }
        if response.clicked() {
            action = Some(SidebarAction::Open(favorite.path.clone()));
        }
        let at = pos2(ui.max_rect().right() + 6.0, rect.top());
        response.on_hover_text(favorite.path.display().to_string()).context_menu(|ui| {
            if let Some(picked) = menu::favorite_menu(ui, palette) {
                action = Some(SidebarAction::Favorite { index, action: picked, at });
            }
        });
    }

    if into || (reorder.is_none() && folder.is_none()) {
        return action;
    }
    let bottom = rows.last().map_or(label.bottom(), |r| r.bottom());
    let zone = Rect::from_min_max(pos2(label.left(), label.top()), pos2(label.right(), bottom + row_h * 0.5));
    let Some(pointer) = pointer.filter(|p| zone.contains(*p)) else { return action };
    let slot = rows.iter().filter(|r| r.center().y < pointer.y).count();
    if reorder.is_some_and(|from| slot == from || slot == from + 1) {
        return action;
    }
    let y = match rows.get(slot) {
        Some(r) => r.top(),
        None => bottom,
    };
    let line = Rect::from_min_max(pos2(label.left() + 14.0, y - 1.0), pos2(label.right() - 14.0, y + 1.0));
    ui.painter().rect_filled(line, CornerRadius::same(1), palette.text);
    ui.painter().circle_stroke(pos2(line.left(), y), 3.0, egui::Stroke::new(1.5, palette.text));
    if released {
        if let Some(from) = reorder {
            egui::DragAndDrop::clear_payload(ui.ctx());
            action = Some(SidebarAction::MoveFavorite { from, to: slot });
        } else if let Some(path) = folder {
            egui::DragAndDrop::clear_payload(ui.ctx());
            action = Some(SidebarAction::DropFavorite { path, at: slot });
        }
    }
    action
}

/// A section's name; returns the line it sits on, for what goes on its right.
fn section_label(ui: &mut Ui, palette: &Palette, text: &str, top: f32) -> Rect {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), top + 22.0), Sense::hover());
    let line = Rect::from_min_max(pos2(rect.left(), rect.top() + top), rect.max);
    deco::label_in(ui, line.shrink2(vec2(18.0, 0.0)), text, palette.label_font(), palette.text_tertiary);
    line
}

/// The "+" at the right of the Tags label; clicked, it gives the point the
/// new-tag editor hangs from (the button's top, at the sidebar's right edge).
fn add_button(ui: &mut Ui, palette: &Palette, line: Rect, open: bool) -> Option<egui::Pos2> {
    let rect = Rect::from_center_size(pos2(line.right() - 25.0, line.center().y), Vec2::splat(22.0));
    let response = ui.interact(rect, Id::unique("quack-new-tag"), Sense::click()).on_hover_text(tr!("New tag", "Nova tag"));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tr!("New tag", "Nova tag")));
    if response.hovered() || open {
        ui.painter().rect_filled(rect, CornerRadius::same(6), palette.raised);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let color = if response.hovered() || open { palette.text } else { palette.text_tertiary };
    paint(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(14.0)), Icon::Plus, color);
    response.clicked().then(|| pos2(line.right(), rect.top()))
}

/// A place row in its own slot of the footer.
#[allow(clippy::too_many_arguments)]
fn foot_row(
    ui: &mut Ui,
    palette: &Palette,
    rect: Rect,
    icon: Icon,
    label: &str,
    selected: bool,
    count: Option<&str>,
    compact: bool,
) -> bool {
    if !compact {
        let mut slot = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        slot.spacing_mut().item_spacing = Vec2::ZERO;
        return place_row(&mut slot, palette, rect.height(), icon, label, selected, count);
    }
    let response = ui.interact(rect, Id::unique(("quack-foot-row", label)), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let plate_rect = rect.shrink2(vec2(6.0, 0.0));
    plate(ui, palette, plate_rect, label, selected, response.hovered());
    let icon_color = if selected { palette.text } else { palette.text_tertiary };
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(plate_rect.left() + 13.0, plate_rect.center().y), Vec2::splat(14.0)),
        icon,
        icon_color,
    );
    let mut text_rect = Rect::from_min_max(
        pos2(plate_rect.left() + 26.0, plate_rect.top()),
        pos2(plate_rect.right() - 6.0, plate_rect.bottom()),
    );
    if let Some(count) = count {
        let drawn = deco::label_right(ui, text_rect, count, palette.text_font(11.0), palette.text_tertiary);
        text_rect.max.x = (drawn.left() - 4.0).max(text_rect.left() + 1.0);
    }
    let font = if selected { palette.medium_font(12.0) } else { palette.text_font(12.0) };
    deco::label_in(ui, text_rect, label, font, deco::row_text(palette, selected));
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response.clicked()
}

/// The plate behind a sidebar row: selection, or hover.
fn plate(ui: &Ui, palette: &Palette, rect: Rect, key: &str, selected: bool, hovered: bool) {
    let id = egui::Id::unique(("quack-hover-side", ui.ctx().viewport_id(), key));
    let fill = crate::deco::hover_fill(ui, palette, id, hovered && !selected);
    if selected {
        ui.painter().rect_filled(rect, CornerRadius::same(7), palette.selection);
    } else if let Some(fill) = fill {
        ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
    }
}

fn place_row(
    ui: &mut Ui,
    palette: &Palette,
    row_h: f32,
    icon: Icon,
    label: &str,
    selected: bool,
    count: Option<&str>,
) -> bool {
    place_row_sense(ui, palette, row_h, icon, label, selected, count, Sense::click()).0.clicked()
}

#[allow(clippy::too_many_arguments)]
fn place_row_sense(
    ui: &mut Ui,
    palette: &Palette,
    row_h: f32,
    icon: Icon,
    label: &str,
    selected: bool,
    count: Option<&str>,
    sense: Sense,
) -> (egui::Response, Rect) {
    let (full, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), sense);
    let rect = full.shrink2(vec2(10.0, 0.0));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    plate(ui, palette, rect, label, selected, response.hovered());

    let icon_color = if selected { palette.text } else { palette.text_tertiary };
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(15.0)),
        icon,
        icon_color,
    );

    let mut text_rect =
        Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(rect.right() - 8.0, rect.bottom()));
    if let Some(count) = count {
        let drawn = deco::label_right(ui, text_rect, count, palette.text_font(11.5), palette.text_tertiary);
        text_rect.max.x = (drawn.left() - 8.0).max(text_rect.left() + 1.0);
    }
    let font = if selected { palette.medium_font(13.0) } else { palette.text_font(13.0) };
    deco::label_in(ui, text_rect, label, font, deco::row_text(palette, selected));

    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    (response, rect)
}

/// A disk row: a usage ring, the name, and the free space on the right. A
/// removable disk carries a plug; on hover its eject button takes the free
/// space's place. Unmounted disks are dimmed and show an empty ring.
fn disk_row(
    ui: &mut Ui,
    palette: &Palette,
    row_h: f32,
    disk: &DiskView,
    selected: bool,
    current: bool,
    rename: &mut Option<crate::rename::InlineEdit>,
) -> Option<SidebarAction> {
    let (full, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
    if let Some(edit) = rename.as_mut().filter(|e| e.path == disk.path) {
        let rect = full.shrink2(vec2(10.0, 0.0));
        let dim = |c: egui::Color32| if disk.mounted { c } else { c.gamma_multiply(0.62) };
        ring(ui.painter(), pos2(rect.left() + 16.0, rect.center().y), None, dim(palette.separator_strong), palette.text_tertiary);
        let field = Rect::from_min_max(pos2(rect.left() + 30.0, rect.center().y - 12.0), pos2(rect.right() - 4.0, rect.center().y + 12.0));
        crate::rename::field(ui, palette, field, edit, false);
        return None;
    }
    let rect = full.shrink2(vec2(10.0, 0.0));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &disk.label));
    plate(ui, palette, rect, &disk.label, selected, response.hovered());
    let mut drop_action = None;
    let mut hover_drop = false;
    if disk.mounted && !disk.read_only {
        dnd::external_region(ui, rect, &disk.path, true);
        let drop_id = Id::unique((ui.ctx().viewport_id(), ("quack-disk-drop", &disk.path)));
        let carried = dnd::carried(ui.ctx());
        let (pointer, released) = ui.ctx().input(|i| (i.pointer.hover_pos(), i.pointer.primary_released()));
        if let Some(c) = carried.as_ref().filter(|c| dnd::takes(&disk.path, &c.paths)) {
            if dnd::drop_hit(ui, rect, pointer) {
                hover_drop = true;
                if released {
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    drop_action = Some(SidebarAction::Drop(dnd::Dropped { paths: c.paths.clone(), target: disk.path.clone() }));
                } else if dnd::spring_hover(ui, drop_id, true, 0.6) {
                    drop_action = Some(SidebarAction::Open(disk.path.clone()));
                }
            } else {
                dnd::spring_hover(ui, drop_id, false, 0.6);
            }
        } else {
            dnd::spring_hover(ui, drop_id, false, 0.6);
        }
    }
    let dim = |c: egui::Color32| if disk.mounted { c } else { c.gamma_multiply(0.62) };

    let used = disk
        .space
        .filter(|_| disk.mounted)
        .map(|space| (1.0 - space.free as f32 / space.total.max(1) as f32).clamp(0.0, 1.0));
    let full_disk = used.is_some_and(|u| u > 0.9);
    let ring_color = if full_disk || selected { palette.text } else { palette.text_tertiary };
    ring(ui.painter(), pos2(rect.left() + 16.0, rect.center().y), used, dim(palette.separator_strong), ring_color);

    let mut name_rect =
        Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(rect.right() - 8.0, rect.bottom()));
    let mut action = None;

    let ejectable = disk.mounted && disk.ejectable;
    if ejectable && ui.rect_contains_pointer(rect) {
        let eject = Rect::from_center_size(pos2(rect.right() - 13.0, rect.center().y), Vec2::splat(22.0));
        let eject_response = ui.interact(eject, Id::unique(("quack-eject", &disk.path)), Sense::click());
        if eject_response.hovered() {
            ui.painter().rect_filled(eject, CornerRadius::same(6), palette.raised);
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        paint(
            ui.painter(),
            Rect::from_center_size(eject.center(), Vec2::splat(14.0)),
            Icon::Eject,
            if eject_response.hovered() { palette.text } else { palette.text_secondary },
        );
        if eject_response.clicked() {
            action = Some(SidebarAction::Eject(disk.path.clone()));
        }
        name_rect.max.x = eject.left() - 4.0;
    } else if let (Some(space), true) = (disk.space, disk.mounted) {
        let color = if full_disk { palette.text } else { palette.text_tertiary };
        let drawn = deco::label_right(ui, name_rect, &format_size(space.free), palette.text_font(11.5), color);
        name_rect.max.x = drawn.left() - 8.0;
    }

    // The disk holding the open folder reads like a selected row.
    let lit = selected || current;
    let font = if lit { palette.medium_font(13.0) } else { palette.text_font(13.0) };
    let color = dim(deco::row_text(palette, lit));
    if disk.ejectable || disk.locked {
        // The plug (or the lock) follows the name, and the name gives way to it.
        name_rect.max.x -= 18.0;
        let drawn = deco::label_in(ui, name_rect, &disk.label, font, color);
        paint(
            ui.painter(),
            Rect::from_center_size(pos2(drawn.right() + 12.0, rect.center().y), Vec2::splat(12.0)),
            if disk.locked { Icon::Lock } else { Icon::Plug },
            if disk.locked { palette.text_tertiary } else { dim(palette.text_tertiary) },
        );
    } else {
        deco::label_in(ui, name_rect, &disk.label, font, color);
    }

    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let response = response.on_hover_text(disk_tip(disk));
    response.context_menu(|ui| {
        if let Some(picked) = menu::disk_menu(ui, palette, disk) {
            action = Some(SidebarAction::Disk { path: disk.path.clone(), action: picked });
        }
    });
    if response.clicked() && action.is_none() {
        action = Some(if disk.mounted {
            SidebarAction::Open(disk.path.clone())
        } else {
            SidebarAction::Unmounted(disk.path.clone())
        });
    }
    if hover_drop {
        dnd::drop_ring(ui.painter(), palette, rect, 7);
    }
    drop_action.or(action)
}

/// "48 GB livres de 998 GB", or "544 GB livres · 4 TB · NTFS · USB" when the
/// detail already names the size; "Unmounted · …" for an unmounted disk.
fn disk_tip(disk: &DiskView) -> String {
    let head = match (disk.mounted, disk.space) {
        (true, Some(space)) if disk.detail.is_empty() => {
            trf!("{} free of {}", "{} livres de {}", format_size(space.free), format_size(space.total))
        }
        (true, Some(space)) => trf!("{} free", "{} livres", format_size(space.free)),
        (true, None) => disk.label.clone(),
        (false, _) => tr!("Not mounted", "Desmontado").to_owned(),
    };
    if disk.detail.is_empty() { head } else { format!("{head} · {}", disk.detail) }
}

/// The 16 px usage ring: a full track and, when the usage is known, an arc
/// from twelve o'clock clockwise.
fn ring(painter: &egui::Painter, center: egui::Pos2, used: Option<f32>, track: egui::Color32, arc: egui::Color32) {
    const R: f32 = 5.8;
    let stroke = 2.0;
    painter.circle_stroke(center, R, egui::Stroke::new(stroke, track));
    let Some(used) = used.filter(|u| *u > 0.0) else { return };
    let steps = ((used * 48.0).ceil() as usize).max(2);
    let points: Vec<egui::Pos2> = (0..=steps)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * used * i as f32 / steps as f32;
            center + R * vec2(a.cos(), a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(points, egui::Stroke::new(stroke, arc)));
}

fn tag_row(ui: &mut Ui, palette: &Palette, row_h: f32, tag: &TagDef, color: egui::Color32, selected: bool) -> Option<SidebarAction> {
    let (full, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
    let rect = full.shrink2(vec2(10.0, 0.0));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &tag.name));
    plate(ui, palette, rect, &tag.name, selected, response.hovered());
    ui.painter().circle_filled(pos2(rect.left() + 13.0, rect.center().y), 3.5, color);
    let text_rect =
        Rect::from_min_max(pos2(rect.left() + 30.0, rect.top()), pos2(rect.right() - 8.0, rect.bottom()));
    let (font, text) = if selected {
        (palette.medium_font(13.0), palette.text)
    } else {
        (palette.text_font(13.0), palette.text_secondary)
    };
    deco::label_in(ui, text_rect, &tag.name, font, text);
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let carried = dnd::carried(ui.ctx());
    let (pointer, released) = ui.ctx().input(|i| (i.pointer.hover_pos(), i.pointer.primary_released()));
    if let Some(c) = carried.as_ref() {
        if dnd::drop_hit(ui, rect, pointer) {
            dnd::drop_ring(ui.painter(), palette, rect, 7);
            if released {
                egui::DragAndDrop::clear_payload(ui.ctx());
                return Some(SidebarAction::TagDrop { paths: c.paths.clone(), tag_id: tag.id.clone() });
            }
        }
    }
    response.clicked().then(|| SidebarAction::Tag(tag.id.clone()))
}

fn network_row(ui: &mut Ui, palette: &Palette, row_h: f32, place: &qk_core::network::NetPlace, selected: bool) -> Option<SidebarAction> {
    let (full, response) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
    let rect = full.shrink2(vec2(10.0, 0.0));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &place.label));
    plate(ui, palette, rect, &place.label, selected, response.hovered());
    dnd::external_region(ui, rect, &place.path, true);
    let mut drop_action = None;
    let mut hover_drop = false;
    let drop_id = Id::unique((ui.ctx().viewport_id(), ("quack-net-drop", &place.path)));
    let carried = dnd::carried(ui.ctx());
    let (pointer, released) = ui.ctx().input(|i| (i.pointer.hover_pos(), i.pointer.primary_released()));
    if let Some(c) = carried.as_ref().filter(|c| dnd::takes(&place.path, &c.paths)) {
        if dnd::drop_hit(ui, rect, pointer) {
            hover_drop = true;
            if released {
                egui::DragAndDrop::clear_payload(ui.ctx());
                drop_action = Some(SidebarAction::Drop(dnd::Dropped { paths: c.paths.clone(), target: place.path.clone() }));
            } else if dnd::spring_hover(ui, drop_id, true, 0.6) {
                drop_action = Some(SidebarAction::Open(place.path.clone()));
            }
        } else {
            dnd::spring_hover(ui, drop_id, false, 0.6);
        }
    } else {
        dnd::spring_hover(ui, drop_id, false, 0.6);
    }
    paint(ui.painter(), Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(15.0)), Icon::Drive, palette.text_tertiary);
    let eject = Rect::from_center_size(pos2(rect.right() - 13.0, rect.center().y), Vec2::splat(22.0));
    let disconnect = ui.interact(eject, Id::unique(("network-eject", &place.path)), Sense::click()).on_hover_text(tr!("Disconnect", "Desconectar"));
    if disconnect.hovered() { ui.painter().rect_filled(eject, CornerRadius::same(palette.m.item_radius), palette.raised); }
    paint(ui.painter(), eject.shrink(4.0), Icon::Eject, palette.text_secondary);
    let text = Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(eject.left() - 4.0, rect.bottom()));
    deco::label_in(ui, text, &place.label, if selected { palette.medium_font(13.0) } else { palette.text_font(13.0) }, deco::row_text(palette, selected));
    if hover_drop {
        dnd::drop_ring(ui.painter(), palette, rect, 7);
    }
    if drop_action.is_some() { drop_action }
    else if disconnect.clicked() { Some(SidebarAction::Disconnect(place.uri.clone())) }
    else if response.on_hover_text(&place.label).clicked() { Some(SidebarAction::Open(place.path.clone())) }
    else { None }
}
