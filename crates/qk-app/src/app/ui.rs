use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self};
use std::time::{Duration, Instant};

use egui::ViewportCommand;

use qk_core::actions::Action;
use qk_core::{
    Config, Entry, FolderSize, ListColumn,
    OpRequest, SortKey, SortOrder, home,
};
use qk_ui::icons::Icon;
use qk_ui::theme::{self, Look, Palette};
use qk_ui::{
    ColumnsFit, ColumnsOptions, ConflictDialogView, IndexRoot, IndexState,
    Integrity, MenuAction, PaneAction, PaneLook, PaneTab, PathBox, QuickLookAction, SearchAction, Section, SettingsAction,
    SettingsView, SidebarAction, SidebarView, StatusInfo, TabInfo, ViewMode, columns, ops_ui, preview, quicklook, search_results,
    settings, sidebar, status_bar, tabs, top_bar, trash_view, views,
};

use crate::service::{
    OpHandle, TagQuery,
};
use crate::trash_place::Confirm;

use super::QuackApp;
use super::state::*;
use super::{COUNTS_EVERY, HASHES_KEPT};
use super::disks::*;
use super::navigation::*;
use super::search::*;

impl QuackApp {
    /// Draws the other windows, each with the app's fields swapped to its
    /// own, then drops the ones closed. Closing the first window while others
    /// are open hands its place to the next one.
    // shortcut: the window that stays is the first one's, showing the next one's tabs; a real hand-over would need winit's window, not egui's viewports.
    pub(super) fn draw_windows(&mut self, ctx: &egui::Context) {
        if self.quitting {
            self.windows.clear();
            return;
        }
        if self.w.closing && !self.windows.is_empty() {
            let dying_ids: Vec<u64> = self.w.tabs.iter().map(|t| t.id).collect();
            self.cancel_network_for_tabs(&dying_ids);
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.swap_window(0);
            self.w.viewport = egui::ViewportId::ROOT;
            self.w.closing = false;
            self.windows.remove(0);
            self.focused_viewport = egui::ViewportId::ROOT;
            self.w.window_title.clear();
            self.save_session();
            self.service.refresh_status(self.status_targets());
            // The window that leaves had the keyboard; the one that stays takes it.
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        let mut index = 0;
        while index < self.windows.len() {
            self.swap_window(index);
            let builder = egui::ViewportBuilder::default()
                .with_inner_size(self.w.size)
                .with_min_inner_size([720.0, 440.0])
                .with_decorations(false)
                .with_transparent(false)
                .with_title(self.w.window_title.clone())
                .with_app_id("quack");
            ctx.show_viewport_immediate(self.w.viewport, builder, |ui, _| self.frame(ui));
            let closed = std::mem::take(&mut self.w.closing);
            if closed && self.focused_viewport == self.w.viewport {
                self.focused_viewport = egui::ViewportId::ROOT;
            }
            self.swap_window(index);
            if closed {
                let removed = self.windows.remove(index);
                let dying_ids: Vec<u64> = removed.tabs.iter().map(|t| t.id).collect();
                self.cancel_network_for_tabs(&dying_ids);
                self.save_session();
                ctx.request_repaint();
            } else {
                index += 1;
            }
        }
        // A closed window's surface id can come back on a new one: forget it.
        let windows = &self.windows;
        self.surface_windows.retain(|_, viewport| *viewport == egui::ViewportId::ROOT || windows.iter().any(|w| w.viewport == *viewport));
    }

    fn cancel_network_for_tabs(&mut self, tab_ids: &[u64]) {
        let cancelled: Vec<u64> = self
            .network_pending
            .iter()
            .filter_map(|(id, (tab, _))| tab_ids.contains(tab).then_some(*id))
            .collect();
        for id in cancelled {
            self.network_pending.remove(&id);
            self.network_uris.remove(&id);
            self.service.network(crate::network::Request::Cancel(id));
            if self.w.network_dialog.as_ref().is_some_and(|d| d.id == Some(id)) {
                self.w.network_dialog = None;
            }
        }
    }

    pub(super) fn toggle_pane(&mut self) {
        if self.w.pane_shown {
            self.w.pane_hidden = true;
            self.w.pane_folder = false;
        } else {
            self.w.pane_hidden = false;
            if self.columns().selected_entry().is_none() && !self.in_recent() && !self.in_results() {
                self.w.pane_folder = true;
            }
        }
    }

    pub(super) fn open_quicklook(&mut self) {
        if self.in_recent() {
            if self.w.recent_cursor.is_none() {
                self.step_recent(0);
            }
            match self.recent_entry().cloned() {
                Some(entry) => self.w.quicklook.open(entry),
                None => self.notify(tr!("Select an item to preview", "Selecione um item para pré-visualizar")),
            }
            return;
        }
        // With no selection, the first item is previewed instead of doing nothing.
        if self.columns().stack.last().map(|c| c.selected.is_none()).unwrap_or(false) {
            self.columns_mut().move_selection(0);
        }
        let entry = self
            .columns()
            .stack
            .last()
            .and_then(|column| column.selected_entry())
            .cloned();
        match entry {
            Some(entry) => self.w.quicklook.open(entry),
            None => self.notify(tr!("Select an item to preview", "Selecione um item para pré-visualizar")),
        }
    }

    /// The open folder as an entry: from its parent column when it is there,
    /// else built from the path alone.
    pub(super) fn folder_entry(&self) -> Entry {
        let stack = &self.columns().stack;
        let focus = self.focus_dir();
        stack
            .iter()
            .rev()
            .filter_map(|column| column.selected_entry())
            .find(|entry| entry.path == focus)
            .cloned()
            .unwrap_or_else(|| {
                let name = focus.file_name().map(|n| n.to_os_string()).unwrap_or_else(|| focus.clone().into_os_string());
                let mut entry = Entry::new(name, focus.clone(), qk_core::EntryKind::Dir);
                entry.children = self.columns().stack.last().and_then(|c| c.entries()).map(|e| e.len() as u32);
                entry
            })
    }

    /// True when the open folder could not be read for lack of permission.
    pub(super) fn focus_denied(&self) -> bool {
        matches!(self.columns().stack.last().map(|c| &c.load), Some(qk_ui::ColumnLoad::Denied { .. }))
    }

    /// Switches the pane to Info, selecting the first item if needed.
    pub(super) fn show_info(&mut self) {
        if self.in_recent() {
            if self.w.recent_cursor.is_none() && self.step_recent(0) {
                self.w.recent_sel.reset(&self.recent_file, self.w.recent_cursor);
            }
            self.w.pane_tab = PaneTab::Info;
            return;
        }
        if self.columns().selected_entry().is_none() {
            self.columns_mut().move_selection(0);
        }
        self.w.pane_tab = PaneTab::Info;
    }

    pub(super) fn quicklook_step(&mut self, delta: i64) {
        if self.in_results() {
            let count = self.w.search_hits.len();
            if count > 0 {
                let at = self.w.search_selected.unwrap_or(0) as i64;
                let next = (at + delta).clamp(0, count as i64 - 1) as usize;
                self.w.search_selected = Some(next);
                self.w.search_selected_set.clear();
                self.w.search_selected_set.insert(next);
                self.w.search_anchor = Some(next);
                if let Some(hit) = self.w.search_hits.get(next) {
                    self.w.quicklook.open(hit_entry(hit));
                }
            }
            return;
        }
        if self.in_recent() {
            if self.step_recent(delta) {
                self.w.recent_sel.reset(&self.recent_file, self.w.recent_cursor);
                if let Some(entry) = self.recent_entry().cloned() {
                    self.w.quicklook.open(entry);
                }
            }
            return;
        }
        if self.in_trash() {
            if self.w.trash_place.step(delta) {
                self.trash_look();
            }
            return;
        }
        if !self.columns_mut().move_selection(delta) {
            return; // end of the list: keep what is already open
        }
        if let Some(entry) = self.columns().stack.last().and_then(|c| c.selected_entry()).cloned() {
            self.w.quicklook.open(entry);
        }
    }

    /// "System" follows the desktop while the app runs, not only at start.
    pub(super) fn follow_system_theme(&mut self, ctx: &egui::Context) {
        if self.config.theme == qk_core::ThemeChoice::System {
            self.service.follow_system_theme();
        }
        let dark = self.config.is_dark(self.system_dark(ctx));
        if dark != self.config.dark {
            self.config.dark = dark;
            theme::apply(ctx, Look::from_config(&self.config));
        }
    }

    /// Whether the desktop asks for dark, when it says: the portal first.
    pub(super) fn system_dark(&self, ctx: &egui::Context) -> Option<bool> {
        self.portal_dark.or_else(|| Self::window_dark(ctx))
    }

    /// What the window system reports (X11 does; Wayland does not).
    pub(super) fn window_dark(ctx: &egui::Context) -> Option<bool> {
        ctx.system_theme().map(|theme| theme == egui::Theme::Dark)
    }

    pub(super) fn apply_config(&mut self, new: Config, ctx: &egui::Context) {
        let old = std::mem::replace(&mut self.config, new);
        self.config.dark = self.config.is_dark(self.system_dark(ctx));
        if Look::from_config(&old) != Look::from_config(&self.config) {
            theme::apply(ctx, Look::from_config(&self.config));
        }
        if old.language != self.config.language {
            self.language_changed(ctx);
        }
        if old.ui_scale != self.config.ui_scale {
            ctx.set_zoom_factor(f32::from(self.config.ui_scale) / 100.0);
        }
        // Where the columns start changed: every folder tab lays out again.
        let layout = |c: &Config| (c.first_column, c.columns_on_screen, c.preview_column);
        if layout(&old) != layout(&self.config) {
            for index in 0..self.w.tabs.len() {
                if self.w.tabs[index].settings.is_none() {
                    let dir = self.w.tabs[index].columns.focus_dir();
                    let root = self.column_root(&dir);
                    self.w.tabs[index].columns.navigate_from(root.as_deref(), dir);
                }
            }
        }
        // Reconcile coverage changes without rebuilding kept roots.
        let indexed = |c: &Config| (c.index_roots.clone(), c.index_exclude.clone(), c.index_hidden);
        if indexed(&old) != indexed(&self.config) {
            self.restart_index(ctx, false);
        }
        if old.tags != self.config.tags {
            self.tags_changed(ctx);
        }
        if old.actions != self.config.actions {
            qk_ui::menu::set_actions(ctx, &self.config.actions);
        }
        if old.favorites != self.config.favorites {
            self.favorites = qk_core::favorites::resolve(self.config.favorites.as_deref(), &self.default_favorites);
            qk_ui::favorite_set::set(ctx, &self.favorites);
            self.w.fav_editor = None;
            self.w.sidebar.editing = None;
            self.sync_sidebar_selection();
        }
        let listing = |c: &Config| (c.show_hidden, c.sort, c.sort_order, c.folders_first, c.list_media());
        if listing(&old) != listing(&self.config) {
            self.reload();
        }
        // New defaults or choices forgotten: every window shows its folder anew.
        if (old.default_view, old.sort, old.sort_order, &old.folder_views) != (self.config.default_view, self.config.sort, self.config.sort_order, &self.config.folder_views) {
            if old.folder_views != self.config.folder_views {
                self.reload();
            }
            self.w.view_key = None;
            for tab in &mut self.w.tabs {
                tab.columns_opened = None;
                if let Some(split) = tab.split.as_mut() {
                    split.other.columns_opened = None;
                }
            }
            for window in &mut self.windows {
                window.view_key = None;
                for tab in &mut window.tabs {
                    tab.columns_opened = None;
                    if let Some(split) = tab.split.as_mut() {
                        split.other.columns_opened = None;
                    }
                }
            }
        }
        self.service.save_config(self.config.clone());
    }

    /// The screen reads its text on every frame; this redoes what was stored in
    /// the old language: default names, dates, previews and window titles.
    fn language_changed(&mut self, ctx: &egui::Context) {
        let old_tags = qk_core::tags::default_tags();
        qk_core::lang::use_language(self.config.language);
        qk_core::tags::follow_language(&mut self.config.tags, &old_tags);
        for place in &mut self.default_favorites {
            let Some(label) = place.icon.label() else { continue };
            for favorite in self.config.favorites.iter_mut().flatten().filter(|f| f.path == place.path && f.name == place.label) {
                favorite.name = label.into();
            }
            place.label = label.into();
        }
        self.favorites = qk_core::favorites::resolve(self.config.favorites.as_deref(), &self.default_favorites);
        qk_ui::favorite_set::set(ctx, &self.favorites);
        for window in std::iter::once(&mut self.w).chain(&mut self.windows) {
            window.chrome.title = network_title(&window.title_dir, &self.network_places);
        }
        self.previews.clear();
        self.reload();
    }

    /// The Settings tab: sections on the left, the open one on the right.
    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &Palette, screen_w: f32) {
        let status = StatusInfo {
            counted: tr!("Settings", "Configurações").to_string(),
            selected: 0,
            selected_bytes: None,
            space: self.w.space,
            index: self.index_state,
            message: self.w.message.as_ref().map(|(text, _)| text.clone()),
            op: self.status_op(),
            suffix: None,
            release: self.newer_release.clone().filter(|_| self.config.release_notice),
        };
        egui::Panel::bottom("quack-status")
            .exact_size(palette.m.status_h)
            .frame(egui::Frame::NONE.fill(palette.chrome))
            .show(ui, |ui| {
                if status_bar::show(ui, palette, &status) {
                    self.service.open_page(qk_core::release::PAGE);
                }
            });

        let section = self.w.tabs[self.w.active].settings.unwrap_or_default();
        let mut side_action = None;
        let sidebar_w = self.side_widths(palette, screen_w).0;
        egui::Panel::left("quack-sidebar")
            .exact_size(sidebar_w)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(palette.sidebar))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                ui.painter().line_segment(
                    [egui::pos2(rect.right() - 0.5, rect.top()), egui::pos2(rect.right() - 0.5, rect.bottom())],
                    egui::Stroke::new(palette.hairline(), palette.separator),
                );
                side_action = settings::sidebar(ui, palette, section);
            });

        if let Some(counts) = self.searcher.drain_counts() {
            self.root_counts = counts.into_iter().collect();
        }
        // Search and index on screen: counts again when the index changed, at most every second.
        if section == Section::Index && self.counts_stale {
            let wait = self.counts_asked.map_or(Duration::ZERO, |at| COUNTS_EVERY.saturating_sub(at.elapsed()));
            if wait.is_zero() {
                self.searcher.count(self.config.index_roots.clone());
                self.counts_asked = Some(Instant::now());
                self.counts_stale = false;
            } else {
                ctx.request_repaint_after(wait);
            }
        }
        let roots: Vec<IndexRoot> = self
            .config
            .index_roots
            .iter()
            .map(|path| IndexRoot { path: path.clone(), count: self.root_counts.get(path).copied() })
            .collect();
        let suggested_roots: Vec<PathBuf> = self
            .disks
            .iter()
            .filter(|disk| {
                disk.path != Path::new("/")
                    && !self.config.index_roots.iter().any(|r| disk.path.starts_with(r))
            })
            .map(|disk| disk.path.clone())
            .collect();
        // Tags on screen: counted again when the index changed, at most every second.
        if section == Section::Tags && self.tag_counts_stale {
            let wait = self.tag_counts_asked.map_or(Duration::ZERO, |at| COUNTS_EVERY.saturating_sub(at.elapsed()));
            if wait.is_zero() {
                self.searcher.ask_tags(TagQuery::Counts);
                self.tag_counts_asked = Some(Instant::now());
                self.tag_counts_stale = false;
            } else {
                ctx.request_repaint_after(wait);
            }
        }
        let view = SettingsView { section, index: self.index_state, roots: &roots, suggested_roots: &suggested_roots, tag_counts: &self.tag_counts, tagged_files: self.tagged_files };
        let mut edited = self.config.clone();
        let mut page_action = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(palette.content))
            .show(ui, |ui| {
                page_action = settings::show(ui, palette, &view, &mut edited);
            });
        // Add/Ignore folder: the Go to folder field, over the top of the page.
        let mut path_action = None;
        if let Some(path_box) = self.w.chrome.path.as_mut().filter(|_| self.w.adding_index_path.is_some()) {
            let left = sidebar_w + palette.m.settings_pad[1];
            let top = palette.m.tab_strip_h + palette.m.settings_pad[0] * 0.5;
            let trail = egui::Rect::from_min_size(
                egui::pos2(left, top),
                egui::vec2(palette.m.settings_w, palette.m.toolbar_h),
            );
            path_action = qk_ui::path_box::show(ui, palette, trail, path_box);
        }
        self.floating(ctx, palette);

        // Under the confirmation nothing else changes.
        if self.w.confirm_reset {
            if let Some(yes) = ops_ui::confirm_dialog(ctx, palette, tr!("Restore the defaults?", "Restaurar os padrões?"), tr!("Restore", "Restaurar")) {
                self.w.confirm_reset = false;
                if yes {
                    let reset = self.config.reset_preferences();
                    self.apply_config(reset, ctx);
                }
            }
            return;
        }
        // The page's edits land before the question: a colour picked a moment
        // before the bin is kept.
        if edited != self.config {
            self.apply_config(edited.clone(), ctx);
        }
        if let Some(id) = self.w.confirm_tag.clone() {
            let Some(tag) = self.config.tags.iter().find(|tag| tag.id == id).cloned() else {
                self.w.confirm_tag = None;
                return;
            };
            let files = self.tag_counts.get(&tag.bit).copied().unwrap_or(0).max(0) as usize;
            let title = match files {
                0 => trf!("Delete the tag “{}”?", "Apagar a tag “{}”?", tag.name),
                n => trf!("Delete “{}” from {}?", "Apagar “{}” de {}?", tag.name, status_bar::count(n, tr!("file", "arquivo"), tr!("files", "arquivos"))),
            };
            if let Some(yes) = ops_ui::confirm_dialog(ctx, palette, &title, tr!("Delete", "Apagar")) {
                self.w.confirm_tag = None;
                if yes && !self.dropping_tags.iter().any(|(i, _)| *i == id) {
                    self.dropping_tags.push((id, tag.bit));
                    self.searcher.ask_tags(TagQuery::Paths(tag.bit));
                }
            }
            return;
        }
        for action in side_action.into_iter().chain(page_action) {
            match action {
                SettingsAction::Section(section) => self.w.tabs[self.w.active].settings = Some(section),
                SettingsAction::ResetDefaults => self.w.confirm_reset = true,
                SettingsAction::AddIndexRoot => {
                    self.w.adding_index_path = Some(IndexPathTarget::Root);
                    self.w.chrome.path = Some(PathBox::new(qk_ui::preview::home_relative(&home())));
                }
                SettingsAction::AddIndexRootPath(path) => {
                    let mut config = self.config.clone();
                    if !config.index_roots.iter().any(|r| path.starts_with(r)) {
                        config.index_roots.retain(|r| !r.starts_with(&path));
                        config.index_roots.push(path);
                        self.apply_config(config, ctx);
                    }
                }
                SettingsAction::RemoveIndexRoot(path) => {
                    let mut config = self.config.clone();
                    config.index_roots.retain(|root| *root != path);
                    self.apply_config(config, ctx);
                }
                SettingsAction::AddIndexExclude => {
                    self.w.adding_index_path = Some(IndexPathTarget::Exclude);
                    self.w.chrome.path = Some(PathBox::new(String::new()));
                }
                SettingsAction::RemoveIndexExclude(rule) => {
                    let mut config = self.config.clone();
                    config.index_exclude.retain(|item| *item != rule);
                    self.apply_config(config, ctx);
                }
                SettingsAction::ProjectPage => self.service.open_page(qk_core::release::PROJECT),
                SettingsAction::Rebuild => self.restart_index(ctx, true),
                SettingsAction::NewTag => {
                    let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
                    self.open_tag_editor(at, Vec::new());
                }
                SettingsAction::DeleteTag(id) => self.w.confirm_tag = Some(id),
            }
        }
        // After the page's own edits, which were made on the config as it was.
        if let Some(action) = path_action {
            self.apply_path(action, ctx);
        }
    }

    /// One window's frame, with the system clipboard for its text fields:
    /// egui's own clipboard is off (its Wayland device would take every drop
    /// on Hyprland, which offers drops to one device per program).
    pub(super) fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.w.tabs[self.w.active].split.is_some()
            && !self.w.has_modal()
            && self.ops.dialog.is_none()
            && ctx.memory(|m| m.focused().is_none())
        {
            let switches = ctx.input_mut(|i| {
                let mut count = 0usize;
                i.events.retain(|e| match e {
                    egui::Event::Key { key: egui::Key::Tab, pressed, modifiers, .. } if modifiers.is_none() => {
                        if *pressed {
                            count += 1;
                        }
                        false
                    }
                    _ => true,
                });
                count
            });
            self.w.pane_switches += switches;
        }
        self.letters_as_arrows(&ctx);
        if !self.w.clip_primed {
            // Without any text egui-winit swallows Ctrl+V.
            ctx.copy_text(CLIP_PRIME.into());
            self.w.clip_primed = true;
        }
        let focused = ctx.memory(|m| m.focused());
        // Another field has the focus now: it takes nothing.
        let ready = self.w.paste_ready.take().filter(|(id, _)| Some(*id) == focused).map(|(_, text)| text);
        if let Some(field) = focused.filter(|_| ctx.text_edit_focused()) {
            let (mut taken, mut pastes) = (None, 0);
            ctx.input_mut(|i| {
                i.events.retain(|e| match e {
                    egui::Event::Paste(text) => {
                        taken = Some(text.clone());
                        pastes += 1;
                        false
                    }
                    _ => true,
                })
            });
            if let Some(text) = taken {
                match &mut self.w.paste_wait {
                    // A second Ctrl+V before the answer pastes twice with it.
                    Some((asked, _, count)) if *asked == field => *count += pastes,
                    wait => {
                        *wait = Some((field, if text == CLIP_PRIME { String::new() } else { text }, pastes));
                        self.service.clipboard_read_text(self.w.viewport);
                    }
                }
            }
            if let Some(text) = ready {
                ctx.input_mut(|i| i.events.push(egui::Event::Paste(text)));
            }
        }
        self.frame_body(ui);
        let copies: Vec<String> = ctx.output(|o| {
            o.commands
                .iter()
                .filter_map(|c| match c {
                    egui::OutputCommand::CopyText(text) if text != CLIP_PRIME => Some(text.clone()),
                    _ => None,
                })
                .collect()
        });
        if let Some(text) = copies.into_iter().last() {
            self.cut = None;
            self.service.clipboard_write_text(text);
        }
    }

    pub(super) fn frame_body(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.follow_system_theme(&ctx);

        // Test hook: lets the headless harness screenshot the conflict dialog,
        // which otherwise needs a paste from the Wayland clipboard.
        if self.conflict_hook.is_some()
            && self.ops.dialog.is_none()
            && !self.conflict_hook_done
        {
            // Test hook: the selected file "copied" onto an older copy of
            // itself, plus two more behind it. Waits for a selection.
            let entries = self.columns().stack.last().and_then(|c| c.entries().cloned());
            let wanted = self.conflict_hook.as_deref().unwrap_or_default();
            // QUACK_DEBUG_CONFLICT=<name> waits for that file to be selected.
            let named = entries.as_ref().is_some_and(|e| e.iter().any(|e| e.display_name() == wanted));
            let pick = self
                .columns()
                .selected_entry()
                .filter(|e| !e.is_dir() && (!named || e.display_name() == wanted))
                .cloned();
            if let Some(entry) = pick {
                self.conflict_hook_done = true;
                let size = entry.size.unwrap_or(0);
                let week = std::time::Duration::from_secs(7 * 24 * 3600 - 4 * 3600);
                let conflict = |path: PathBuf| qk_core::Conflict {
                    source: path.clone(),
                    target: path,
                    target_is_dir: false,
                    source_is_dir: false,
                    source_size: size,
                    target_size: size * 93 / 100,
                    source_mtime: entry.mtime,
                    target_mtime: entry.mtime.and_then(|t| t.checked_sub(week)),
                };
                let others: Vec<qk_core::Conflict> = entries
                    .iter()
                    .flat_map(|e| e.iter())
                    .filter(|e| !e.is_dir() && e.path != entry.path)
                    .take(2)
                    .map(|e| conflict(e.path.clone()))
                    .collect();
                let mut conflicts = vec![conflict(entry.path.clone())];
                conflicts.extend(others);
                // A paused copy behind the dialog, to a folder that does not
                // exist: answering it touches nothing.
                let sources = conflicts.iter().map(|c| c.source.clone()).collect();
                let request = OpRequest::Copy { sources, dest_dir: PathBuf::from("/run/media/Backup") };
                self.ops.pending = Some((request, false));
                self.ops.dialog = Some(ConflictDialogView::new(conflicts, tr!("Copying", "Copiando")));
            }
        }

        // Test hook: lets the headless harness screenshot the progress strip.
        // Three operations that never reach the worker: a copy under way with
        // its check, and a trash waiting its turn.
        if self.progress_hook && !self.progress_hook_done {
            self.progress_hook_done = true;
            let fake = |id: u64| OpHandle {
                id: u64::MAX - id,
                cancel: Arc::new(AtomicBool::new(false)),
                verify: Arc::new(AtomicBool::new(true)),
            };
            let sources = (0..3).map(|i| self.focus_dir().join(format!("item-{i}"))).collect();
            let request = OpRequest::Copy { sources, dest_dir: PathBuf::from("/run/media/Backup") };
            let mut copy = RunningOp::new(fake(0), &request, true);
            copy.view.queued = false;
            copy.view.fraction = 0.37;
            copy.view.current = tr!("32.4 MB of 87.7 MB · 41 MB/s", "32,4 MB de 87,7 MB · 41 MB/s").to_string();
            copy.view.started = Instant::now() - std::time::Duration::from_secs(4);
            let trash = OpRequest::Trash { paths: vec![self.focus_dir().join("notes.txt")] };
            let mut waiting = RunningOp::new(fake(1), &trash, false);
            waiting.view.current = "notes.txt".to_string();
            self.ops.running = vec![copy, waiting];
        }
        // Test hook: the toast after moving two items to the trash; waits
        // for a selection, so it is still up when the harness looks.
        if self.toast_hook
            && !self.toast_hook_done
            && self.columns().selected_entry().is_some()
        {
            self.toast_hook_done = true;
            self.w.toast = Some(Toast { icon: None, text: tr!("2 items moved to Trash", "2 itens movidos para a Lixeira").into(), undo: true, at: Instant::now() });
        }

        if self.w.save_on_release && !ctx.input(|i| i.pointer.any_down()) {
            self.w.save_on_release = false;
            self.service.save_config(self.config.clone());
        }

        // Before a new listing replaces the one the selection points into.
        let active = self.w.active;
        self.w.tabs[active].remember_selection();
        let (focused, close) = ctx.input(|i| (i.viewport().focused, i.viewport().close_requested()));
        // The window that takes the keyboard asks for its own disk's space.
        if focused == Some(true) && self.focused_viewport != self.w.viewport {
            self.focused_viewport = self.w.viewport;
            self.service.refresh_status(self.status_targets());
        }
        self.w.closing |= close;
        // The pointer here, where the link saw it on a surface: that surface
        // is this window (the same spot in two windows at once is no match).
        if let Some(link) = &self.wayland {
            let (surface, at) = link.hovered();
            let here = ctx.input(|i| i.pointer.has_pointer().then(|| i.pointer.latest_pos()).flatten());
            let zoom = ctx.zoom_factor();
            if surface != 0 && here.is_some_and(|here| (here * zoom - at).length() < 1.0) {
                self.surface_windows.insert(surface, self.w.viewport);
                link.learned(surface);
            }
        }
        // The workers answer the app, not a window: the window with the
        // keyboard takes what they say (it is the one that asked).
        // shortcut: an answer asked for from one window lands in another if the focus moved meanwhile; route by window if that is ever seen.
        let answers = self.focused_viewport == self.w.viewport;
        if answers {
            self.drain_events(&ctx);
        }
        qk_ui::dnd::begin_external_frame(&ctx);
        if answers {
            self.drain_index_events();
        }
        self.handle_keys(&ctx);
        self.update_search(&ctx);
        self.drop_stale_unmounted();
        self.sync_trash();
        self.drain_search(answers);
        self.update_compare(&ctx);
        self.update_dupes(&ctx);
        if answers {
            self.drain_tag_answers(&ctx);
            if let Some(thumbnailer) = &self.thumbnailer {
                for event in thumbnailer.drain() {
                    self.thumbs.fill(event);
                }
            }
        }
        self.dispatch_requests(&ctx);

        // A new scale (Settings, another monitor) rebuilds the style:
        // its hairlines are one physical pixel.
        let ppp = ctx.pixels_per_point();
        if ppp != self.styled_ppp {
            self.styled_ppp = ppp;
            theme::apply(&ctx, Look::from_config(&self.config));
            crate::preview_load::SCREEN_PPP.store(ppp.to_bits(), std::sync::atomic::Ordering::Relaxed);
        }
        let palette = Palette::with(Look::from_config(&self.config)).at_scale(ppp);
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

        self.w.chrome.can_back = self.w.tabs[self.w.active].history.can_back();
        self.w.chrome.can_forward = self.w.tabs[self.w.active].history.can_forward();
        self.w.chrome.maximized = maximized;
        (_, self.w.chrome.sort, self.w.chrome.order) = self.view_for(&self.focus_dir());
        self.w.chrome.group = self.shown_group();

        if let Some((_, at)) = &self.w.message {
            if at.elapsed() >= Duration::from_secs(5) {
                self.w.message = None;
            } else {
                ctx.request_repaint_after(Duration::from_secs(5).saturating_sub(at.elapsed()));
            }
        }

        let screen_w = ctx.content_rect().width();
        let in_trash = self.in_trash();
        let unmounted = self.unmounted_disk().cloned();
        let mounting = unmounted.as_ref().is_some_and(|d| self.disk_busy.contains(&d.path));
        let welcome = self.welcome_shown();
        self.w.chrome.search_hint = match self.index_state {
            IndexState::Building { scanned } => {
                trf!("Index being built · {}", "Índice em construção · {}", status_bar::grouped(scanned))
            }
            _ => tr!("Search all disks", "Buscar em todos os discos").to_string(),
        };
        self.w.chrome.crumbs = match self.tag_name() {
            _ if !self.w.chrome.search.trim().is_empty() => vec![(tr!("Search", "Busca").to_string(), self.focus_dir())],
            _ if self.w.recent_home.is_some() => vec![(tr!("Recents", "Recentes").to_string(), self.focus_dir())],
            _ if in_trash => vec![(tr!("Trash", "Lixeira").to_string(), self.focus_dir())],
            _ if unmounted.is_some() => {
                vec![(unmounted.as_ref().map(|d| d.label.clone()).unwrap_or_default(), self.focus_dir())]
            }
            Some(tag) => vec![(tag, self.focus_dir())],
            None => crumbs_for(self.focus_path(), &self.disks, &self.network_places),
        };
        let (can_paste, paste_count) = match self.wayland.as_ref().map(|w| (w.clipboard_state(), w.clipboard_gen())) {
            Some(((true, true, _), _)) => (self.clipboard_count > 0, self.clipboard_count),
            Some(((true, false, has_files), generation)) => {
                let mine = has_files
                    && self.clipboard_gen.is_some_and(|recorded| generation.wrapping_sub(recorded) <= 1);
                if !has_files || self.clipboard_gen.is_some_and(|recorded| generation.wrapping_sub(recorded) > 1) {
                    self.clipboard_gen = None;
                }
                (has_files, if mine { self.clipboard_count } else { 0 })
            }
            _ => (true, self.clipboard_count),
        };
        if let (Some(cut), Some(link)) = (&mut self.cut, &self.wayland) {
            if !cut.holds(link.clipboard_is_cut(), link.clipboard_gen()) {
                self.cut = None;
            }
        }
        qk_ui::dnd::set_cut(&ctx, self.cut.as_ref().map(|cut| cut.paths.clone()));
        let can_undo = self.undo_count > 0;
        self.w.chrome.has_selection = self.selection().is_some();
        self.w.chrome.can_paste = can_paste;
        self.w.chrome.paste_count = paste_count;
        self.w.chrome.can_undo = can_undo;
        self.w.chrome.can_redo = !self.redo.is_empty();
        self.w.chrome.split = self.w.tabs[self.w.active].split.is_some();
        self.w.chrome.pane_open = !self.w.pane_hidden && self.w.pane_shown;
        self.w.chrome.show_hidden = self.columns().show_hidden;

        let infos: Vec<TabInfo> = if let Some(session) = &self.picker {
            vec![TabInfo { title: session.request.title.clone(), active: true, pinned: false, icon: Icon::File, dir: None }]
        } else { self
            .w.tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| match tab.settings {
                Some(_) => TabInfo { title: tr!("Settings", "Configurações").into(), active: index == self.w.active, pinned: false, icon: Icon::Gear, dir: None },
                None => TabInfo {
                    title: network_title(tab.columns.focus_path(), &self.network_places),
                    active: index == self.w.active,
                    pinned: tab.pinned,
                    icon: Icon::Folder,
                    // The trash takes items only through Move to Trash.
                    dir: Some(tab.columns.focus_path())
                        .filter(|dir| self.trash.as_deref() != Some(*dir))
                        .map(Path::to_path_buf),
                },
            })
            .collect() };
        let mut tab_actions = Vec::new();
        egui::Panel::top("quack-tabs")
            .exact_size(palette.m.tab_strip_h)
            .frame(egui::Frame::NONE.fill(palette.chrome))
            .show(ui, |ui| {
                tab_actions = tabs::show(ui, &palette, &infos, self.picker.is_none(), !self.w.closed_tabs.is_empty());
            });

        // The field for adding a folder to the index belongs to Search and index only.
        if self.w.adding_index_path.is_some() && self.w.tabs[self.w.active].settings != Some(Section::Index) {
            self.w.adding_index_path = None;
            self.w.chrome.path = None;
        }
        if self.settings_open() {
            // What belonged to a folder does not follow onto this page.
            self.w.quicklook.close();
            self.w.rename = None;
            self.w.app_picker = None;
            self.settings_page(ui, &ctx, &palette, screen_w);
            self.window_modals(&ctx, &palette);
            self.phone_dialog(&ctx, &palette);
            self.archive_dialogs(&ctx, &palette);
            self.conflict_dialog(&ctx, &palette);
            self.disk_dialogs(&ctx, &palette);
            self.server_prompt(&ctx, &palette);
            self.tag_editor(&ctx, &palette);
            self.w.fav_editor = None;
            self.w.sidebar.editing = None;
            self.apply_tabs(&ctx, tab_actions);
            self.dispatch_requests(&ctx);
            return;
        }

        let mut chrome_actions = Vec::new();
        egui::Panel::top("quack-chrome")
            .exact_size(palette.m.toolbar_h)
            .frame(egui::Frame::NONE.fill(palette.toolbar))
            .show(ui, |ui| {
                chrome_actions = top_bar(ui, &palette, &mut self.w.chrome);
            });

        if self.picker.is_some() {
            self.picker_bar(ui, &ctx, &palette);
        }
        let searching_now = self.in_results();
        let recent_now = self.in_recent();
        let search_entry = searching_now.then(|| self.w.search_selected.and_then(|i| self.w.search_hits.get(i)).map(hit_entry)).flatten();
        let selected_entry = if recent_now {
            self.recent_entry()
        } else if searching_now {
            search_entry.as_ref()
        } else {
            self.columns().selected_entry()
        };
        let counted = if recent_now {
            status_bar::count(self.w.recent_entries.len(), "item", tr!("items", "itens"))
        } else if searching_now {
            status_bar::count(self.w.search_hits.len(), tr!("result", "resultado"), tr!("results", "resultados"))
        } else if unmounted.is_some() {
            tr!("Disk unmounted", "Disco desmontado").to_string()
        } else if in_trash {
            status_bar::count(self.w.trash_place.rows.len(), "item", tr!("items", "itens"))
        } else if self.focus_denied() {
            tr!("No access", "Sem acesso").to_string()
        } else {
            status_bar::count(self.columns().focus_count(), "item", tr!("items", "itens"))
        };
        let several = if recent_now {
            // By field: the pane below borrows the rest of the app.
            marked_in(&self.w.recent_sel, &self.recent_file, self.w.recent_cursor)
                .iter().filter_map(|&i| self.w.recent_entries.get(i)).collect()
        } else if searching_now || in_trash || unmounted.is_some() {
            Vec::new()
        } else {
            self.w.tabs[self.w.active].marked_entries()
        };
        let (selected, selected_bytes) = if unmounted.is_some() {
            (0, None)
        } else if in_trash {
            let row = self.w.trash_place.selected_item();
            (usize::from(row.is_some()), row.map(|item| item.size))
        } else if several.len() > 1 {
            let bytes = several.iter().filter(|e| !e.is_dir()).filter_map(|e| e.size).sum();
            (several.len(), Some(bytes))
        } else {
            (
                usize::from(selected_entry.is_some()),
                selected_entry.as_ref().filter(|e| !e.is_dir()).and_then(|e| e.size),
            )
        };
        let status = StatusInfo {
            counted,
            selected,
            selected_bytes,
            space: self.w.space,
            index: self.index_state,
            message: self.w.message.as_ref().map(|(text, _)| text.clone()),
            op: self.status_op(),
            suffix: in_trash.then(|| trf!("{} in total", "{} no total", qk_core::format_size(self.w.trash_place.total()))),
            release: self.newer_release.clone().filter(|_| self.config.release_notice),
        };
        if self.picker.is_none() {
            egui::Panel::bottom("quack-status")
                .exact_size(palette.m.status_h)
                .frame(egui::Frame::NONE.fill(palette.chrome))
                .show(ui, |ui| {
                    if status_bar::show(ui, &palette, &status) {
                        self.service.open_page(qk_core::release::PAGE);
                    }
                });
        }

        let mut sidebar_action = None;
        let (sidebar_w, side_pane_w) = self.side_widths(&palette, screen_w);
        let sidebar_panel = egui::Panel::left("quack-sidebar")
            .exact_size(sidebar_w)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(palette.sidebar))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                ui.painter().line_segment(
                    [egui::pos2(rect.right() - 0.5, rect.top()), egui::pos2(rect.right() - 0.5, rect.bottom())],
                    egui::Stroke::new(palette.hairline(), palette.separator),
                );
                let view = SidebarView {
                    favorites: &self.favorites,
                    disks: &self.disks,
                    network: &self.network_places,
                    trash: self.trash.as_deref(),
                    trash_items: self.trash_items,
                };
                // A search belongs to no place: nothing is highlighted meanwhile.
                let place = if searching_now {
                    self.w.sidebar.selected.take()
                } else if let Some(disk) = &unmounted {
                    self.w.sidebar.selected.replace(disk.path.clone())
                } else {
                    None
                };
                sidebar_action = sidebar::show(ui, &palette, &view, &mut self.w.sidebar);
                if searching_now || unmounted.is_some() {
                    self.w.sidebar.selected = place;
                }
            });
        let side_span = sidebar_panel.response.rect.y_range();

        let (_, sort, order) = self.view_for(&self.focus_dir());
        let options = ColumnsOptions {
            sort,
            order,
            group: self.shown_group(),
            view: self.w.chrome.view,
            show_hidden: self.columns().show_hidden,
            can_paste,
            paste_count,
            recent: false,
            can_undo,
            can_redo: !self.redo.is_empty(),
            split: self.w.tabs[self.w.active].split.is_some(),
        };
        let searching = self.in_results();
        let area = self.main_area();
        // Two panes, a comparison or duplicates take the whole width.
        let dual = matches!(area, MainArea::Split | MainArea::Compare | MainArea::Dupes);

        // The pane: what is selected, previewed or described.
        let mut pane_action = None;
        let selected_listing = self.columns().stack.last().and_then(|c| c.entries().cloned());
        let selected_index = self.columns().stack.last().and_then(|c| c.selected);
        let listed_entry = selected_listing.as_ref().and_then(|entries| selected_index.and_then(|i| entries.get(i)));
        let owned_entry = if self.in_recent() {
            self.recent_entry().cloned()
        } else if searching {
            self.w.search_selected.and_then(|i| self.w.search_hits.get(i)).map(hit_entry)
        } else if listed_entry.is_none() && (self.w.pane_folder || self.config.pane_pinned) {
            // Fixed, the pane describes the open folder while nothing is selected.
            Some(self.folder_entry())
        } else {
            None
        };
        let selected_entry = if searching {
            owned_entry.as_ref()
        } else if let Some(entry) = listed_entry {
            self.w.pane_folder = false;
            Some(entry)
        } else {
            owned_entry.as_ref()
        };
        let gallery = (!searching || self.in_recent()) && self.w.chrome.view == ViewMode::Gallery;
        let mut fit = ColumnsFit {
            most: usize::from(self.config.columns_on_screen),
            least_w: f32::from(self.config.column_min_w),
        };
        // Preview in its own column: the pane becomes the last of the columns on screen,
        // as wide as the others.
        let preview_column =
            self.config.preview_column && !searching && !in_trash && self.w.chrome.view == ViewMode::Columns;
        let (pane_w, pane_fill) = if preview_column {
            let content_w = screen_w - sidebar_w;
            let count = fit.count(content_w).max(2);
            fit.most -= 1;
            (content_w / count as f32, palette.content)
        } else {
            (side_pane_w, palette.pane)
        };
        // Only a listed item carries its tags; a search hit or the open folder
        // would show every tag off.
        let tags_known = !searching && self.columns().selected_entry().is_some();
        // While the selection rectangle is drawn the pane stays as it was
        // when it began: the items never move under the mouse.
        let band_held = self.w.band_pane.filter(|_| ctx.input(|i| i.pointer.primary_down()));
        if band_held.is_none() {
            self.w.band_pane = None;
        }
        self.w.pane_shown = true;
        if self.w.pane_hidden || band_held == Some(false) {
            self.w.pane_shown = false;
        } else if unmounted.is_some() || welcome || dual {
            // Nothing to describe: the disk is not there to read, or the
            // welcome (or two panes) takes the whole content.
            self.w.pane_shown = false;
        } else if in_trash {
            self.w.pane_shown = self.w.trash_place.selected_row().is_some();
            if let Some(row) = self.w.trash_place.selected_row() {
                egui::Panel::right("quack-pane")
                    .exact_size(side_pane_w)
                    .resizable(false)
                    .frame(egui::Frame::NONE.fill(palette.pane))
                    .show(ui, |ui| {
                        pane_action = preview::show_trashed(
                            ui,
                            &palette,
                            &row.entry,
                            &mut self.previews,
                            &row.from,
                            &row.deleted,
                            &row.size,
                        );
                    });
            }
        } else if several.len() > 1 {
            egui::Panel::right("quack-pane")
                .exact_size(pane_w)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(pane_fill))
                .show(ui, |ui| {
                    pane_action = preview::show_multi(ui, &palette, &several, &mut self.thumbs);
                });
        } else if let Some(entry) = &selected_entry {
            egui::Panel::right("quack-pane")
                .exact_size(pane_w)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(pane_fill))
                .show(ui, |ui| {
                    let integrity = match self.hashes.get(&(entry.path.clone(), entry.mtime)) {
                        None => Integrity::NotAsked,
                        Some(HashState::Computing) => Integrity::Computing,
                        Some(HashState::Done { blake3, sha256 }) => Integrity::Done { blake3, sha256 },
                        Some(HashState::Failed(error)) => Integrity::Failed(error),
                    };
                    let look = PaneLook {
                        without_art: gallery,
                        edit: if gallery && !self.in_recent() { self.w.rename.as_mut() } else { None },
                        integrity,
                        tags_known,
                        pinned: self.config.pane_pinned,
                        art_h: self.config.pane_art_h.map_or(0.0, f32::from),
                    };
                    pane_action = preview::show(ui, &palette, entry, &mut self.previews, &mut self.thumbs, self.w.pane_tab, look);
                });
        } else if (preview_column || band_held == Some(true)) && !welcome && unmounted.is_none() {
            // Nothing selected: the preview column stays, empty, so the others keep their width.
            egui::Panel::right("quack-pane")
                .exact_size(pane_w)
                .resizable(false)
                .frame(egui::Frame::NONE.fill(pane_fill))
                .show(ui, |_| {});
        } else {
            self.w.pane_shown = false;
        }

        let mut column_actions = Vec::new();
        let mut search_action = None;
        let mut trash_action = None;
        let mut mount_clicked = false;
        let mut visible_dirs = Vec::new();

        match area {
            MainArea::Unmounted => {
                // The area was read from this state this frame; gone meanwhile, nothing is drawn.
                if let Some(disk) = &unmounted {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette.content))
                        .show(ui, |ui| {
                            let rect = ui.max_rect();
                            mount_clicked = views::unmounted_state(
                                ui,
                                &palette,
                                rect,
                                &disk.label,
                                &disk.detail,
                                disk.fstype.is_some(),
                                mounting,
                            );
                        });
                }
            }
            MainArea::Trash => {
                let summary = self.w.trash_place.summary();
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(palette.content))
                    .show(ui, |ui| {
                        trash_action = trash_view::show(
                            ui,
                            &palette,
                            &self.w.trash_place.rows,
                            summary.as_deref(),
                            self.w.trash_place.selected,
                            std::mem::take(&mut self.w.trash_place.scroll_pending),
                            &mut self.thumbs,
                        );
                    });
            }
            MainArea::Welcome => {
                let scanned = match self.index_state {
                    IndexState::Building { scanned } => scanned,
                    _ => 0,
                };
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(palette.content))
                    .show(ui, |ui| {
                        let rect = ui.max_rect();
                        views::welcome(ui, &palette, rect, scanned);
                    });
            }
            MainArea::Recent => self.recent_content(ui, &ctx, &palette, options),
            MainArea::Search => {
                let query = self.w.chrome.search.trim().to_string();
                let indexed = match self.index_state {
                    IndexState::Ready { total } => Some(total),
                    IndexState::Building { scanned } => Some(scanned),
                    _ => None,
                };
                let folder_name = network_title(self.focus_path(), &self.network_places);
                let tag_name = self.tag_name();
                let view = search_results::SearchView {
                    query: &query,
                    tag: tag_name.as_deref().filter(|_| query.is_empty()),
                    capped: self.w.search_capped,
                    hits: &self.w.search_hits,
                    selected: self.w.search_selected,
                    selected_set: &self.w.search_selected_set,
                    indexed,
                    disks: self.disks.iter().filter(|d| d.mounted).count().max(1),
                    elapsed_ms: self.w.search_ms,
                    by_date: self.w.search_by_date,
                    folder: (!query.is_empty())
                        .then_some((folder_name.as_str(), self.w.search_here)),
                    content: self.content_mode(),
                    regex: self.w.search_regex,
                    case_sensitive: self.w.search_case,
                    missing_rg: self.w.search_missing_rg,
                    saved_searches: &self.config.saved_searches,
                    snippets: &self.w.search_snippets,
                    running: self.w.search_running,
                    chips: self.w.search_chips,
                };
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(palette.content))
                    .show(ui, |ui| {
                        search_action = search_results::show(ui, &palette, &view);
                    });
            }
            MainArea::Dupes => {
                // The area was read from this state this frame; gone meanwhile, nothing is drawn.
                if let Some(dupes) = &self.w.dupes {
                    let place = dupes.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let view = qk_ui::dupes_view::DupesView {
                        place: &place,
                        groups: dupes.groups.as_deref(),
                        marked: &dupes.marked,
                        seen: dupes.seen.load(Ordering::Relaxed),
                        read: dupes.read.load(Ordering::Relaxed),
                    };
                    let mut action = None;
                    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(palette.content)).show(ui, |ui| {
                        action = qk_ui::dupes_view::show(ui, &palette, &view);
                    });
                    match action {
                        Some(qk_ui::dupes_view::DupesAction::Toggle(path)) => {
                            if let Some(dupes) = self.w.dupes.as_mut() {
                                // Marking the last unmarked copy of a group is refused: one always stays.
                                let last = dupes.groups.iter().flatten().find(|g| g.files.iter().any(|f| f.0 == path)).is_some_and(|g| {
                                    g.files.iter().all(|f| f.0 == path || dupes.marked.contains(&f.0))
                                });
                                if !dupes.marked.remove(&path) && !last {
                                    dupes.marked.insert(path);
                                }
                            }
                        }
                        Some(qk_ui::dupes_view::DupesAction::KeepOldest) => {
                            if let Some(dupes) = self.w.dupes.as_mut() {
                                dupes.marked.clear();
                                for group in dupes.groups.iter().flatten() {
                                    let keep = group
                                        .files
                                        .iter()
                                        .enumerate()
                                        .min_by_key(|(_, (_, m))| *m)
                                        .map(|(i, _)| i)
                                        .unwrap_or(0);
                                    for (i, (p, _)) in group.files.iter().enumerate() {
                                        if i != keep {
                                            dupes.marked.insert(p.clone());
                                        }
                                    }
                                }
                            }
                        }
                        Some(qk_ui::dupes_view::DupesAction::KeepNewest) => {
                            if let Some(dupes) = self.w.dupes.as_mut() {
                                dupes.marked.clear();
                                for group in dupes.groups.iter().flatten() {
                                    let keep = group
                                        .files
                                        .iter()
                                        .enumerate()
                                        .max_by_key(|(_, (_, m))| *m)
                                        .map(|(i, _)| i)
                                        .unwrap_or(0);
                                    for (i, (p, _)) in group.files.iter().enumerate() {
                                        if i != keep {
                                            dupes.marked.insert(p.clone());
                                        }
                                    }
                                }
                            }
                        }
                        Some(qk_ui::dupes_view::DupesAction::Trash)
                            if self.w.dupes.as_ref().is_some_and(|d| !d.marked.is_empty()) =>
                        {
                            self.w.confirm_dupes_trash = true;
                        }
                        Some(qk_ui::dupes_view::DupesAction::Trash) | None => {}
                    }
                }
            }
            MainArea::Compare => {
                // The area was read from this state this frame; gone meanwhile, nothing is drawn.
                if let Some(compare) = &self.w.compare {
                    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let place = |p: &Path| p.parent().map(qk_ui::preview::home_relative).unwrap_or_default();
                    let (ln, lp, rn, rp) = (name(&compare.left), place(&compare.left), name(&compare.right), place(&compare.right));
                    let view = qk_ui::compare_view::CompareView {
                        left: (&ln, &lp),
                        right: (&rn, &rp),
                        rows: compare.rows.as_deref(),
                        all: compare.all,
                    };
                    let mut action = None;
                    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(palette.content)).show(ui, |ui| {
                        action = qk_ui::compare_view::show(ui, &palette, &view);
                    });
                    match action {
                        Some(qk_ui::compare_view::CompareAction::ShowAll(all)) => {
                            if let Some(compare) = self.w.compare.as_mut() {
                                compare.all = all;
                            }
                        }
                        Some(qk_ui::compare_view::CompareAction::Copy { to_right }) => self.compare_copy(to_right),
                        None => {}
                    }
                }
            }
            MainArea::Split => self.split_view(ui, &ctx, &palette, options),
            MainArea::Folder => {
                let active = self.w.active;
                let view = self.w.chrome.view;
                let items = self.items_palette(&palette);
                if view == ViewMode::Columns {
                    let central = egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette.content))
                        .show(ui, |ui| {
                            let tab = &mut self.w.tabs[active];
                            tab.sync_selection();
                            column_actions = columns::show(
                                ui,
                                &items,
                                &mut tab.columns,
                                &tab.selection.items,
                                options,
                                fit,
                                self.w.rename.as_mut(),
                            );
                        });
                    self.wheel_zoom(&ctx, central.response.rect);
                } else {
                    let entries = self.w.tabs[active]
                        .columns
                        .stack
                        .last()
                        .and_then(|column| column.entries().cloned())
                        .unwrap_or_default();
                    let denied = match self.w.tabs[active].columns.stack.last().map(|c| &c.load) {
                        Some(qk_ui::ColumnLoad::Denied { owner }) => Some(owner.clone()),
                        _ => None,
                    };
                    let mut view_action = None;
                    let mut denied_action = None;
                    let marked = self.w.tabs[active].marked();
                    let cursor = self.w.tabs[active].columns.stack.last().and_then(|c| c.selected);
                    let focus = self.focus_dir();
                    let central = egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette.content))
                        .show(ui, |ui| {
                            qk_ui::dnd::external_region(ui, ui.max_rect(), &focus, false);
                            if let Some(owner) = &denied {
                                let name = focus.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                let rect = ui.max_rect();
                                denied_action = views::denied_state(ui, &palette, rect, &name, owner.as_deref());
                                return;
                            }
                            view_action = match view {
                                ViewMode::Icons => views::icons_view(ui, &items, &entries, &marked, options, &mut self.thumbs, self.w.rename.as_mut()),
                                ViewMode::Gallery => views::gallery_view(ui, &items, &entries, &marked, cursor, options, &mut self.thumbs, &mut self.previews),
                                _ => {
                                    let bytes = self.config.folder_size == FolderSize::Bytes;
                                    let mut look = views::ListLook {
                                        columns: &self.config.list_columns,
                                        dates: self.config.dates,
                                        folder_bytes: bytes.then_some(&self.dir_sizes),
                                        visible_dirs: Vec::new(),
                                        edit: self.w.rename.as_mut(),
                                        widths: &self.config.list_widths,
                                    };
                                    let action = views::list_view(
                                        ui,
                                        &items,
                                        &entries,
                                        &marked,
                                        options,
                                        &mut self.thumbs,
                                        &mut look,
                                    );
                                    if bytes {
                                        visible_dirs = look.visible_dirs;
                                    }
                                    action
                                }
                            };
                        });
                    if denied.is_none() {
                        self.wheel_zoom(&ctx, central.response.rect);
                    }
                    if let Some(action) = denied_action {
                        self.apply_menu(action, None, &ctx);
                    }
                    self.apply_view_action(view_action, &entries, &ctx);
                }
            }
        }

        if !matches!(area, MainArea::Split) { self.ask_dir_sizes(visible_dirs); }

        // The sidebar's and the pane's edges, made after everything they lie
        // over. The pane in the columns' place keeps the columns' width.
        let screen = ctx.content_rect();
        let pane_edge = (self.w.pane_shown && !preview_column).then(|| screen.right() - side_pane_w);
        self.drag_widths(ui, (screen.left() + sidebar_w, pane_edge), side_span, &palette, screen_w);

        self.floating(&ctx, &palette);

        self.finish_rename();

        let hit = self.w.search_selected.filter(|_| searching);
        // Under the confirmation nothing else may change what it acts on.
        if self.w.trash_place.confirm.is_some() || self.w.confirm_delete.is_some() || self.w.group.is_some() || self.w.pages.is_some() {
            pane_action = None;
            trash_action = None;
        }
        if in_trash {
            match pane_action.take() {
                Some(PaneAction::QuickLook) => self.trash_look(),
                Some(PaneAction::Restore) => self.restore_trashed(),
                Some(PaneAction::Purge) => self.ask_purge(),
                _ => {}
            }
        }
        match pane_action {
            Some(PaneAction::SetTab(tab)) => self.w.pane_tab = tab,
            Some(PaneAction::TogglePin) => {
                self.config.pane_pinned = !self.config.pane_pinned;
                self.service.save_config(self.config.clone());
            }
            Some(PaneAction::ArtHeight(h)) => {
                let (least, most) = (*qk_core::config::PANE_ART_HEIGHTS.start(), *qk_core::config::PANE_ART_HEIGHTS.end());
                self.config.pane_art_h = Some((h.round() as u16).clamp(least, most));
                self.w.save_on_release = true;
            }
            Some(PaneAction::ArtHeightDone) => {}
            Some(PaneAction::ArtHeightReset) => {
                self.config.pane_art_h = None;
                self.service.save_config(self.config.clone());
            }
            Some(PaneAction::Open) if hit.is_some() => self.open_search_hit(hit.unwrap_or(0), &ctx),
            Some(PaneAction::QuickLook) if hit.is_some() => {
                if let Some(entry) = hit.and_then(|i| self.w.search_hits.get(i)).map(hit_entry) {
                    self.w.quicklook.open(entry);
                }
            }
            Some(PaneAction::Rename) if hit.is_some() => {}
            Some(PaneAction::Open) => self.apply_menu(MenuAction::Open, self.selection(), &ctx),
            Some(PaneAction::OpenWith(app)) => {
                let path = hit.and_then(|i| self.w.search_hits.get(i)).map(|h| h.path.clone()).or_else(|| self.selection());
                self.apply_menu(MenuAction::OpenWith(app), path, &ctx);
            }
            Some(PaneAction::OpenWithOther) => {
                let path = hit.and_then(|i| self.w.search_hits.get(i)).map(|h| h.path.clone()).or_else(|| self.selection());
                self.apply_menu(MenuAction::OpenWithOther, path, &ctx);
            }
            Some(PaneAction::QuickLook) => self.open_quicklook(),
            Some(PaneAction::Rename) => self.apply_menu(MenuAction::Rename, self.selection(), &ctx),
            Some(PaneAction::Copy | PaneAction::Tag(_) | PaneAction::NewTag | PaneAction::Trash) if hit.is_some() => {}
            Some(PaneAction::Copy) => self.copy_selection(false),
            Some(PaneAction::Tag(id)) => {
                let paths = self.selected_paths();
                if !paths.is_empty() {
                    self.service.add_tag(paths, id);
                }
            }
            Some(PaneAction::NewTag) => {
                let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
                self.open_tag_editor(at, self.selected_paths());
            }
            Some(PaneAction::Trash) => self.apply_menu(MenuAction::MoveToTrash, self.selection(), &ctx),
            Some(PaneAction::SetAccess(class, access)) => {
                // The worker works the bits out from the disk when it runs.
                if let Some(entry) = &selected_entry {
                    self.start_op(OpRequest::SetAccess { path: entry.path.clone(), class, access }, false);
                }
            }
            Some(PaneAction::ToggleExec) => {
                if let Some(entry) = &selected_entry {
                    self.start_op(OpRequest::ToggleExec { path: entry.path.clone() }, false);
                }
            }
            Some(PaneAction::ApplyAccessRecursive(mode)) => {
                if let Some(entry) = &selected_entry {
                    self.w.confirm_perms_recursive = Some((entry.path.clone(), mode));
                }
            }
            Some(PaneAction::EditSymlink) => {
                if let Some(entry) = &selected_entry {
                    let initial = entry.link_target.as_ref().map(|t| t.to_string_lossy().into_owned()).unwrap_or_default();
                    self.w.symlink_edit = Some((entry.path.clone(), initial, true));
                }
            }
            Some(PaneAction::CopySymlinkTarget) => {
                if let Some(target) = selected_entry.as_ref().and_then(|e| e.link_target.as_ref()) {
                    ctx.copy_text(target.to_string_lossy().into_owned());
                    self.notify(tr!("Link target copied", "Destino do link copiado"));
                }
            }
            Some(PaneAction::RemoveSymlink) => {
                if let Some(entry) = &selected_entry {
                    self.start_op(OpRequest::Trash { paths: vec![entry.path.clone()] }, false);
                }
            }
            Some(PaneAction::ComputeHash) => {
                if let Some(entry) = &selected_entry {
                    // Older versions of the file are forgotten; past a few dozen
                    // files only the ones still being read are kept.
                    self.hashes.retain(|key, _| key.0 != entry.path);
                    if self.hashes.len() >= HASHES_KEPT {
                        self.hashes.retain(|_, state| matches!(state, HashState::Computing));
                    }
                    self.hashes.insert((entry.path.clone(), entry.mtime), HashState::Computing);
                    self.service.hash(entry.path.clone(), entry.mtime);
                }
            }
            Some(PaneAction::CopyHash) => {
                let key = selected_entry.as_ref().map(|e| (e.path.clone(), e.mtime));
                if let Some(HashState::Done { blake3, .. }) = key.and_then(|k| self.hashes.get(&k)) {
                    ctx.copy_text(blake3.clone());
                    self.notify(tr!("BLAKE3 hash copied", "Código BLAKE3 copiado"));
                }
            }
            Some(PaneAction::CopySha256) => {
                let key = selected_entry.as_ref().map(|e| (e.path.clone(), e.mtime));
                if let Some(HashState::Done { sha256, .. }) = key.and_then(|k| self.hashes.get(&k)) {
                    ctx.copy_text(sha256.clone());
                    self.notify(tr!("SHA-256 hash copied", "Código SHA-256 copiado"));
                }
            }
            Some(PaneAction::CopyPath) => {
                if let Some(entry) = &selected_entry {
                    ctx.copy_text(entry.path.to_string_lossy().into_owned());
                    self.notify(tr!("Path copied", "Caminho copiado"));
                }
            }
            Some(PaneAction::OpenInfo) => self.w.pane_tab = PaneTab::Info,
            Some(PaneAction::ToggleTag(id)) if tags_known => {
                if let Some(entry) = &selected_entry {
                    self.service.tag(vec![entry.path.clone()], id);
                }
            }
            Some(PaneAction::Restore | PaneAction::Purge | PaneAction::ToggleTag(_)) | None => {}
        }
        match trash_action {
            Some(trash_view::TrashAction::Select(index)) => self.w.trash_place.selected = Some(index),
            Some(trash_view::TrashAction::Look(index)) => {
                self.w.trash_place.selected = Some(index);
                self.trash_look();
            }
            Some(trash_view::TrashAction::Restore) => self.restore_trashed(),
            Some(trash_view::TrashAction::Empty) => {
                let all = self.w.trash_place.all_info_files();
                if !all.is_empty() {
                    self.w.trash_place.confirm = Some(Confirm::Empty(all));
                }
            }
            None => {}
        }
        self.apply_tabs(&ctx, tab_actions);
        self.apply_chrome(&ctx, chrome_actions);
        self.apply_columns(&ctx, column_actions);
        self.finish_disk_rename();

        match sidebar_action {
            Some(SidebarAction::Disconnect(uri)) => self.disconnect_server(uri),
            Some(SidebarAction::Recent) => {
                self.w.unmounted = None;
                self.show_recent();
            }
            Some(SidebarAction::Open(dir)) => {
                self.w.unmounted = None;
                self.navigate_to(dir, &ctx);
            }
            Some(SidebarAction::Tag(id)) => {
                self.w.unmounted = None;
                self.show_tag(id);
            }
            Some(SidebarAction::Eject(path)) => self.eject(path),
            Some(SidebarAction::Unmounted(device)) => self.show_unmounted(device),
            Some(SidebarAction::Disk { path, action }) => self.disk_menu(path, action),
            Some(SidebarAction::NewTag(at)) => self.open_tag_editor(at + egui::vec2(6.0, -44.0), Vec::new()),
            Some(SidebarAction::Favorite { index, action, at }) => self.favorite_menu(index, action, at, &ctx),
            Some(SidebarAction::Drop(dropped)) => self.drop_items(dropped, &ctx),
            Some(SidebarAction::Trash(paths)) => {
                if !paths.is_empty() {
                    self.start_op(OpRequest::Trash { paths }, false);
                }
            }
            Some(SidebarAction::TagDrop { paths, tag_id }) => {
                if !paths.is_empty() {
                    self.service.add_tag(paths, tag_id);
                }
            }
            Some(SidebarAction::DropFavorite { path, at }) => self.add_favorite(path, Some(at), &ctx),
            Some(SidebarAction::MoveFavorite { from, to }) => {
                self.edit_favorites(&ctx, |list| qk_core::favorites::move_to(list, from, to));
            }
            None => {}
        }
        if mount_clicked {
            self.mount_shown();
        }

        match search_action {
            Some(SearchAction::Select(index, mods)) => {
                if mods.shift {
                    let anchor = self.w.search_anchor.unwrap_or(index);
                    let (lo, hi) = (anchor.min(index), anchor.max(index));
                    self.w.search_selected_set = (lo..=hi).collect();
                } else if mods.ctrl || mods.command {
                    if !self.w.search_selected_set.remove(&index) {
                        self.w.search_selected_set.insert(index);
                    }
                    self.w.search_anchor = Some(index);
                } else {
                    self.w.search_selected_set.clear();
                    self.w.search_selected_set.insert(index);
                    self.w.search_anchor = Some(index);
                }
                self.w.search_selected = Some(index);
            }
            Some(SearchAction::Open(index)) => self.open_search_hit(index, &ctx),
            Some(SearchAction::Reveal(index)) => {
                if let Some(path) = self.w.search_hits.get(index).map(|hit| hit.path.clone()) {
                    self.open_external(crate::bus::ExternalRequest { targets: vec![qk_core::launch::Target::Reveal(path)], properties: false, token: None });
                }
            }
            Some(SearchAction::Context(index, menu_act)) => {
                let paths: Vec<PathBuf> = if self.w.search_selected_set.len() > 1 && self.w.search_selected_set.contains(&index) {
                    self.w.search_selected_set.iter().filter_map(|&i| self.w.search_hits.get(i)).map(|h| h.path.clone()).collect()
                } else {
                    self.w.search_hits.get(index).map(|h| vec![h.path.clone()]).unwrap_or_default()
                };
                if !paths.is_empty() {
                    match menu_act {
                        MenuAction::Copy => {
                            self.write_clipboard(paths, false);
                        }
                        MenuAction::CopyPath => {
                            let joined = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
                            ctx.copy_text(joined);
                            self.notify(if paths.len() == 1 { tr!("Path copied", "Caminho copiado").to_string() } else { trf!("{} paths copied", "{} caminhos copiados", paths.len()) });
                        }
                        MenuAction::MoveToTrash => self.start_op(OpRequest::Trash { paths }, false),
                        _ => {}
                    }
                }
            }
            Some(SearchAction::Scope(here)) => self.w.search_here = here,
            Some(SearchAction::Content(content)) => {
                self.w.search_content = content;
                self.w.search_missing_rg = false;
                // rg finds files only: a folder filter would find nothing.
                if content && self.w.search_chips.kind == Some(qk_index::KindFilter::Folders) {
                    self.w.search_chips.kind = None;
                    self.w.search_filter = self.w.search_chips.filter(std::time::SystemTime::now());
                }
                // The other mode's rows would show until the answer comes.
                self.w.search_hits.clear();
                self.w.search_ranked.clear();
                self.w.search_snippets.clear();
                self.w.search_selected_set.clear();
            }
            Some(SearchAction::ToggleRegex) => self.w.search_regex = !self.w.search_regex,
            Some(SearchAction::ToggleCase) => self.w.search_case = !self.w.search_case,
            Some(SearchAction::SaveSearch) => {
                let q = self.w.chrome.search.trim().to_string();
                if !q.is_empty() {
                    let mut cfg = self.config.clone();
                    let name: String = q.chars().take(24).collect();
                    cfg.saved_searches.push(qk_core::config::SavedSearch {
                        name,
                        query: q,
                        content: self.w.search_content,
                    });
                    self.apply_config(cfg, &ctx);
                    self.notify(tr!("Search saved", "Busca salva"));
                }
            }
            Some(SearchAction::OpenSaved(idx)) => {
                if let Some(saved) = self.config.saved_searches.get(idx).cloned() {
                    self.w.chrome.search = saved.query;
                    self.w.search_content = saved.content;
                    self.w.search_missing_rg = false;
                    self.w.search_changed_at = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
                }
            }
            Some(SearchAction::DeleteSaved(idx)) => {
                if idx < self.config.saved_searches.len() {
                    let mut cfg = self.config.clone();
                    cfg.saved_searches.remove(idx);
                    self.apply_config(cfg, &ctx);
                }
            }
            Some(SearchAction::Chips(chips)) => {
                self.w.search_chips = chips;
                self.w.search_filter = chips.filter(std::time::SystemTime::now());
            }
            Some(SearchAction::ToggleOrder) => {
                self.w.search_by_date = !self.w.search_by_date;
                self.order_search_hits();
            }
            None => {}
        }

        if let (Some(link), Some(carried)) = (&self.wayland, qk_ui::dnd::carried(&ctx)) {
            let rect = ctx.viewport_rect();
            let (pos, held) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down()));
            if crate::wl::drag::outside(rect, pos, held) {
                let side = 64 * (ctx.pixels_per_point().ceil() as u32).clamp(1, 8);
                let icon = crate::wl::DragIcon { rgba: Vec::new(), w: side, h: side, hotspot: (-4, -4) };
                if link.send(crate::wl::WlRequest::StartDrag { paths: carried.paths.clone(), icon }) {
                    egui::DragAndDrop::clear_payload(&ctx);
                    ctx.stop_dragging();
                }
            }
        }
        qk_ui::dnd::marker(&ctx, &palette, &mut self.thumbs);
        qk_ui::dnd::external_marker(&ctx, &palette);

        if self.w.quicklook.is_open() {
            if let Some(pdf_path) = self.w.quicklook.wants_pdf_text() {
                let already = self.w.pdf_text_job.as_ref().is_some_and(|(p, _, _)| p == &pdf_path);
                if !already {
                    if let Some((_, cancel, _)) = self.w.pdf_text_job.take() {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let worker_cancel = cancel.clone();
                    let (tx, rx) = std::sync::mpsc::channel();
                    let worker_path = pdf_path.clone();
                    let wake = ctx.clone();
                    let _ = std::thread::Builder::new().name("qk-pdf-text".into()).spawn(move || {
                        let res = crate::preview_load::extract_pdf_text_cancelable(&worker_path, &worker_cancel);
                        let _ = tx.send(res);
                        wake.request_repaint();
                    });
                    self.w.pdf_text_job = Some((pdf_path, cancel, rx));
                }
            }
            if let Some((path, _, rx)) = &self.w.pdf_text_job {
                match rx.try_recv() {
                    Ok(res) => {
                        let done_path = path.clone();
                        self.w.pdf_text_job = None;
                        self.w.quicklook.set_pdf_text(done_path, res);
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let done_path = path.clone();
                        self.w.pdf_text_job = None;
                        self.w.quicklook.set_pdf_text(done_path, Err(tr!("Text reading stopped", "Leitura de texto interrompida").to_string()));
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            let in_trash_rows = in_trash.then(|| self.w.trash_place.selected.map(|i| (i + 1, self.w.trash_place.rows.len())));
            let in_results_rows = self.in_results().then(|| self.w.search_selected.map(|i| (i + 1, self.w.search_hits.len())));
            let in_recent_rows = self.in_recent().then(|| self.w.recent_cursor.map(|i| (i + 1, self.w.recent_entries.len())));
            let position = in_results_rows.flatten().or(in_trash_rows.flatten()).or(in_recent_rows.flatten()).or_else(|| self.columns().stack.last().and_then(|column| {
                let total = column.entries().map(|entries| entries.len())?;
                column.selected.map(|index| (index + 1, total))
            }));
            match quicklook::show(&ctx, &palette, &mut self.w.quicklook, &mut self.previews, position) {
                QuickLookAction::Close => {
                    self.w.quicklook.close();
                    if let Some((_, cancel, _)) = self.w.pdf_text_job.take() {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                QuickLookAction::OpenExternal => {
                    if let Some(path) = self.w.quicklook.path().map(Path::to_path_buf) {
                        self.open_with_default(&path);
                    }
                }
                QuickLookAction::Next => self.quicklook_step(1),
                QuickLookAction::Previous => self.quicklook_step(-1),
                QuickLookAction::ExtractSelected(entries) => {
                    if let Some(archive) = self.w.quicklook.path().map(Path::to_path_buf) {
                        if let Some(dest_dir) = archive.parent().map(Path::to_path_buf) {
                            self.start_op(
                                OpRequest::ExtractSelected { archive, dest_dir, entries, password: None },
                                false,
                            );
                        }
                    }
                }
                QuickLookAction::None => {}
            }
        }

        if self.focus_path() != self.w.title_dir {
            self.w.title_dir = self.focus_path().to_path_buf();
            self.w.git_dirty = true;
            self.w.chrome.title = network_title(&self.w.title_dir, &self.network_places);
            self.w.tabs[self.w.active].history.push(self.w.title_dir.clone());
            self.config.last_dirs = vec![self.w.title_dir.clone()];
        }
        let title = match &self.picker {
            Some(session) => session.request.title.clone(),
            None => format!("Quack — {}", self.w.chrome.title),
        };
        if title != self.w.window_title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.w.window_title = title;
        }

        self.window_modals(&ctx, &palette);

        // Update OS window focus state once per frame for background op notifications.
        self.w.window_focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);

        // Git status badges (100% off-thread including repo root discovery, event-driven).
        if self.config.git_badges {
            if let Some((checked_dir, rx)) = &self.w.git_job {
                match rx.try_recv() {
                    Ok(result) => {
                        match result {
                            Some(map) => qk_ui::git_badges::set(&ctx, Arc::new(map)),
                            None => qk_ui::git_badges::clear(&ctx),
                        }
                        self.w.git_repo_loaded = Some(checked_dir.clone());
                        self.w.git_job = None;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.w.git_job = None;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if self.w.git_job.is_none() {
                let dir = self.focus_dir();
                let changed_dir = self.w.git_repo_loaded.as_ref() != Some(&dir);
                if changed_dir || self.w.git_dirty {
                    let wait = if changed_dir { Duration::ZERO } else { self.git_debounce.remaining(&dir) };
                    if wait.is_zero() {
                        self.w.git_dirty = false;
                        self.git_debounce.should_check(&dir);
                        let (tx, rx) = mpsc::channel();
                        let bg_dir = dir.clone();
                        let bg_ctx = ctx.clone();
                        let _ = std::thread::Builder::new().name("qk-git".into()).spawn(move || {
                            let payload = crate::git_status::find_repo_root(&bg_dir).map(|root| {
                                crate::git_status::read_badges(&root)
                                    .into_iter()
                                    .map(|(p, b)| (p, b.symbol()))
                                    .collect::<HashMap<PathBuf, &'static str>>()
                            });
                            if tx.send(payload).is_ok() {
                                bg_ctx.request_repaint();
                            }
                        });
                        self.w.git_job = Some((dir, rx));
                    } else {
                        ctx.request_repaint_after(wait);
                    }
                }
            }
        } else if self.w.git_repo_loaded.take().is_some() {
            self.w.git_job = None;
            qk_ui::git_badges::clear(&ctx);
        }

        // A conflict asked meanwhile comes first: one dialog has the keyboard at a time.
        if let Some(group) = self.w.group.as_mut().filter(|_| self.ops.dialog.is_none()) {
            let title = trf!("Group {} into a folder", "Agrupar {} em pasta", status_bar::count(group.sources.len(), "item", tr!("items", "itens")));
            let answer =
                ops_ui::name_dialog(&ctx, &palette, &title, tr!("Create", "Criar"), &mut group.text, &mut group.fresh);
            if let (Some(yes), Some(group)) = (answer, answer.and_then(|_| self.w.group.take())) {
                if yes {
                    let GroupDialog { parent, sources, text, .. } = group;
                    self.start_op(OpRequest::CreateDirWith { parent, name: text.trim().to_string(), sources }, false);
                }
            }
        }

        if let Some(dialog) = self.w.pages.as_mut().filter(|_| self.ops.dialog.is_none()) {
            match ops_ui::name_dialog(&ctx, &palette, tr!("Pages", "Páginas"), tr!("Extract", "Extrair"), &mut dialog.text, &mut dialog.fresh) {
                Some(true) if qk_core::actions::pages(&dialog.text).is_none() => self.notify(tr!("Invalid pages", "Páginas inválidas")),
                Some(true) => {
                    if let Some(PagesDialog { pdf, text, .. }) = self.w.pages.take() {
                        self.run_quick_action(Action::PdfExtract(text.trim().to_string()), Some(&pdf));
                    }
                }
                Some(false) => self.w.pages = None,
                None => {}
            }
        }

        self.phone_dialog(&ctx, &palette);
        self.archive_dialogs(&ctx, &palette);
        self.conflict_dialog(&ctx, &palette);
        self.disk_dialogs(&ctx, &palette);
        self.select_pattern_dialog(&ctx, &palette);
        self.batch_rename_dialog(&ctx, &palette);
        self.tag_editor(&ctx, &palette);
        self.fav_editor(&ctx, &palette);
        self.app_picker(&ctx, &palette);
        self.server_prompt(&ctx, &palette);

        // A click may have created new columns; they load on the next frame.
        self.dispatch_requests(&ctx);

    }

    /// Window-local confirmation dialogs, symlink editor, and command palette;
    /// rendered from both the Settings tab and normal views so they stay accessible.
    fn window_modals(&mut self, ctx: &egui::Context, palette: &Palette) {
        if self.ops.dialog.is_some() {
            return;
        }
        if let Some(confirm) = self.w.trash_place.confirm.clone() {
            let (title, action) = match &confirm {
                Confirm::Purge { name, .. } => (trf!("Delete “{name}” permanently?", "Apagar “{name}” para sempre?"), tr!("Delete", "Apagar")),
                Confirm::Empty(all) => {
                    (trf!("Delete {} permanently?", "Apagar {} para sempre?", status_bar::count(all.len(), "item", tr!("items", "itens"))), tr!("Empty", "Esvaziar"))
                }
            };
            if let Some(yes) = ops_ui::confirm_dialog(ctx, palette, &title, action) {
                self.w.trash_place.confirm = None;
                if yes {
                    let info_files = match confirm {
                        Confirm::Purge { info_file, .. } => vec![info_file],
                        Confirm::Empty(all) => all,
                    };
                    self.start_op(OpRequest::Purge { info_files }, false);
                }
            }
        }

        if let Some(paths) = self.w.confirm_delete.clone() {
            let title = match paths.as_slice() {
                [one] => {
                    let name = one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    trf!("Delete “{name}” permanently?", "Apagar “{name}” para sempre?")
                }
                many => trf!("Delete {} permanently?", "Apagar {} para sempre?", status_bar::count(many.len(), "item", tr!("items", "itens"))),
            };
            if let Some(yes) = ops_ui::confirm_dialog(ctx, palette, &title, tr!("Delete", "Apagar")) {
                self.w.confirm_delete = None;
                if yes {
                    self.start_op(OpRequest::Delete { paths }, false);
                }
            }
        }

        if self.w.confirm_dupes_trash {
            let count = self.w.dupes.as_ref().map(|d| d.marked.len()).unwrap_or(0);
            let title = trf!("Move {} to Trash?", "Mover {} para a Lixeira?", status_bar::count(count, tr!("duplicate", "cópia repetida"), tr!("duplicates", "cópias repetidas")));
            if let Some(yes) = ops_ui::confirm_dialog(ctx, palette, &title, tr!("Move", "Mover")) {
                self.w.confirm_dupes_trash = false;
                if yes {
                    self.dupes_trash();
                }
            }
        }

        if let Some((root, mode)) = self.w.confirm_perms_recursive.clone() {
            let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let title = trf!("Apply the permissions to the subfolders of “{name}”?", "Aplicar permissões às subpastas de “{name}”?");
            if let Some(yes) = ops_ui::confirm_dialog(ctx, palette, &title, tr!("Apply", "Aplicar")) {
                self.w.confirm_perms_recursive = None;
                if yes {
                    self.start_op(OpRequest::ApplyAccessRecursive { root, mode }, false);
                }
            }
        }

        if let Some((_, text, fresh)) = self.w.symlink_edit.as_mut() {
            match ops_ui::name_dialog(ctx, palette, tr!("Edit link target", "Editar destino do link"), tr!("Save", "Salvar"), text, fresh) {
                Some(true) => {
                    if let Some((path, target, _)) = self.w.symlink_edit.take() {
                        let target = target.trim();
                        if !target.is_empty() {
                            self.start_op(OpRequest::RetargetSymlink { path, target: PathBuf::from(target) }, false);
                        }
                    }
                }
                Some(false) => self.w.symlink_edit = None,
                None => {}
            }
        }

        if self.w.palette_modal.is_some() {
            let cmds = self.palette_commands();
            let action = self.w.palette_modal.as_mut().and_then(|state| {
                qk_ui::palette_modal::show(ctx, palette, state, &cmds)
            });
            match action {
                Some(qk_ui::palette_modal::PaletteAction::Close) => self.w.palette_modal = None,
                Some(qk_ui::palette_modal::PaletteAction::Run(id)) => {
                    self.w.palette_modal = None;
                    self.run_palette_command(&id, ctx);
                }
                None => {}
            }
        }
    }

    /// Recents in the folder views (columns show as the list): newest visit
    /// first, dated by the visit. Nothing drops into it (only into a folder
    /// listed in it) and nothing re-sorts it.
    pub(super) fn recent_content(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &Palette, options: ColumnsOptions) {
        let items = self.items_palette(palette);
        let cx = ColumnsOptions { sort: SortKey::Accessed, order: SortOrder::Descending, recent: true, group: None, ..options };
        // The visit always shows: in Modified's place, else at the end.
        let mut columns = self.config.list_columns.clone();
        if !columns.contains(&ListColumn::Accessed) {
            match columns.iter_mut().find(|c| **c == ListColumn::Modified) {
                Some(column) => *column = ListColumn::Accessed,
                None => columns.push(ListColumn::Accessed),
            }
        }
        // The gallery's stage always has something on it.
        if self.w.chrome.view == ViewMode::Gallery && self.w.recent_cursor.is_none() && self.step_recent(0) {
            self.w.recent_sel.reset(&self.recent_file, self.w.recent_cursor);
        }
        let entries = std::mem::take(&mut self.w.recent_entries);
        let marked = self.recent_marked().into_owned();
        let mut view_action = None;
        let central = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(palette.content))
            .show(ui, |ui| {
                view_action = match self.w.chrome.view {
                    ViewMode::Icons => views::icons_view(ui, &items, &entries, &marked, cx, &mut self.thumbs, None),
                    ViewMode::Gallery => views::gallery_view(ui, &items, &entries, &marked, self.w.recent_cursor, cx, &mut self.thumbs, &mut self.previews),
                    _ => {
                        let mut look = views::ListLook {
                            columns: &columns,
                            dates: self.config.dates,
                            folder_bytes: None,
                            visible_dirs: Vec::new(),
                            edit: None,
                            widths: &self.config.list_widths,
                        };
                        views::list_view(ui, &items, &entries, &marked, cx, &mut self.thumbs, &mut look)
                    }
                };
            });
        self.w.recent_entries = entries;
        self.wheel_zoom(ctx, central.response.rect);
        let modifiers = ctx.input(|i| i.modifiers);
        match view_action {
            Some(views::ViewAction::Select(index)) => self.click_recent(index, modifiers),
            Some(views::ViewAction::Point(index)) | Some(views::ViewAction::Menu { index, .. })
                if !self.recent_marked().contains(&index) =>
            {
                self.click_recent(index, egui::Modifiers::NONE);
                if let Some(views::ViewAction::Menu { action, .. }) = view_action {
                    let path = self.w.recent_entries.get(index).map(|e| e.path.clone());
                    self.apply_menu(action, path, ctx);
                }
            }
            Some(views::ViewAction::Menu { index, action }) => {
                let path = self.w.recent_entries.get(index).map(|e| e.path.clone());
                self.apply_menu(action, path, ctx);
            }
            // The second of two quick Ctrl or Shift clicks marks again; it never opens.
            Some(views::ViewAction::Open(index)) if modifiers.ctrl || modifiers.shift => self.click_recent(index, modifiers),
            Some(views::ViewAction::Open(index)) => self.open_recent(index, ctx),
            Some(views::ViewAction::OpenInBackground(index)) => {
                if let Some(entry) = self.w.recent_entries.get(index).filter(|e| e.is_dir()) {
                    self.open_in_background_tab(entry.path.clone());
                }
            }
            Some(views::ViewAction::Marquee { items, started }) => self.apply_marquee(items, started, ctx),
            Some(views::ViewAction::ResizeColumn { column, width }) => self.resize_list_column(column, width),
            // A folder listed here takes a drop like anywhere else; Recents itself takes none.
            Some(views::ViewAction::Drop(dropped)) => self.drop_items(dropped, ctx),
            Some(views::ViewAction::Point(_))
            | Some(views::ViewAction::Expand(_) | views::ViewAction::SortBy(_))
            | Some(views::ViewAction::BackgroundMenu(_))
            | None => {}
        }
    }

}

/// A pane's trail: the parent, the folder, and how many items it holds.
pub(super) fn split_trail(ui: &egui::Ui, palette: &Palette, rect: egui::Rect, dir: &Path, count: usize, active: bool) {
    let inner = rect.shrink2(egui::vec2(22.0, 0.0));
    let font = palette.text_font(12.5);
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned());
    let counted = status_bar::count(count, "item", tr!("items", "itens"));
    let count_rect = qk_ui::deco::label_right(ui, inner, &counted, palette.text_font(11.5), palette.text_tertiary);
    let mut x = inner.left();
    let room = |x: f32| egui::Rect::from_min_max(egui::pos2(x, inner.top()), egui::pos2(count_rect.left() - 12.0, inner.bottom()));
    if let Some(parent) = dir.parent().filter(|p| p.parent().is_some()) {
        x = qk_ui::deco::label_in(ui, room(x), &name(parent), font.clone(), palette.text_tertiary).right() + 6.0;
        let chevron = egui::Rect::from_center_size(egui::pos2(x + 5.0, inner.center().y), egui::Vec2::splat(11.0));
        qk_ui::icons::paint(ui.painter(), chevron, Icon::ChevronRight, palette.text_tertiary);
        x += 16.0;
    }
    let (font, color) = if active { (palette.medium_font(12.5), palette.text) } else { (font, palette.text_secondary) };
    qk_ui::deco::label_middle_in(ui, room(x), &name(dir), font, color);
    let y = rect.bottom() - 0.5;
    ui.painter().line_segment([egui::pos2(rect.left() + 12.0, y), egui::pos2(rect.right() - 12.0, y)], egui::Stroke::new(palette.hairline(), palette.separator));
}

