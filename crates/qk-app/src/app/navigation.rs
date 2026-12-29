use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::ViewportCommand;

use qk_core::group::GroupBy;
use qk_core::config::{PANE_WIDTHS, SIDEBAR_WIDTHS};
use qk_core::{
    Config, Entry, FirstColumn, FolderSize, ListColumn,
    OpRequest, ReadOptions, SortKey, SortOrder, home,
};
use qk_ui::theme::Palette;
use qk_ui::{
    ChromeAction, ChromeState, ColumnsAction, ColumnsOptions, ColumnsState, DiskView, EditOutcome, InlineEdit, PaneTab, PathBox, Section, TabAction, ViewMode, views,
};

use crate::selection::Selection;
use crate::service::StatusTargets;

use super::QuackApp;
use super::state::*;
use super::CONTENT_MIN;
use super::ui::*;

impl QuackApp {
    /// Two folders side by side (F3), each as a list under its trail. A
    /// click or drag in the other pane makes it the active one first; letting
    /// items go on a pane's empty space moves them into its folder.
    pub(super) fn split_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &Palette, options: ColumnsOptions) {
        let active = self.w.active;
        let Some((left_active, mut ratio)) = self.w.tabs[active].split.as_ref().map(|s| (s.left_active, s.ratio)) else { return };
        ratio = if ratio.is_finite() { ratio.clamp(0.25, 0.75) } else { 0.5 };
        self.w.tabs[active].sync_selection();
        let _ = self.w.tabs[active].with_other(|tab| tab.sync_selection());
        let mine_dir = self.w.tabs[active].columns.focus_dir();
        let Some(other_dir) = self.w.tabs[active].split.as_ref().map(|s| s.other.columns.focus_dir()) else { return };
        let (_, mine_sort, mine_order) = self.view_for(&mine_dir);
        let (_, other_sort, other_order) = self.view_for(&other_dir);
        let mine_marked = self.w.tabs[active].marked().into_owned();
        let Some(other_marked) = self.w.tabs[active].split.as_ref().map(|s| {
            marked_in(
                &s.other.selection,
                &other_dir,
                s.other.columns.stack.last().and_then(|c| c.selected),
            )
            .into_owned()
        }) else { return };
        let bytes = self.config.folder_size == FolderSize::Bytes;
        let has_modal = self.w.has_modal();
        let mut acted: Option<(bool, views::ViewAction)> = None;
        let mut dropped = None;
        let mut activate = false;
        let mut visible_dirs = Vec::new();
        let mut ratio_changed = false;
        let mut ratio_done = false;
        let mut active_rect = None;
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(palette.content)).show(ui, |ui| {
            let full = ui.max_rect();
            let mid = (full.left() + full.width() * ratio).round();
            let tab = &self.w.tabs[active];
            let Some(split) = tab.split.as_ref() else { return };
            for left in [true, false] {
                let is_active = left == left_active;
                let rect = if left { full.with_max_x(mid) } else { full.with_min_x(mid) };
                let (entries, marked, dir, cursor, mode, pane_cols, pane_widths, load, sort, order, col) = if is_active {
                    let col = tab.columns.stack.last();
                    let entries: &[Entry] = col.and_then(|c| c.entries()).map_or(&[][..], |v| v.as_slice());
                    let load = col.map(|c| &c.load);
                    let cursor = col.and_then(|c| c.selected);
                    let mode = match tab.pane_view.unwrap_or(ViewMode::List) {
                        ViewMode::Columns => ViewMode::List,
                        other => other,
                    };
                    (entries, &mine_marked, mine_dir.as_path(), cursor, mode, tab.pane_columns.as_deref(), &tab.pane_widths, load, mine_sort, mine_order, col)
                } else {
                    let col = split.other.columns.stack.last();
                    let entries: &[Entry] = col.and_then(|c| c.entries()).map_or(&[][..], |v| v.as_slice());
                    let load = col.map(|c| &c.load);
                    let cursor = col.and_then(|c| c.selected);
                    let mode = match split.other.pane_view.unwrap_or(ViewMode::List) {
                        ViewMode::Columns => ViewMode::List,
                        other => other,
                    };
                    (entries, &other_marked, other_dir.as_path(), cursor, mode, split.other.pane_columns.as_deref(), &split.other.pane_widths, load, other_sort, other_order, col)
                };
                let pane_items = palette.items(f32::from(self.config.item_size.get(view_kind(mode))) / 100.0);
                let mut dim = pane_items;
                dim.text = pane_items.text_secondary;
                let pal = if is_active { &pane_items } else { &dim };
                let pane_options = ColumnsOptions { sort, order, view: mode, group: col.filter(|_| groups(mode)).map(|c| c.grouping.0), ..options };
                if !is_active {
                    ui.painter().rect_filled(rect, 0.0, palette.pane);
                }
                split_trail(ui, palette, egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 40.0)), dir, entries.len(), is_active);
                let body = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.top() + 40.0), rect.max);
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt(("quack-split", left)));
                child.set_clip_rect(body.intersect(ui.clip_rect()));
                qk_ui::dnd::external_region(&child, body, dir, false);
                let action = match load {
                    Some(qk_ui::ColumnLoad::Denied { owner }) => {
                        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
                        views::denied_state(&mut child, pal, body, &name, owner.as_deref())
                            .map(|menu| views::ViewAction::Menu { index: usize::MAX, action: menu })
                    }
                    Some(qk_ui::ColumnLoad::Error(msg)) => {
                        qk_ui::deco::empty_state(&child, body, pal, Some(qk_ui::icons::Icon::Info), tr!("Could not open the folder", "Não foi possível abrir a pasta"), msg.as_str());
                        None
                    }
                    _ => match mode {
                        ViewMode::Icons => views::icons_view(&mut child, pal, entries, marked, pane_options, &mut self.thumbs, if is_active { self.w.rename.as_mut() } else { None }),
                        ViewMode::Gallery => views::gallery_view(&mut child, pal, entries, marked, cursor, pane_options, &mut self.thumbs, &mut self.previews),
                        _ => {
                            let cols = pane_cols.unwrap_or(&self.config.list_columns);
                            let mut look = views::ListLook {
                                columns: cols,
                                dates: self.config.dates,
                                folder_bytes: bytes.then_some(&self.dir_sizes),
                                visible_dirs: Vec::new(),
                                edit: if is_active { self.w.rename.as_mut() } else { None },
                                widths: pane_widths,
                            };
                            let action = views::list_view(&mut child, pal, entries, marked, pane_options, &mut self.thumbs, &mut look);
                            visible_dirs.extend(look.visible_dirs);
                            action
                        }
                    },
                };
                // Items let go on the pane's empty space go into its folder;
                // rows of folders took theirs already.
                let space = ui.interact(rect, egui::Id::unique(("quack-split-space", left)), egui::Sense::hover());
                let takes = |c: &qk_ui::dnd::Carried| {
                    qk_ui::dnd::takes(dir, &c.paths) && c.paths.iter().any(|p| p.parent() != Some(dir))
                };
                if space.dnd_hover_payload::<qk_ui::dnd::Carried>().is_some_and(|c| takes(&c)) {
                    qk_ui::dnd::drop_ring(ui.painter(), palette, rect.shrink(2.0), palette.m.item_radius);
                }
                if let Some(carried) = space.dnd_release_payload::<qk_ui::dnd::Carried>().filter(|c| takes(c)) {
                    dropped = Some(qk_ui::dnd::Dropped { paths: carried.paths.clone(), target: dir.to_path_buf() });
                }
                if !is_active && !egui::Popup::is_any_open(ctx) && !has_modal {
                    let pressed = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| rect.contains(p)));
                    activate |= pressed || action.is_some();
                }
                if let Some(action) = action {
                    acted = Some((is_active, action));
                }
            }
            let handle = egui::Rect::from_min_max(egui::pos2(mid - 4.0, full.top()), egui::pos2(mid + 4.0, full.bottom()));
            let grip = ui.interact(handle, egui::Id::unique("quack-split-grip"), egui::Sense::click_and_drag());
            if grip.hovered() || grip.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if grip.dragged() {
                if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                    ratio = ((pos.x - full.left()) / full.width().max(1.0)).clamp(0.25, 0.75);
                    ratio_changed = true;
                }
            }
            if grip.double_clicked() {
                ratio = 0.5;
                ratio_changed = true;
                ratio_done = true;
            }
            if grip.drag_stopped() {
                ratio_done = true;
            }
            let x = mid - 0.5;
            let sep_color = if grip.hovered() || grip.dragged() { palette.text_tertiary } else { palette.separator };
            ui.painter().line_segment([egui::pos2(x, full.top()), egui::pos2(x, full.bottom())], egui::Stroke::new(palette.hairline(), sep_color));
            active_rect = Some(if left_active { full.with_max_x(mid) } else { full.with_min_x(mid) });
        });
        if let Some(rect) = active_rect {
            self.wheel_zoom(ctx, rect);
        }
        if ratio_changed {
            if let Some(split) = self.w.tabs[active].split.as_mut() {
                split.ratio = ratio;
            }
        }
        if ratio_done {
            self.save_session();
        }
        self.ask_dir_sizes(visible_dirs);
        if let Some(dropped) = dropped {
            self.drop_items(dropped, ctx);
        }
        if let Some((was_active, action)) = acted {
            if let views::ViewAction::Menu { index: usize::MAX, action: menu } = action {
                self.apply_menu(menu, None, ctx);
            } else if was_active {
                let entries = self.w.tabs[active].columns.stack.last().and_then(|c| c.entries().cloned());
                self.apply_view_action(Some(action), entries.as_deref().map_or(&[][..], |v| v.as_slice()), ctx);
                if activate {
                    self.switch_pane();
                }
            } else {
                let entries = self.w.tabs[active].split.as_ref().and_then(|s| s.other.columns.stack.last()).and_then(|c| c.entries().cloned());
                if activate {
                    self.switch_pane();
                }
                self.apply_view_action(Some(action), entries.as_deref().map_or(&[][..], |v| v.as_slice()), ctx);
            }
        } else if activate {
            self.switch_pane();
        }
    }

    /// What a click, drag or menu in the folder's view asks for; `entries`
    /// are the listing it was drawn from.
    pub(super) fn apply_view_action(&mut self, view_action: Option<views::ViewAction>, entries: &[Entry], ctx: &egui::Context) {
        match view_action {
            Some(views::ViewAction::Drop(dropped)) => self.drop_items(dropped, ctx),
            Some(views::ViewAction::Select(index)) => {
                let modifiers = ctx.input(|i| i.modifiers);
                self.click_row(index, modifiers);
            }
            Some(views::ViewAction::Point(index)) => {
                if !self.w.tabs[self.w.active].marked().contains(&index) {
                    self.click_row(index, egui::Modifiers::NONE);
                }
            }
            // The second of two quick Ctrl or Shift clicks marks again; it never opens.
            Some(views::ViewAction::Open(index)) if ctx.input(|i| i.modifiers.ctrl || i.modifiers.shift) => {
                let modifiers = ctx.input(|i| i.modifiers);
                self.click_row(index, modifiers);
            }
            Some(views::ViewAction::Open(index)) => {
                if let Some(entry) = entries.get(index).cloned() {
                    self.open_path(&entry.path, ctx);
                }
            }
            Some(views::ViewAction::Marquee { items, started }) => self.apply_marquee(items, started, ctx),
            Some(views::ViewAction::ResizeColumn { column, width }) => self.resize_list_column(column, width),
            Some(views::ViewAction::OpenInBackground(index)) => {
                if let Some(entry) = entries.get(index).filter(|e| e.is_dir()) {
                    self.open_in_background_tab(entry.path.clone());
                }
            }
            Some(views::ViewAction::Expand(index)) => {
                if let Some(column) = self.w.tabs[self.w.active].columns.stack.last_mut() {
                    column.selected = Some(index);
                }
                self.columns_mut().expand_selection();
            }
            Some(views::ViewAction::Menu { index, action }) => {
                // A menu on a marked item keeps the selection; elsewhere it selects that item.
                if !self.w.tabs[self.w.active].marked().contains(&index) {
                    self.click_row(index, egui::Modifiers::NONE);
                }
                let path = entries.get(index).map(|entry| entry.path.clone());
                self.apply_menu(action, path, ctx);
            }
            Some(views::ViewAction::BackgroundMenu(action)) => self.apply_menu(action, None, ctx),
            Some(views::ViewAction::SortBy(key)) => {
                let (_, sort, order) = self.view_for(&self.focus_dir());
                self.set_sort(key, if sort == key { order.flipped() } else { order });
            }
            None => {}
        }
    }

    // --- state helpers ---------------------------------------------------

    pub(super) fn columns(&self) -> &ColumnsState {
        &self.w.tabs[self.w.active].columns
    }

    pub(super) fn columns_mut(&mut self) -> &mut ColumnsState {
        &mut self.w.tabs[self.w.active].columns
    }

    pub(super) fn focus_path(&self) -> &Path {
        self.columns().focus_path()
    }

    pub(super) fn focus_dir(&self) -> PathBuf {
        self.columns().focus_dir()
    }

    pub(super) fn selection(&self) -> Option<PathBuf> {
        if self.in_recent() {
            return self.recent_entry().map(|e| e.path.clone());
        }
        self.columns().selection()
    }

    /// Every selected file in the focused folder, or in Recents (one or many).
    pub(super) fn selected_paths(&self) -> Vec<PathBuf> {
        if self.in_recent() {
            return self.recent_marked_entries().into_iter().map(|e| e.path.clone()).collect();
        }
        self.w.tabs[self.w.active].marked_entries().into_iter().map(|e| e.path.clone()).collect()
    }

    /// What a menu on `path` acts on: the whole selection when `path` is part
    /// of it, otherwise just `path`.
    pub(super) fn targets(&self, path: Option<&Path>) -> Vec<PathBuf> {
        let selected = self.selected_paths();
        match path {
            Some(path) if selected.iter().any(|p| p == path) => selected,
            Some(path) => vec![path.to_path_buf()],
            None => Vec::new(),
        }
    }

    /// Applies a click on row `index` of the focused folder, with the
    /// keyboard's modifiers: Ctrl toggles, Shift extends, both add a range,
    /// neither selects one.
    pub(super) fn click_row(&mut self, index: usize, modifiers: egui::Modifiers) {
        let tab = &mut self.w.tabs[self.w.active];
        tab.sync_selection();
        let (dir, cursor, _) = tab.focus();
        let dir = dir.to_path_buf();
        let cursor = click(&mut tab.selection, &dir, index, cursor, modifiers);
        tab.set_cursor(cursor);
    }

    /// The sidebar and pane widths on screen: the dragged ones or the
    /// window's, never so wide that the content gets under `CONTENT_MIN`.
    /// The sidebar always leaves room for the least pane, so it never
    /// changes when a pane comes or goes; the pane takes what is left.
    pub(super) fn side_widths(&self, palette: &Palette, screen_w: f32) -> (f32, f32) {
        let (sidebar_most, pane_most) = self.side_room(screen_w);
        let sidebar = self.config.sidebar_w.map_or(palette.m.sidebar_width(screen_w), f32::from);
        let sidebar = sidebar.min(sidebar_most).max(f32::from(*SIDEBAR_WIDTHS.start()));
        let pane = self.config.pane_w.map_or(palette.m.pane_width(screen_w), f32::from);
        let pane = pane.min(pane_most(sidebar)).max(f32::from(*PANE_WIDTHS.start()));
        (sidebar, pane)
    }

    /// The most the sidebar may take, and the most the pane may take beside
    /// a sidebar that wide.
    pub(super) fn side_room(&self, screen_w: f32) -> (f32, impl Fn(f32) -> f32) {
        let room = screen_w - CONTENT_MIN;
        (room - f32::from(*PANE_WIDTHS.start()), move |sidebar: f32| room - sidebar)
    }

    /// The current view's items `steps` tens of percent larger or smaller;
    /// `None` back to standard. Saved at once.
    pub(super) fn zoom_items(&mut self, steps: Option<i32>) {
        let before = self.config.item_size;
        self.config.item_size.step(view_kind(self.w.chrome.view), steps);
        if self.config.item_size != before {
            self.service.save_config(self.config.clone());
        }
    }

    /// Ctrl+wheel over the view: a notch is one step. A touchpad's small
    /// pushes add up to steps.
    pub(super) fn wheel_zoom(&mut self, ctx: &egui::Context, over: egui::Rect) {
        // Quick Look zooms its own picture with the same wheel.
        if self.w.quicklook.is_open() {
            return;
        }
        let (delta, at) = ctx.input(|i| (i.zoom_delta(), i.pointer.hover_pos()));
        if delta == 1.0 || !at.is_some_and(|p| over.contains(p)) {
            return;
        }
        // egui makes one notch (40 points) a factor of e^0.2.
        const NOTCH: f32 = 0.2;
        self.w.zoom_wheel += delta.ln() / NOTCH;
        // The wheel's smoothing may leave a notch a hair short of whole.
        let steps = (self.w.zoom_wheel + 0.1 * self.w.zoom_wheel.signum()).trunc();
        if steps != 0.0 {
            self.w.zoom_wheel -= steps;
            self.zoom_items(Some(steps as i32));
        }
    }

    /// The palette the current view draws its items with.
    pub(super) fn items_palette(&self, palette: &Palette) -> Palette {
        palette.items(f32::from(self.config.item_size.get(view_kind(self.w.chrome.view))) / 100.0)
    }

    /// The handles on the sidebar's right edge and the pane's left edge
    /// (when there is a pane), each inside its own panel. A drag changes the
    /// config at once and saves it when let go; a double click goes back to
    /// the window's width.
    pub(super) fn drag_widths(
        &mut self,
        ui: &egui::Ui,
        (sidebar_x, pane_x): (f32, Option<f32>),
        span: egui::Rangef,
        palette: &Palette,
        screen_w: f32,
    ) {
        use qk_ui::grip::{Side, edge};
        let side = edge(ui, palette, egui::Id::unique("quack-grip-sidebar"), sidebar_x, span, Side::Left);
        let pane = pane_x.map(|x| edge(ui, palette, egui::Id::unique("quack-grip-pane"), x, span, Side::Right));
        let (sidebar_now, _) = self.side_widths(palette, screen_w);
        let (sidebar_most, pane_most) = self.side_room(screen_w);
        let fit = |w: f32, range: std::ops::RangeInclusive<u16>, most: f32| {
            w.min(most).clamp(f32::from(*range.start()), f32::from(*range.end())).round() as u16
        };
        if side.double_clicked() {
            self.config.sidebar_w = None;
            self.service.save_config(self.config.clone());
        } else if let Some(at) = side.interact_pointer_pos().filter(|_| side.dragged()) {
            self.config.sidebar_w = Some(fit(at.x, SIDEBAR_WIDTHS, sidebar_most));
            self.w.save_on_release = true;
        }
        let Some(pane) = pane else { return };
        if pane.double_clicked() {
            self.config.pane_w = None;
            self.service.save_config(self.config.clone());
        } else if let Some(at) = pane.interact_pointer_pos().filter(|_| pane.dragged()) {
            let right = ui.ctx().content_rect().right();
            self.config.pane_w = Some(fit(right - at.x, PANE_WIDTHS, pane_most(sidebar_now)));
            self.w.save_on_release = true;
        }
    }

    /// The selection rectangle's items this frame. Ctrl when it began adds
    /// them to what was selected then.
    pub(super) fn apply_marquee(&mut self, items: BTreeSet<usize>, started: bool, ctx: &egui::Context) {
        if self.in_recent() {
            self.w.recent_sel.follow(&self.recent_file, self.w.recent_cursor);
            if started {
                let ctrl = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
                self.w.marquee_base = if ctrl { self.recent_marked().into_owned() } else { BTreeSet::new() };
                self.w.band_pane = Some(self.w.pane_shown);
            }
            let union = self.w.marquee_base.union(&items).copied().collect();
            self.w.recent_cursor = self.w.recent_sel.set(&self.recent_file, union, self.w.recent_cursor);
            return;
        }
        let tab = &mut self.w.tabs[self.w.active];
        tab.sync_selection();
        if started {
            let ctrl = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
            self.w.marquee_base = if ctrl { tab.marked().into_owned() } else { BTreeSet::new() };
        }
        let dir = tab.columns.focus_path();
        let cursor = tab.columns.stack.last().and_then(|c| c.selected);
        let union = self.w.marquee_base.union(&items).copied().collect();
        let cursor = tab.selection.set(dir, union, cursor);
        tab.set_cursor(cursor);
        if started {
            self.w.band_pane = Some(self.w.pane_shown);
        }
    }

    /// Opens the name of `path` for editing where it is drawn.
    pub(super) fn start_rename(&mut self, path: PathBuf) {
        let entry = self.columns().stack.last().and_then(|c| c.entries()).and_then(|e| e.iter().find(|e| e.path == path));
        let is_dir = entry.is_some_and(|e| e.is_dir());
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.w.rename = Some(InlineEdit::new(path, name, is_dir, false));
    }

    /// Rename several over the selection of the focused folder; false when
    /// fewer than two items are selected, or they are not one folder's.
    pub(super) fn start_rename_many(&mut self) -> bool {
        if self.in_recent() || self.in_results() {
            return false;
        }
        let tab = &self.w.tabs[self.w.active];
        let (_, _, entries) = tab.focus();
        let Some(entries) = entries else { return false };
        let marked = tab.marked();
        if marked.len() < 2 {
            return false;
        }
        let chosen: Vec<&Entry> = marked.iter().filter_map(|&i| entries.get(i)).collect();
        let existing = entries.iter().enumerate().filter(|(i, _)| !marked.contains(i)).map(|(_, e)| e.name.to_os_string()).collect();
        let paths = chosen.iter().map(|e| e.path.clone()).collect();
        let items = chosen.iter().map(|e| (e.name.to_os_string(), e.is_dir())).collect();
        let base = qk_core::batch_rename::base_for(tab.columns.focus_path().file_name().unwrap_or_default());
        self.w.batch_rename = Some(qk_ui::batch_rename::BatchRename::new(paths, items, existing, base));
        true
    }

    /// Creates "new folder" (or "new folder 2"…) in the focused folder; its name
    /// opens for editing when the new listing arrives.
    pub(super) fn create_folder(&mut self) {
        let parent = self.focus_dir();
        self.start_op(OpRequest::CreateDir { parent, name: tr!("new folder", "nova pasta").into() }, false);
    }

    /// Applies the end of an in-place edit: a new name becomes a rename.
    pub(super) fn finish_rename(&mut self) {
        // No view drew the field for a few frames (another folder, a search):
        // the edit is dropped rather than holding the keyboard.
        if let Some(edit) = self.w.rename.as_mut().filter(|e| e.outcome.is_none()) {
            edit.missed += 1;
            if edit.missed > 3 {
                self.w.rename = None;
            }
            return;
        }
        let Some(outcome) = self.w.rename.as_ref().and_then(|e| e.outcome.clone()) else { return };
        let Some(edit) = self.w.rename.take() else { return };
        let EditOutcome::Submit(text) = outcome else { return };
        let Some(parent) = edit.path.parent() else { return };
        if text.is_empty() || text.contains('/') {
            self.notify(tr!("Invalid name", "Nome inválido"));
            return;
        }
        let to = parent.join(&text);
        if to != edit.path {
            self.start_op(OpRequest::Rename { from: edit.path, to }, false);
        }
    }

    pub(super) fn read_options(&self) -> ReadOptions {
        ReadOptions {
            show_hidden: self.columns().show_hidden,
            // Every view shows size and date somewhere (cells, pane, status bar);
            // stat runs in the listing worker, never here.
            with_stat: true,
            sort: self.config.sort,
            order: self.config.sort_order,
            folders_first: self.config.folders_first,
            // Only the list shows them: the other views skip the file reads.
            media: self.config.list_media() && self.w.chrome.view == ViewMode::List,
            group: Default::default(),
        }
    }

    pub(super) fn notify(&mut self, message: impl Into<String>) {
        self.w.message = Some((message.into(), Instant::now()));
    }

    /// The deepest sidebar place that holds `dir`.
    pub(super) fn place_for(&self, dir: &Path) -> Option<PathBuf> {
        // The default places stay roots even when taken out of Favorites.
        let places = self
            .favorites
            .iter()
            .map(|favorite| favorite.path.as_path())
            .chain(self.default_favorites.iter().map(|place| place.path.as_path()));
        let disks = self.disks.iter().map(|disk| disk.path.as_path());
        places
            .chain(disks)
            .chain(self.network_places.iter().map(|place| place.path.as_path()))
            .chain(self.trash.as_deref())
            .filter(|path| dir.starts_with(path))
            .max_by_key(|path| path.components().count())
            .map(Path::to_path_buf)
    }

    /// Highlights the sidebar place that holds the focused folder.
    pub(super) fn sync_sidebar_selection(&mut self) {
        self.w.sidebar.selected = self.place_for(self.focus_path());
        self.w.sidebar.folder = Some(self.focus_path().to_path_buf());
    }

    /// Replaces the columns with the path from its sidebar place down to `dir`.
    /// The first column for a folder: its sidebar place, or as many folders
    /// above it as the screen shows.
    pub(super) fn column_root(&self, dir: &Path) -> Option<PathBuf> {
        match self.config.first_column {
            FirstColumn::Place => self.place_for(dir),
            FirstColumn::FillAbove => {
                // The preview column, when on, takes one of the places.
                let folders = usize::from(self.config.columns_on_screen) - usize::from(self.config.preview_column);
                let above = folders.saturating_sub(1);
                dir.ancestors().take(above + 1).last().map(Path::to_path_buf)
            }
        }
    }

    pub(super) fn open_columns(&mut self, dir: PathBuf) {
        self.w.pending_path = None;
        let root = self.column_root(&dir);
        let show_hidden = self.config.show_hidden;
        let columns = self.columns_mut();
        columns.navigate_from(root.as_deref(), dir);
        columns.show_hidden = show_hidden;
    }

    pub(super) fn status_targets(&self) -> StatusTargets {
        StatusTargets { focus: self.focus_dir() }
    }

    // --- navigation ------------------------------------------------------

    pub(super) fn navigate_to(&mut self, dir: PathBuf, _ctx: &egui::Context) {
        self.w.pane_folder = false;
        self.w.unmounted = None;
        self.check_path(dir, PathIntent::Navigate);
    }

    pub(super) fn check_path(&mut self, path: PathBuf, intent: PathIntent) {
        let tab = &self.w.tabs[self.w.active];
        self.w.pending_path = Some(PendingPath {
            id: self.service.check_path(path.clone()), path, tab: tab.id,
            intent, navigation_id: tab.columns.navigation_id(),
        });
    }

    /// The worker checked the directory; apply the same navigation on arrival.
    pub(super) fn navigate_checked(&mut self, dir: PathBuf) {
        if self.w.recent_home.is_some() { self.clear_results(); }
        self.open_columns(dir.clone());
        self.w.tabs[self.w.active].history.push(dir.clone());
        self.config.last_dirs = vec![dir];
        self.service.save_config(self.config.clone());
        self.save_session();
        self.service.refresh_status(self.status_targets());
        self.sync_sidebar_selection();
    }

    pub(super) fn walk_history(&mut self, back: bool, ctx: &egui::Context) {
        self.w.unmounted = None;
        let target = if back {
            self.w.tabs[self.w.active].history.back()
        } else {
            self.w.tabs[self.w.active].history.forward()
        };
        if let Some(dir) = target {
            self.open_columns(dir.clone());
            self.config.last_dirs = vec![dir];
            self.sync_sidebar_selection();
            let _ = ctx;
        }
    }

    /// Ctrl+Q: the app ends, every window with it.
    pub(super) fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Close);
    }

    pub(super) fn new_tab(&mut self) {
        if self.picker.is_some() {
            return;
        }
        let dir = self.focus_dir();
        self.w.tabs.push(Tab::new(dir.clone(), self.config.show_hidden));
        self.select_tab(self.w.tabs.len() - 1);
        self.open_columns(dir.clone());
        self.save_session();
    }

    /// Settings has one tab: Ctrl+, goes to it, or opens it.
    pub(super) fn open_settings(&mut self) {
        // The picker leaves the config to the main window.
        if self.picker.is_some() {
            return;
        }
        if let Some(index) = self.w.tabs.iter().position(|tab| tab.settings.is_some()) {
            self.select_tab(index);
            return;
        }
        let mut tab = Tab::new(self.focus_dir(), self.config.show_hidden);
        tab.settings = Some(Section::default());
        self.w.tabs.push(tab);
        self.select_tab(self.w.tabs.len() - 1);
    }

    pub(super) fn select_tab(&mut self, index: usize) {
        if index != self.w.active {
            self.w.pending_path = None;
            if self.w.recent_home.is_some() { self.clear_results(); }
            self.w.active = index;
            self.save_session();
        }
    }

    pub(super) fn settings_open(&self) -> bool {
        self.w.tabs[self.w.active].settings.is_some()
    }

    fn remap_tab_indices(&mut self, map: impl Fn(usize) -> usize) {
        self.w.active = map(self.w.active);
        if let Some(place) = self.w.unmounted.as_mut() {
            place.tab = map(place.tab);
        }
        if let Some((tab, _)) = self.w.welcome.as_mut() {
            *tab = map(*tab);
        }
        if let Some((tab, _)) = self.w.recent_home.as_mut() {
            *tab = map(*tab);
        }
        self.w.tag_home.0 = map(self.w.tag_home.0);
    }

    pub(super) fn close_tab(&mut self) {
        self.close_tab_at(self.w.active);
    }

    /// Closes tab `index`. Another tab closed leaves the one on screen in
    /// front; everything that names a tab by its place follows it.
    pub(super) fn close_tab_at(&mut self, index: usize) {
        if self.w.tabs.get(index).is_some_and(|t| t.pinned) {
            self.notify(tr!("Pinned tab: unpin it before closing", "Aba fixada: desafixe antes de fechar"));
            return;
        }
        // The last tab of one window among several: that window closes.
        if self.w.tabs.len() == 1 && !self.windows.is_empty() {
            self.w.closing = true;
            return;
        }
        self.take_tab(index, false);
    }

    /// Tab `index` out of the strip, as closing it does; the last one stays.
    pub(super) fn take_tab(&mut self, index: usize, moving: bool) -> Option<Tab> {
        if index >= self.w.tabs.len() {
            return None;
        }
        if self.w.tabs.len() == 1 {
            self.notify(tr!("Last tab: use Ctrl+Q to close the window", "Última aba: use Ctrl+Q para fechar a janela"));
            return None;
        }
        let closed = self.w.tabs.remove(index);
        if !moving && closed.settings.is_none() {
            let split = closed.split.as_ref().map(|s| qk_core::session::SplitSession {
                other_dir: s.other.columns.focus_dir(),
                right_active: !s.left_active,
                ratio: s.ratio.clamp(0.25, 0.75),
            });
            self.w.closed_tabs.push_back(ClosedTab {
                dir: closed.columns.focus_dir(),
                pinned: false,
                split,
                index,
            });
            while self.w.closed_tabs.len() > 20 {
                self.w.closed_tabs.pop_front();
            }
        }
        // A moved tab keeps its connections: their answers find it in its new window.
        let cancelled: Vec<_> = self.network_pending.iter().filter_map(|(id, (tab, _))| (!moving && *tab == closed.id).then_some(*id)).collect();
        for id in cancelled {
            self.network_pending.remove(&id);
            self.network_uris.remove(&id);
            self.service.network(crate::network::Request::Cancel(id));
            if self.w.network_dialog.as_ref().is_some_and(|d| d.id == Some(id)) { self.w.network_dialog = None; }
        }
        if self.w.pending_path.as_ref().is_some_and(|p| p.tab == closed.id) {
            self.w.pending_path = None;
        }
        // Tabs after the closed one move down a place.
        let moved = |tab: usize| if tab > index { tab - 1 } else { tab };
        self.w.active = if self.w.active == index { index.min(self.w.tabs.len() - 1) } else { moved(self.w.active) };
        match self.w.unmounted.as_mut() {
            Some(place) if place.tab == index => self.w.unmounted = None,
            Some(place) => place.tab = moved(place.tab),
            None => {}
        }
        match self.w.welcome.as_mut() {
            Some((tab, _)) if *tab == index => self.w.welcome = None,
            Some((tab, _)) => *tab = moved(*tab),
            None => {}
        }
        if self.w.tag_filter.is_some() && self.w.tag_home.0 == index {
            self.leave_tag_filter();
        } else {
            self.w.tag_home.0 = moved(self.w.tag_home.0);
        }
        match self.w.recent_home.as_mut() {
            Some((tab, _)) if *tab == index => self.w.recent_home = None,
            Some((tab, _)) => *tab = moved(*tab),
            None => {}
        }
        self.sync_sidebar_selection();
        self.save_session();
        Some(closed)
    }

    pub(super) fn reopen_closed_tab(&mut self) {
        if self.picker.is_some() {
            return;
        }
        let Some(closed) = self.w.closed_tabs.pop_back() else { return };
        let root = self.column_root(&closed.dir);
        let other_root = closed.split.as_ref().and_then(|s| self.column_root(&s.other_dir));
        let start = crate::service::StartupTab {
            dir: closed.dir,
            reveal: Vec::new(),
            notice: None,
            uri: None,
            pinned: closed.pinned,
            split: closed.split,
        };
        let tab = Tab::launched(start, root.as_deref(), other_root.as_deref(), self.config.show_hidden);
        let pinned_count = self.w.tabs.iter().filter(|t| t.pinned).count();
        let insert_at = if tab.pinned {
            closed.index.min(pinned_count)
        } else {
            closed.index.clamp(pinned_count, self.w.tabs.len())
        };
        self.w.tabs.insert(insert_at, tab);
        self.remap_tab_indices(|i| if i >= insert_at { i + 1 } else { i });
        self.w.active = insert_at;
        self.w.pending_path = None;
        if self.w.recent_home.is_some() { self.clear_results(); }
        self.sync_sidebar_selection();
        self.save_session();
    }

    pub(super) fn duplicate_tab(&mut self, index: usize) {
        if self.picker.is_some() || index >= self.w.tabs.len() {
            return;
        }
        let src = &self.w.tabs[index];
        if src.settings.is_some() {
            return;
        }
        let dir = src.columns.focus_dir();
        let split = src.split.as_ref().map(|s| qk_core::session::SplitSession {
            other_dir: s.other.columns.focus_dir(),
            right_active: !s.left_active,
            ratio: s.ratio.clamp(0.25, 0.75),
        });
        let root = self.column_root(&dir);
        let other_root = split.as_ref().and_then(|s| self.column_root(&s.other_dir));
        let start = crate::service::StartupTab {
            dir,
            reveal: Vec::new(),
            notice: None,
            uri: None,
            pinned: false,
            split,
        };
        let tab = Tab::launched(start, root.as_deref(), other_root.as_deref(), self.config.show_hidden);
        let pinned_count = self.w.tabs.iter().filter(|t| t.pinned).count();
        let insert_at = (index + 1).max(pinned_count).min(self.w.tabs.len());
        self.w.tabs.insert(insert_at, tab);
        self.remap_tab_indices(|i| if i >= insert_at { i + 1 } else { i });
        self.select_tab(insert_at);
        self.sync_sidebar_selection();
        self.save_session();
    }

    pub(super) fn toggle_pin_tab(&mut self, index: usize) {
        if self.picker.is_some() || index >= self.w.tabs.len() {
            return;
        }
        if self.w.tabs[index].settings.is_some() {
            return;
        }
        let pinned_now = !self.w.tabs[index].pinned;
        let pinned_count = self.w.tabs.iter().filter(|t| t.pinned).count();
        self.w.tabs[index].pinned = pinned_now;
        let target = if pinned_now {
            pinned_count.min(self.w.tabs.len().saturating_sub(1))
        } else {
            pinned_count.saturating_sub(1).min(self.w.tabs.len().saturating_sub(1))
        };
        self.reorder_tab_unchecked(index, target);
        self.save_session();
    }

    pub(super) fn close_other_tabs(&mut self, keep: usize) {
        if keep >= self.w.tabs.len() {
            return;
        }
        for i in (0..self.w.tabs.len()).rev() {
            if i != keep && !self.w.tabs[i].pinned {
                self.take_tab(i, false);
            }
        }
    }

    pub(super) fn close_tabs_right(&mut self, index: usize) {
        if index >= self.w.tabs.len() {
            return;
        }
        for i in (index + 1..self.w.tabs.len()).rev() {
            if !self.w.tabs[i].pinned {
                self.take_tab(i, false);
            }
        }
    }

    pub(super) fn reorder_tab(&mut self, from: usize, to: usize) {
        if from >= self.w.tabs.len() || to >= self.w.tabs.len() || from == to {
            return;
        }
        if self.w.tabs[from].pinned != self.w.tabs[to].pinned {
            return;
        }
        self.reorder_tab_unchecked(from, to);
        self.save_session();
    }

    fn reorder_tab_unchecked(&mut self, from: usize, to: usize) {
        if from == to || from >= self.w.tabs.len() || to >= self.w.tabs.len() {
            return;
        }
        let tab = self.w.tabs.remove(from);
        self.w.tabs.insert(to, tab);
        self.remap_tab_indices(|i| {
            if i == from {
                to
            } else if from < to && i > from && i <= to {
                i - 1
            } else if to < from && i >= to && i < from {
                i + 1
            } else {
                i
            }
        });
    }

    /// A new tab on `dir` at the end of the strip; the tab on screen stays.
    /// It lists when it comes to the front.
    pub(super) fn open_in_background_tab(&mut self, dir: PathBuf) {
        // The picker keeps its single tab: the folder opens in it.
        if self.picker.is_some() {
            self.check_path(dir, PathIntent::Navigate);
            return;
        }
        let mut tab = Tab::new(dir.clone(), self.config.show_hidden);
        let root = self.column_root(&dir);
        tab.columns.navigate_from(root.as_deref(), dir);
        self.w.tabs.push(tab);
        self.save_session();
    }

    pub(super) fn reload(&mut self) {
        if self.w.recent_home.is_some() { self.refresh_recent(); }
        // Keep last values while the worker validates the refreshed lists.
        self.service.dir_sizes(Vec::new());
        self.sizes_asked.clear();
        for tab in self.w.tabs.iter_mut().chain(self.windows.iter_mut().flat_map(|w| w.tabs.iter_mut())) {
            tab.reload(self.config.show_hidden);
        }
    }

    pub(super) fn open_external(&mut self, request: crate::bus::ExternalRequest) {
        if self.picker.is_some() {
            return;
        }
        let crate::bus::ExternalRequest { targets, properties, token } = request;
        if let (Some(link), Some(token)) = (&self.wayland, token) {
            link.send(crate::wl::WlRequest::Activate { token });
        }
        let starts = crate::service::launch_tabs(targets, self.focus_dir());
        let first = self.w.tabs.len();
        let remotes: Vec<_> = starts.iter().enumerate().filter_map(|(i, tab)| tab.uri.clone().map(|uri| (first + i, uri))).collect();
        let notice = starts.iter().find_map(|tab| tab.notice.clone());
        for start in starts {
            let root = self.column_root(&start.dir);
            let other_root = start.split.as_ref().and_then(|s| self.column_root(&s.other_dir));
            self.w.tabs.push(Tab::launched(start, root.as_deref(), other_root.as_deref(), self.config.show_hidden));
        }
        for (tab, uri) in remotes { self.connect_server(tab, uri); }
        self.select_tab(first);
        self.leave_tag_filter();
        self.clear_results();
        self.w.quicklook.close();
        self.w.chrome.path = None;
        self.w.pane_folder = false;
        self.sync_sidebar_selection();
        self.service.refresh_status(self.status_targets());
        if properties {
            self.w.pane_shown = true;
            self.w.pane_tab = PaneTab::Info;
        }
        if let Some(notice) = notice { self.notify(notice); }
    }

    /// Trades the window being drawn for `self.windows[index]`.
    pub(super) fn swap_window(&mut self, index: usize) {
        std::mem::swap(&mut self.w, &mut self.windows[index]);
    }

    /// Runs `f` with window `index`'s fields in place; `None` is the one drawn.
    pub(super) fn in_window(&mut self, index: Option<usize>, f: impl FnOnce(&mut Self)) {
        if let Some(index) = index {
            self.swap_window(index);
        }
        f(self);
        if let Some(index) = index {
            self.swap_window(index);
        }
    }

    /// The window that holds tab `id`: `Some(None)` for the one drawn,
    /// `Some(Some(i))` for another window, `None` when the tab is gone.
    pub(super) fn window_with_tab(&self, id: u64) -> Option<Option<usize>> {
        if self.w.tabs.iter().any(|tab| tab.id == id) {
            return Some(None);
        }
        self.windows.iter().position(|w| w.tabs.iter().any(|tab| tab.id == id)).map(Some)
    }

    /// The window a Wayland surface belongs to, and its place in `windows`
    /// (`None`: the one drawn). The first window's surface is known; the
    /// others are learned from the pointer. One not learned yet is a window
    /// no one has pointed at: the newest such one, else the first window.
    pub(super) fn window_of_surface(&self, surface: u32) -> (egui::ViewportId, Option<usize>) {
        let root = self.wayland.as_ref().is_some_and(|link| link.root_surface() == surface);
        let known = self.surface_windows.get(&surface).copied().filter(|_| !root);
        let unmapped = || {
            let mapped: Vec<_> = self.surface_windows.values().collect();
            std::iter::once(self.w.viewport)
                .chain(self.windows.iter().map(|w| w.viewport))
                .rfind(|v| *v != egui::ViewportId::ROOT && !mapped.contains(&v))
        };
        let viewport = if root { egui::ViewportId::ROOT } else { known.or_else(unmapped).unwrap_or(egui::ViewportId::ROOT) };
        let index = self.windows.iter().position(|w| w.viewport == viewport);
        // Gone since it was learned: the first window.
        if index.is_none() && self.w.viewport != viewport {
            return (egui::ViewportId::ROOT, self.windows.iter().position(|w| w.viewport == egui::ViewportId::ROOT));
        }
        (viewport, index)
    }

    /// A new window on the folder in focus, or on `tab` taken from this one.
    pub(super) fn new_window(&mut self, tab: Option<Tab>, ctx: &egui::Context) {
        if self.picker.is_some() {
            return;
        }
        let dir = self.focus_dir();
        let moved = tab.is_some();
        let tab = tab.unwrap_or_else(|| Tab::new(dir.clone(), self.config.show_hidden));
        let mut chrome = ChromeState::new(title_for(&dir));
        chrome.view = self.view_for(&dir).0;
        self.next_window += 1;
        let viewport = egui::ViewportId::from_hash_of(("quack-window", self.next_window));
        let size = ctx.input(|i| i.viewport().inner_rect.map_or(egui::vec2(1120.0, 720.0), |r| r.size()));
        self.windows.push(Window::new(viewport, size, vec![tab], chrome, ctx));
        let index = self.windows.len() - 1;
        self.swap_window(index);
        if !moved {
            self.open_columns(dir);
        }
        self.sync_sidebar_selection();
        self.swap_window(index);
        self.save_session();
    }

    /// Tab `index` leaves for a window of its own; the last tab stays.
    pub(super) fn move_tab_to_window(&mut self, index: usize, ctx: &egui::Context) {
        if self.w.tabs.len() < 2 || self.picker.is_some() {
            return;
        }
        if let Some(tab) = self.take_tab(index, true) {
            self.new_window(Some(tab), ctx);
        }
    }

    pub(super) fn set_view(&mut self, view: ViewMode) {
        if self.w.tabs[self.w.active].split.is_some() {
            let pane_mode = match view {
                ViewMode::Columns => ViewMode::List,
                other => other,
            };
            self.w.tabs[self.w.active].pane_view = Some(pane_mode);
            self.w.chrome.view = pane_mode;
            if pane_mode == ViewMode::List && self.config.list_media() {
                let show_hidden = self.config.show_hidden;
                self.w.tabs[self.w.active].reload(show_hidden);
            }
            return;
        }
        if !self.in_results() && !self.settings_open() {
            let dir = self.focus_dir();
            self.config.remember_folder_view(&dir, Some(view_kind(view)), None);
            self.service.save_config(self.config.clone());
            let tab = &mut self.w.tabs[self.w.active];
            tab.columns_opened = (view == ViewMode::Columns).then_some(tab.columns.opened_id());
        }
        if self.w.chrome.view != view {
            self.w.chrome.view = view;
            self.reload();
        }
    }

    /// The folder in focus sorts by `key` and `order` from now on; its view
    /// still follows its own choice. Recents and results keep their order.
    pub(super) fn set_sort(&mut self, key: SortKey, order: SortOrder) {
        if self.in_results() || self.settings_open() {
            return;
        }
        let dir = self.focus_dir();
        self.config.remember_folder_view(&dir, None, Some((key, order)));
        self.service.save_config(self.config.clone());
        self.reload();
    }

    /// The folder in focus gathers its items by `group` from now on.
    pub(super) fn set_group(&mut self, group: GroupBy) {
        if self.shown_group().is_none() {
            return;
        }
        let dir = self.focus_dir();
        self.config.remember_folder_group(&dir, group);
        self.service.save_config(self.config.clone());
    }

    /// How the items on screen are gathered; `None` where nothing is.
    pub(super) fn shown_group(&self) -> Option<GroupBy> {
        let plain = self.in_results() || self.in_recent() || self.in_trash() || self.settings_open();
        self.columns().stack.last().filter(|_| !plain && groups(self.w.chrome.view)).map(|c| c.grouping.0)
    }

    /// The view and sort `dir` shows in: its own choice, its nearest
    /// ancestor's, or the defaults.
    pub(super) fn view_for(&self, dir: &Path) -> (ViewMode, SortKey, SortOrder) {
        folder_view(&self.config, self.debug_view, dir)
    }

    /// A folder just opened (not walked into by the columns, unless another
    /// view shows) takes its own view. Settings changes nothing.
    pub(super) fn apply_folder_view(&mut self) {
        let tab = &self.w.tabs[self.w.active];
        if tab.settings.is_some() {
            return;
        }
        if tab.split.is_some() {
            let pane_mode = match tab.pane_view.unwrap_or(ViewMode::List) {
                ViewMode::Columns => ViewMode::List,
                other => other,
            };
            let key = (tab.id, tab.split.as_ref().is_some_and(|s| !s.left_active), tab.columns.opened_id(), tab.columns.focus_dir());
            self.w.view_key = Some(key);
            if self.w.chrome.view != pane_mode {
                self.w.chrome.view = pane_mode;
                if pane_mode == ViewMode::List && self.config.list_media() {
                    let show_hidden = self.config.show_hidden;
                    self.w.tabs[self.w.active].reload(show_hidden);
                }
            }
            return;
        }
        let key = (tab.id, tab.split.as_ref().is_some_and(|s| !s.left_active), tab.columns.opened_id(), tab.columns.focus_dir());
        let walked = self.w.chrome.view == ViewMode::Columns;
        let same = self.w.view_key.as_ref().is_some_and(|old| old.0 == key.0 && old.1 == key.1 && old.2 == key.2 && (walked || old.3 == key.3));
        let view = effective_tab_view(&self.config, self.debug_view, tab.columns_opened, key.2, &key.3);
        self.w.view_key = Some(key);
        if !same && self.w.chrome.view != view {
            self.w.chrome.view = view;
            // Only the list reads media; folders just opened list after this anyway.
            if view == ViewMode::List && self.config.list_media() {
                let show_hidden = self.config.show_hidden;
                self.w.tabs[self.w.active].reload(show_hidden);
            }
        }
        let active_view = self.w.chrome.view;
        let tab = &mut self.w.tabs[self.w.active];
        tab.columns_opened = (active_view == ViewMode::Columns).then_some(tab.columns.opened_id());
    }

    pub(super) fn apply_chrome(&mut self, ctx: &egui::Context, actions: Vec<ChromeAction>) {
        for action in actions {
            match action {
                ChromeAction::Back => self.walk_history(true, ctx),
                ChromeAction::Forward => self.walk_history(false, ctx),
                ChromeAction::Navigate(dir) => self.navigate_to(dir, ctx),
                ChromeAction::Drop(dropped) => self.drop_items(dropped, ctx),
                ChromeAction::SetView(view) => self.set_view(view),
                ChromeAction::Menu(action) => {
                    let selection = self.selection();
                    self.apply_menu(action, selection, ctx);
                }
                ChromeAction::Path(action) => self.apply_path(action, ctx),
                ChromeAction::EditPath => {
                    let focus = self.focus_path().to_path_buf();
                    self.w.chrome.path = Some(PathBox::new(focus.display().to_string()));
                }
                ChromeAction::TogglePane => self.toggle_pane(),
            }
        }
    }

    pub(super) fn apply_tabs(&mut self, ctx: &egui::Context, actions: Vec<TabAction>) {
        for action in actions {
            match action {
                TabAction::New => self.new_tab(),
                TabAction::Select(index) if index < self.w.tabs.len() => {
                    self.select_tab(index);
                    self.sync_sidebar_selection();
                }
                TabAction::Select(_) => {}
                TabAction::Drop(dropped) => self.drop_items(dropped, ctx),
                TabAction::Close(index) => self.close_tab_at(index),
                TabAction::CloseOthers(index) => self.close_other_tabs(index),
                TabAction::CloseRight(index) => self.close_tabs_right(index),
                TabAction::Duplicate(index) => self.duplicate_tab(index),
                TabAction::TogglePin(index) => self.toggle_pin_tab(index),
                TabAction::ReopenClosed => self.reopen_closed_tab(),
                TabAction::Reorder { from, to } => self.reorder_tab(from, to),
                TabAction::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                TabAction::ToggleMaximize => {
                    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }
                TabAction::CloseWindow => ctx.send_viewport_cmd(ViewportCommand::Close),
                TabAction::NewWindow => self.new_window(None, ctx),
                TabAction::MoveToWindow(index) => self.move_tab_to_window(index, ctx),
            }
        }
    }

    pub(super) fn apply_columns(&mut self, ctx: &egui::Context, actions: Vec<ColumnsAction>) {
        for action in actions {
            match action {
                ColumnsAction::Drop(dropped) => self.drop_items(dropped, ctx),
                ColumnsAction::OpenInBackground(dir) => self.open_in_background_tab(dir),
                ColumnsAction::Marquee { items, started, .. } => self.apply_marquee(items, started, ctx),
                // Alt sets the least width of every column when let go, kept
                // in the config; the dragged widths of this session give way.
                ColumnsAction::ResizeColumn { width, all: true, .. } => {
                    let range = qk_core::config::COLUMN_WIDTHS;
                    self.config.column_min_w = match width {
                        Some(w) => (w.round() as u16).clamp(*range.start(), *range.end()),
                        None => qk_core::config::DEFAULT_COLUMN_MIN_W,
                    };
                    let others = self.windows.iter_mut().flat_map(|w| w.tabs.iter_mut());
                    for column in self.w.tabs.iter_mut().chain(others).flat_map(|tab| tab.all_columns_mut()).flat_map(|c| c.stack.iter_mut()) {
                        column.width = None;
                    }
                    self.service.save_config(self.config.clone());
                }
                ColumnsAction::ResizeColumn { index, width, all: false } => {
                    if let Some(column) = self.columns_mut().stack.get_mut(index) {
                        column.width = width;
                    }
                }
                ColumnsAction::OpenFile(path) => self.open_with_default(&path),
                ColumnsAction::OpenDir(_) => {}
                ColumnsAction::SelectionChanged(_) => {
                    // A plain click selects one item again.
                    let tab = &mut self.w.tabs[self.w.active];
                    let dir = tab.columns.focus_path();
                    let cursor = tab.columns.stack.last().and_then(|c| c.selected);
                    tab.selection.reset(dir, cursor);
                    self.sync_sidebar_selection();
                }
                ColumnsAction::Mark { row, toggle, extend } => {
                    let modifiers = egui::Modifiers { ctrl: toggle, shift: extend, ..Default::default() };
                    self.click_row(row, modifiers);
                }
                ColumnsAction::RowMenu { action, path } => {
                    self.apply_menu(action, Some(path), ctx);
                }
                ColumnsAction::BackgroundMenu(action) => {
                    self.apply_menu(action, None, ctx);
                }
            }
        }
    }

    /// Send the entire visible list, even when its values are already cached.
    pub(super) fn ask_dir_sizes(&mut self, visible: Vec<PathBuf>) {
        self.w.visible_sizes = visible;
    }

    pub(super) fn sync_dir_sizes(&mut self) {
        let wanted = visible_size_requests(std::iter::once(self.w.visible_sizes.as_slice())
            .chain(self.windows.iter().map(|w| w.visible_sizes.as_slice())));
        if wanted != self.sizes_asked {
            self.service.dir_sizes(wanted.clone());
            if let Some(indexer) = &self.indexer {
                *indexer.watched_size_roots.lock().unwrap_or_else(|e| e.into_inner()) = wanted.clone();
            }
            self.sizes_asked = wanted;
        }
    }

    /// A list column's edge dragged, or double clicked back (`None`); saved
    /// once the mouse lets go.
    pub(super) fn resize_list_column(&mut self, column: ListColumn, width: Option<u16>) {
        let range = qk_core::config::LIST_WIDTHS;
        if self.w.tabs[self.w.active].split.is_some() {
            let widths = &mut self.w.tabs[self.w.active].pane_widths;
            match width {
                Some(w) => {
                    widths.insert(column, w.clamp(*range.start(), *range.end()));
                }
                None => {
                    widths.remove(&column);
                }
            }
            return;
        }
        match width {
            Some(w) => {
                self.config.list_widths.insert(column, w.clamp(*range.start(), *range.end()));
            }
            None => {
                self.config.list_widths.remove(&column);
            }
        }
        self.w.save_on_release = true;
    }

}

/// `path` without "." and "..", when it is absolute; no disk is read.
pub(super) fn lexical_absolute(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.is_absolute() {
        return None;
    }
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other),
        }
    }
    Some(clean)
}

/// The selected indices: the set while it still holds `cursor`, else the cursor alone.
pub(super) fn marked_in<'a>(selection: &'a Selection, dir: &Path, cursor: Option<usize>) -> Cow<'a, BTreeSet<usize>> {
    if selection.holds(dir, cursor) {
        Cow::Borrowed(&selection.items)
    } else {
        Cow::Owned(cursor.into_iter().collect())
    }
}

/// A click on item `index` with the keyboard's modifiers: Ctrl toggles,
/// Shift extends, both add a range, neither selects one. Returns the cursor.
pub(super) fn click(selection: &mut Selection, dir: &Path, index: usize, cursor: Option<usize>, modifiers: egui::Modifiers) -> Option<usize> {
    let ctrl = modifiers.command || modifiers.ctrl;
    if ctrl && modifiers.shift {
        selection.add_range(index)
    } else if ctrl {
        selection.toggle(index, cursor)
    } else if modifiers.shift {
        selection.extend_to(index)
    } else {
        selection.reset(dir, Some(index));
        Some(index)
    }
}

/// The folder trail for the toolbar: from the home folder ("Home") when the
/// path is under it, else from the disk that holds it.
pub(super) fn crumbs_for(dir: &Path, disks: &[DiskView], network: &[qk_core::network::NetPlace]) -> Vec<(String, PathBuf)> {
    let home = home();
    let net = network.iter().filter(|p| dir.starts_with(&p.path)).max_by_key(|p| p.path.components().count());
    let (root, root_label) = if let Some(place) = net {
        (place.path.clone(), place.label.clone())
    } else if dir.starts_with(&home) {
        (home.clone(), tr!("Home", "Início").to_string())
    } else {
        disks
            .iter()
            .filter(|disk| dir.starts_with(&disk.path))
            .max_by_key(|disk| disk.path.components().count())
            .map(|disk| (disk.path.clone(), disk.label.clone()))
            .unwrap_or_else(|| (PathBuf::from("/"), "/".to_string()))
    };
    let mut crumbs = vec![(root_label, root.clone())];
    let mut path = root.clone();
    if let Ok(rest) = dir.strip_prefix(&root) {
        for part in rest.components() {
            path.push(part);
            crumbs.push((part.as_os_str().to_string_lossy().into_owned(), path.clone()));
        }
    }
    crumbs
}

/// Only the list and the icons can show their items in groups.
pub(super) fn groups(view: ViewMode) -> bool {
    matches!(view, ViewMode::List | ViewMode::Icons)
}

/// The view and sort `dir` shows in: its own choice, its nearest ancestor's,
/// or the defaults (the test hook's view first).
pub(super) fn folder_view(config: &Config, debug_view: Option<ViewMode>, dir: &Path) -> (ViewMode, SortKey, SortOrder) {
    let (view, sort) = config.folder_view(dir);
    let view = view.map_or_else(|| debug_view.unwrap_or(view_mode(config.default_view)), view_mode);
    let (sort, order) = sort.unwrap_or((config.sort, config.sort_order));
    (view, sort, order)
}

/// Keeps a tab that walked into a subfolder in Columns mode on Columns across
/// tab switches, while opening that subfolder directly uses its own saved view.
pub(super) fn effective_tab_view(
    config: &Config,
    debug_view: Option<ViewMode>,
    columns_opened: Option<u64>,
    opened_id: u64,
    dir: &Path,
) -> ViewMode {
    if columns_opened == Some(opened_id) {
        ViewMode::Columns
    } else {
        folder_view(config, debug_view, dir).0
    }
}

pub(super) fn view_mode(kind: qk_core::ViewKind) -> ViewMode {
    match kind {
        qk_core::ViewKind::Columns => ViewMode::Columns,
        qk_core::ViewKind::List => ViewMode::List,
        qk_core::ViewKind::Icons => ViewMode::Icons,
        qk_core::ViewKind::Gallery => ViewMode::Gallery,
    }
}

pub(super) fn view_kind(view: ViewMode) -> qk_core::ViewKind {
    match view {
        ViewMode::Columns => qk_core::ViewKind::Columns,
        ViewMode::List => qk_core::ViewKind::List,
        ViewMode::Icons => qk_core::ViewKind::Icons,
        ViewMode::Gallery => qk_core::ViewKind::Gallery,
    }
}

pub(super) fn title_for(dir: &Path) -> String {
    if dir == qk_core::places::trash_dir() {
        return tr!("Trash", "Lixeira").to_string();
    }
    match dir.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => dir.display().to_string(),
    }
}

pub(super) fn visible_size_requests<'a>(windows: impl Iterator<Item = &'a [PathBuf]>) -> Vec<PathBuf> {
    let mut wanted = Vec::new();
    for dirs in windows {
        for dir in dirs {
            if !wanted.contains(dir) { wanted.push(dir.clone()); }
        }
    }
    wanted
}

