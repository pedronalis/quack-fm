use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use egui::{Key, ViewportCommand};

use qk_core::{
    OpRequest, expand, home,
};
use qk_ui::{
    MenuAction, PathAction, PathBox, ViewMode,
};


use super::QuackApp;
use super::state::*;
use super::TYPE_AHEAD_TTL;
use super::search::*;

impl QuackApp {
    pub(super) fn open_path_box(&mut self, focus: &Path) {
        self.w.chrome.path = Some(PathBox::new(qk_ui::preview::home_relative(focus)));
    }

    pub(super) fn apply_path(&mut self, action: PathAction, ctx: &egui::Context) {
        // Opened from Search and index: the folder joins the index or exclusion list instead.
        if let Some(target) = self.w.adding_index_path {
            let named = self.w.chrome.path.as_ref().is_some_and(PathBox::names_folder);
            let chosen = match action {
                PathAction::Edited(text) => {
                    self.suggester.suggest(text);
                    return;
                }
                PathAction::Go(dir) => Some(dir.to_string_lossy().into_owned()),
                PathAction::GoTyped(text) => match target {
                    IndexPathTarget::Root if named => Some(expand(&text).to_string_lossy().into_owned()),
                    IndexPathTarget::Root => {
                        self.notify(trf!("Not a folder: {text}", "Não é uma pasta: {text}"));
                        None
                    }
                    IndexPathTarget::Exclude => {
                        let trimmed = text.trim().trim_end_matches('/');
                        (!trimmed.is_empty()).then(|| trimmed.to_string())
                    }
                },
                PathAction::Close => None,
            };
            self.w.chrome.path = None;
            self.w.adding_index_path = None;
            if let Some(value) = chosen {
                match target {
                    IndexPathTarget::Root => self.add_index_root(PathBuf::from(value), ctx),
                    IndexPathTarget::Exclude => self.add_index_exclude(value, ctx),
                }
            }
            return;
        }
        match action {
            PathAction::Edited(text) => self.suggester.suggest(text),
            PathAction::Go(dir) => {
                self.w.chrome.path = None;
                self.navigate_to(dir, ctx);
            }
            // navigate_to tells when the text names no folder.
            // In the picker a typed file is the answer, as in GTK's dialogs.
            PathAction::GoTyped(text) if self.picker.is_some() => {
                self.w.chrome.path = None;
                self.check_path(expand(&text), PathIntent::Open);
            }
            PathAction::GoTyped(text) => {
                self.w.chrome.path = None;
                self.navigate_to(expand(&text), ctx);
            }
            PathAction::Close => self.w.chrome.path = None,
        }
    }

    // --- input -----------------------------------------------------------

    /// H, J, K and L as the arrows, when Settings says so: never in a field,
    /// a dialog or Settings, nor in the middle of a name being typed.
    pub(super) fn letters_as_arrows(&self, ctx: &egui::Context) {
        let previewing = self.w.quicklook.is_open();
        let typing = ctx.memory(|m| m.focused().is_some()) || self.w.type_ahead.as_ref().is_some_and(|(_, at)| at.elapsed() < TYPE_AHEAD_TTL);
        if !self.config.vim_keys || typing || self.settings_open() || self.ops.dialog.is_some() || (self.w.has_modal() && !previewing) {
            return;
        }
        ctx.input_mut(|i| arrows_for_letters(&mut i.events, previewing));
    }

    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        // Taken before egui saw them (see `raw_input_hook`), so never lost to a dialog.
        let pane_switches = std::mem::take(&mut self.w.pane_switches);
        if self.w.network_dialog.is_some() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::Q)) {
            self.quit(ctx); return;
        }
        let focused = ctx.memory(|m| m.focused().is_some());
        let had_focus = std::mem::replace(&mut self.w.had_focus, focused) || focused;
        if self.w.has_modal() || self.ops.dialog.is_some() || self.w.trash_place.confirm.is_some() {
            return;
        }
        if qk_ui::settings::capturing(ctx) {
            return;
        }
        let picker_confirm = self.picker.as_ref().is_some_and(|session| session.confirm.is_some());

        if !picker_confirm && !self.is_rebound("Connect to server") && ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::K)) {
            self.ask_server();
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::SHIFT, Key::P)) {
            self.w.palette_modal = Some(qk_ui::palette_modal::PaletteState::new());
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, Key::F6)) {
            self.cycle_focus_region(ctx, true);
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::F6)) {
            self.cycle_focus_region(ctx, false);
            return;
        }

        let folder_keys = !(focused
            || self.in_recent()
            || self.in_results()
            || self.settings_open()
            || self.welcome_shown()
            || self.unmounted_disk().is_some()
            || self.in_trash()
            || self.w.compare.is_some()
            || self.w.dupes.is_some());
        if !picker_confirm && (self.handle_custom_keybindings(ctx, folder_keys) || folder_keys && self.handle_action_keys(ctx)) {
            return;
        }

        #[derive(Default, Clone, Copy)]
        struct Presses {
            up: usize,
            down: usize,
            left: usize,
            right: usize,
            enter: usize,
            parent: usize,
            toggle_hidden: usize,
            quit: usize,
            escape: usize,
            trash: usize,
            undo: usize,
            redo: usize,
            shortcut: usize,
            copy: usize,
            cut: usize,
            paste: usize,
            rename: usize,
            split: usize,
            switch_pane: usize,
            new_folder: usize,
            new_tab: usize,
            reopen_tab: usize,
            new_window: usize,
            close_tab: usize,
            next_tab: usize,
            prev_tab: usize,
            go_to_path: usize,
            cycle_sort: usize,
            flip_sort: usize,
            find: usize,
            find_local: usize,
            quicklook: usize,
            info: usize,
            toggle_pane: usize,
            select_all: usize,
            extend_up: usize,
            extend_down: usize,
            /// Ctrl+1 to Ctrl+4: the view switch's place, from 1.
            view_slot: usize,
            settings: usize,
            /// History: mouse buttons 4 and 5, Ctrl+[ and Ctrl+].
            back: usize,
            forward: usize,
            /// Ctrl+↑: the folder above (a text field takes it as ↑).
            ctrl_up: usize,
            /// Ctrl+↓: opens the selected item, like Enter.
            open: usize,
            /// Ctrl+Enter: the selected folder in a new tab.
            open_tab: usize,
            /// Shift+Delete: deleted for good, after asking.
            purge: usize,
            duplicate: usize,
            /// Ctrl+Alt+N: a new folder with the selection in it.
            group: usize,
            /// Ctrl+S: Select by pattern.
            select_pattern: usize,
            /// Ctrl+Shift+I: everything not selected, and nothing that was.
            invert: usize,
            /// Ctrl+= and Ctrl+−: the items of the view, in steps of 10 %;
            /// Ctrl+0 back to standard.
            zoom: i32,
            zoom_reset: bool,
        }

        // Count events instead of using key_pressed(): several presses of the same key
        // can land inside one frame, and key repeat must not be swallowed.
        let mut presses = ctx.input(|i| {
            let mut presses = Presses::default();
            for event in &i.events {
                let (key, modifiers) = match event {
                    egui::Event::Key { key, pressed: true, modifiers, .. } => (key, modifiers),
                    egui::Event::PointerButton { button: egui::PointerButton::Extra1, pressed: true, .. } => {
                        presses.back += 1;
                        continue;
                    }
                    egui::Event::PointerButton { button: egui::PointerButton::Extra2, pressed: true, .. } => {
                        presses.forward += 1;
                        continue;
                    }
                    // egui-winit turns Ctrl+C, X and V into these and never
                    // sends the key; the paste only when some text is on offer
                    // (the copy here always offers the paths as text).
                    egui::Event::Copy => {
                        presses.copy += 1;
                        continue;
                    }
                    egui::Event::Cut => {
                        presses.cut += 1;
                        continue;
                    }
                    egui::Event::Paste(_) => {
                        presses.paste += 1;
                        continue;
                    }
                    _ => continue,
                };
                let ctrl = modifiers.ctrl || modifiers.command;
                let shift = modifiers.shift;

                // `key` is already the physical key when the layout has no
                // symbol for it (the dead acute where US has "[" on ABNT2), so
                // the brackets need no physical_key of their own.
                match key {
                    Key::Equals | Key::Plus if ctrl => presses.zoom += 1,
                    Key::Minus if ctrl => presses.zoom -= 1,
                    Key::Num0 if ctrl => presses.zoom_reset = true,
                    Key::OpenBracket if ctrl && !self.is_rebound("Back") => presses.back += 1,
                    Key::CloseBracket if ctrl && !self.is_rebound("Forward") => presses.forward += 1,
                    // With Shift they still extend the selection.
                    Key::ArrowUp if ctrl && !shift && !self.is_rebound("Parent folder") => presses.ctrl_up += 1,
                    Key::ArrowDown if ctrl && !shift && !self.is_rebound("Open") => presses.open += 1,
                    Key::Enter if ctrl && !self.is_rebound("Open in new tab") => presses.open_tab += 1,
                    Key::Delete if shift && !self.is_rebound("Delete permanently") => presses.purge += 1,
                    Key::D if ctrl && !self.is_rebound("Duplicate") => presses.duplicate += 1,
                    Key::ArrowUp if modifiers.alt => presses.parent += 1,
                    Key::ArrowUp if shift => presses.extend_up += 1,
                    Key::ArrowDown if shift => presses.extend_down += 1,
                    Key::ArrowUp => presses.up += 1,
                    Key::ArrowDown => presses.down += 1,
                    Key::A if ctrl => presses.select_all += 1,
                    Key::ArrowLeft => presses.left += 1,
                    Key::ArrowRight => presses.right += 1,
                    Key::Enter => presses.enter += 1,
                    Key::Backspace => presses.parent += 1,
                    Key::Escape => presses.escape += 1,
                    Key::Delete => presses.trash += 1,
                    Key::Tab if ctrl && shift => presses.prev_tab += 1,
                    Key::Tab if ctrl => presses.next_tab += 1,
                    Key::H if ctrl && !self.is_rebound("Hidden files") => presses.toggle_hidden += 1,
                    Key::I if ctrl && shift => presses.invert += 1,
                    Key::I if ctrl && !self.is_rebound("Info") => presses.info += 1,
                    Key::P if modifiers.alt => presses.toggle_pane += 1,
                    Key::Q if ctrl => presses.quit += 1,
                    Key::Z if ctrl && shift => presses.redo += 1,
                    Key::Z if ctrl && !self.is_rebound("Undo") => presses.undo += 1,
                    Key::M if ctrl && shift => presses.shortcut += 1,
                    Key::C if ctrl => presses.copy += 1,
                    Key::X if ctrl => presses.cut += 1,
                    Key::V if ctrl => presses.paste += 1,
                    Key::F2 if !self.is_rebound("Rename") => presses.rename += 1,
                    Key::F3 => presses.split += 1,
                    Key::N if ctrl && modifiers.alt && !self.is_rebound("Group into folder") => presses.group += 1,
                    Key::N if ctrl && shift && !self.is_rebound("New folder") => presses.new_folder += 1,
                    Key::T if ctrl && shift => presses.reopen_tab += 1,
                    Key::T if ctrl && !self.is_rebound("New tab") => presses.new_tab += 1,
                    Key::N if ctrl && !self.is_rebound("New window") => presses.new_window += 1,
                    Key::W if ctrl => presses.close_tab += 1,
                    Key::L if ctrl && !self.is_rebound("Go to folder") => presses.go_to_path += 1,
                    Key::S if ctrl && shift => presses.cycle_sort += 1,
                    Key::S if ctrl && modifiers.alt => presses.flip_sort += 1,
                    Key::S if ctrl => presses.select_pattern += 1,
                    Key::F if ctrl && shift => presses.find_local += 1,
                    Key::F if ctrl && !self.is_rebound("Search") => presses.find += 1,
                    Key::Num1 if ctrl => presses.view_slot = 1,
                    Key::Num2 if ctrl => presses.view_slot = 2,
                    Key::Num3 if ctrl => presses.view_slot = 3,
                    Key::Num4 if ctrl => presses.view_slot = 4,
                    Key::Comma if ctrl && !self.is_rebound("Settings") => presses.settings += 1,
                    Key::Space if modifiers.is_none() && !self.is_rebound("Quick Look") => presses.quicklook += 1,
                    _ => {}
                }
            }
            presses
        });

        // Ctrl+, works from anywhere: the masks below never drop it.
        let settings_key = presses.settings;

        // Letters typed with no modifier find an item by its name's start.
        // While some were typed in the last second, a space belongs to them.
        let finding = self.w.type_ahead.as_ref().is_some_and(|(_, at)| at.elapsed() < TYPE_AHEAD_TTL);
        let mut typed = ctx.input(|i| {
            let plain = !(i.modifiers.ctrl || i.modifiers.command || i.modifiers.alt);
            let text: String = i.events.iter().filter_map(|e| match e { egui::Event::Text(t) => Some(t.as_str()), _ => None }).collect();
            if plain { text } else { String::new() }
        });
        if !finding {
            typed = typed.trim_start().to_string();
        } else if typed.contains(' ') {
            presses.quicklook = 0;
        }

        // X11 sometimes reports the space bar as a text event instead of Key::Space.
        let space_text = ctx.input(|i| {
            !(i.modifiers.ctrl || i.modifiers.command || i.modifiers.alt)
                && i.events.iter().any(|e| matches!(e, egui::Event::Text(t) if t == " "))
        });
        if presses.quicklook == 0 && space_text && !finding {
            presses.quicklook = 1;
        }

        // While a text field (the search) has the keyboard, the keys that edit
        // text belong to it: none of them may select, move or trash files.
        if ctx.memory(|m| m.focused().is_some()) {
            presses = Presses {
                up: presses.up + presses.ctrl_up,
                down: presses.down + presses.open,
                enter: presses.enter + presses.open_tab,
                escape: presses.escape,
                quit: presses.quit,
                find: presses.find,
                find_local: presses.find_local,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                back: presses.back,
                forward: presses.forward,
                ..Presses::default()
            };
        }

        // Enter in the picker's name field saves; it never opens the selection.
        if ctx.memory(|m| m.has_focus(egui::Id::unique("picker-name"))) || picker_confirm {
            presses.enter = 0;
            presses.escape = 0;
            if picker_confirm {
                presses.trash = 0;
                presses.purge = 0;
                presses.parent = 0;
            }
        }

        // Outside a text field Ctrl+↑ is the folder above, like Alt+↑.
        presses.parent += std::mem::take(&mut presses.ctrl_up);

        // Recents takes the keys a folder would, less those that rename,
        // paste or file anything into it.
        if self.in_recent() {
            let typing = ctx.memory(|m| m.focused().is_some());
            let (left, right) = match self.w.chrome.view {
                ViewMode::Icons | ViewMode::Gallery => (presses.left, presses.right),
                _ => (0, 0),
            };
            for delta in std::iter::repeat_n(-1, presses.up + left).chain(std::iter::repeat_n(1, presses.down + right)) {
                self.step_recent(delta);
            }
            if presses.up + presses.down + left + right > 0 {
                // A plain arrow leaves one item selected.
                self.w.recent_sel.reset(&self.recent_file, self.w.recent_cursor);
            }
            for delta in std::iter::repeat_n(-1, presses.extend_up).chain(std::iter::repeat_n(1, presses.extend_down)) {
                self.w.recent_sel.follow(&self.recent_file, self.w.recent_cursor);
                if self.step_recent(delta) {
                    if let Some(index) = self.w.recent_cursor {
                        self.w.recent_sel.extend_to(index);
                    }
                }
            }
            if !typing {
                if presses.select_all > 0 {
                    self.w.recent_sel.follow(&self.recent_file, self.w.recent_cursor);
                    self.w.recent_cursor = self.w.recent_sel.all(self.w.recent_entries.len(), self.w.recent_cursor);
                }
                if presses.quicklook > 0 {
                    self.open_quicklook();
                }
                if presses.info > 0 {
                    self.show_info();
                }
                if presses.copy > 0 {
                    self.copy_selection(false);
                }
                if presses.trash > 0 {
                    let paths = self.selected_paths();
                    if !paths.is_empty() {
                        self.start_op(OpRequest::Trash { paths }, false);
                    }
                }
                for _ in 0..presses.enter + presses.open {
                    if let Some(index) = self.w.recent_cursor {
                        self.open_recent(index, ctx);
                    }
                }
            }
            // Back leaves Recents, like Escape.
            if presses.back > 0 {
                presses.escape += 1;
            }
            presses = Presses {
                escape: presses.escape,
                quit: presses.quit,
                find: presses.find,
                find_local: presses.find_local,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                undo: if typing { 0 } else { presses.undo },
                redo: if typing { 0 } else { presses.redo },
                go_to_path: presses.go_to_path,
                view_slot: presses.view_slot,
                zoom: presses.zoom,
                zoom_reset: presses.zoom_reset,
                ..Presses::default()
            };
        } else if self.in_results() {
            // Results (a search or a tag) are what the keys act on while they
            // are on screen; the folder behind them is hidden and must stay untouched.
            let typing = ctx.memory(|m| m.focused().is_some());
            let count = self.w.search_hits.len();
            if count > 0 {
                let at = self.w.search_selected.unwrap_or(0) as i64;
                let moved = at + presses.down as i64 - presses.up as i64;
                let next = moved.clamp(0, count as i64 - 1) as usize;
                if presses.down > 0 || presses.up > 0 {
                    self.w.search_selected = Some(next);
                    self.w.search_selected_set.clear();
                    self.w.search_selected_set.insert(next);
                    self.w.search_anchor = Some(next);
                } else {
                    self.w.search_selected = Some(next);
                }
            }
            // Back leaves the results, like Escape: the folder behind them
            // is where it was.
            if presses.back > 0 {
                presses.escape += 1;
            }
            let hit: Vec<PathBuf> = if self.w.search_selected_set.len() > 1 {
                self.w
                    .search_selected_set
                    .iter()
                    .filter_map(|&i| self.w.search_hits.get(i))
                    .map(|h| h.path.clone())
                    .collect()
            } else {
                self.selected_hit_path().into_iter().collect()
            };
            if !typing && presses.quicklook > 0 {
                if let Some(entry) = self.w.search_selected.and_then(|i| self.w.search_hits.get(i)).map(hit_entry) {
                    self.w.quicklook.open(entry);
                }
            }
            if !typing && presses.trash > 0 && !hit.is_empty() {
                self.start_op(OpRequest::Trash { paths: hit.clone() }, false);
            }
            if !typing && (presses.copy > 0 || presses.cut > 0) && !hit.is_empty() {
                let cut = presses.cut > 0;
                self.write_clipboard(hit, cut);
            }
            presses = Presses {
                enter: presses.enter,
                open: if typing { 0 } else { presses.open },
                escape: presses.escape,
                quit: presses.quit,
                find: presses.find,
                find_local: presses.find_local,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                undo: if typing { 0 } else { presses.undo },
                redo: if typing { 0 } else { presses.redo },
                ..Presses::default()
            };
        }

        // Settings has no files: only the keys that move between tabs,
        // and Escape to leave it when it is not the only tab.
        if self.settings_open() {
            if presses.escape > 0 && self.w.tabs.len() > 1 && !had_focus {
                presses.close_tab += 1;
            }
            presses = Presses {
                quit: presses.quit,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                ..Presses::default()
            };
        }

        // The welcome hides the home folder: keys that act on its items
        // would act on files nobody sees.
        if self.welcome_shown() {
            presses = Presses {
                quit: presses.quit,
                find: presses.find,
                find_local: presses.find_local,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                go_to_path: presses.go_to_path,
                view_slot: presses.view_slot,
                ..Presses::default()
            };
        }

        // Compare panes and Find duplicates: Escape goes back to the
        // folder; Ctrl+Z still undoes what was done from them.
        if self.w.compare.is_some() || self.w.dupes.is_some() {
            if presses.escape > 0 && self.w.chrome.search.is_empty() {
                self.w.compare = None;
                self.w.dupes = None;
            }
            presses = Presses {
                quit: presses.quit,
                find: presses.find,
                find_local: presses.find_local,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                undo: presses.undo,
                redo: presses.redo,
                split: presses.split,
                ..Presses::default()
            };
        }

        // An unmounted disk has nothing to act on: Enter mounts it, Backspace
        // and Escape go back to the folder under it.
        if self.unmounted_disk().is_some() {
            if presses.enter + presses.open > 0 {
                self.mount_shown();
            }
            if presses.parent + presses.back > 0 || (presses.escape > 0 && self.w.chrome.search.is_empty()) {
                self.w.unmounted = None;
            }
            presses = Presses {
                quit: presses.quit,
                find: presses.find,
                find_local: presses.find_local,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                go_to_path: presses.go_to_path,
                ..Presses::default()
            };
        }

        // In the trash the keys pick a deleted item and take it out: Ctrl+Z
        // restores it, Delete asks before deleting it for good.
        if self.in_trash() {
            for delta in std::iter::repeat_n(-1, presses.up + presses.extend_up)
                .chain(std::iter::repeat_n(1, presses.down + presses.extend_down))
            {
                self.w.trash_place.step(delta);
            }
            if presses.quicklook > 0 {
                self.trash_look();
            }
            if presses.undo > 0 {
                self.restore_trashed();
            }
            // Everything in the trash is deleted for good: both keys ask.
            if presses.trash + presses.purge > 0 {
                self.ask_purge();
            }
            if presses.escape > 0 && self.w.chrome.search.is_empty() {
                self.w.trash_place.selected = None;
            }
            // Up from the trash leads back where it was opened from, never
            // into its inner folders.
            if presses.parent > 0 {
                if self.w.tabs[self.w.active].history.can_back() {
                    self.walk_history(true, ctx);
                } else {
                    self.navigate_to(home(), ctx);
                }
            }
            presses = Presses {
                quit: presses.quit,
                find: presses.find,
                find_local: presses.find_local,
                new_tab: presses.new_tab,
                reopen_tab: presses.reopen_tab,
                new_window: presses.new_window,
                close_tab: presses.close_tab,
                next_tab: presses.next_tab,
                prev_tab: presses.prev_tab,
                go_to_path: presses.go_to_path,
                toggle_hidden: presses.toggle_hidden,
                back: presses.back,
                forward: presses.forward,
                ..Presses::default()
            };
        }

        if !folder_keys {
            typed.clear();
            presses.select_pattern = 0;
            presses.invert = 0;
        }
        if !typed.is_empty() {
            self.find_typed(&typed);
        }
        if presses.select_pattern > 0 {
            self.open_select_pattern();
        }
        if presses.invert > 0 {
            self.invert_selection();
        }

        if presses.quit > 0 {
            self.quit(ctx);
            return;
        }
        if settings_key > 0 {
            self.open_settings();
            return;
        }
        if presses.find_local > 0 {
            self.w.search_here = true;
            self.w.chrome.search_focus = true;
        } else if presses.find > 0 {
            if self.w.chrome.search.trim().is_empty() && !self.focus_indexed() {
                self.w.search_here = true;
            }
            self.w.chrome.search_focus = true;
        }
        if let Some(&view) = presses.view_slot.checked_sub(1).and_then(|i| self.w.chrome.views.get(i)) {
            self.set_view(view);
        }
        if presses.zoom_reset {
            self.zoom_items(None);
        } else if presses.zoom != 0 {
            self.zoom_items(Some(presses.zoom));
        }
        if presses.quicklook > 0 {
            self.open_quicklook();
        }
        if presses.info > 0 {
            self.show_info();
        }
        if presses.toggle_pane > 0 {
            self.toggle_pane();
        }
        if presses.undo > 0 {
            self.undo();
        }
        if presses.redo > 0 {
            self.redo();
        }
        if presses.shortcut > 0 {
            self.create_shortcuts(self.selected_paths());
        }
        if presses.toggle_hidden > 0 {
            self.config.show_hidden = !self.columns().show_hidden;
            self.service.save_config(self.config.clone());
            self.reload();
        }
        if presses.new_tab > 0 {
            self.new_tab();
        }
        if presses.reopen_tab > 0 {
            self.reopen_closed_tab();
        }
        if presses.new_window > 0 {
            self.new_window(None, ctx);
        }
        if presses.close_tab > 0 {
            self.close_tab();
        }
        if presses.next_tab > 0 && self.w.tabs.len() > 1 {
            self.select_tab((self.w.active + 1) % self.w.tabs.len());
        }
        if presses.prev_tab > 0 && self.w.tabs.len() > 1 {
            self.select_tab((self.w.active + self.w.tabs.len() - 1) % self.w.tabs.len());
        }
        if presses.go_to_path > 0 {
            let focus = self.focus_dir();
            self.open_path_box(&focus);
        }
        if presses.cycle_sort > 0 {
            let (_, key, order) = self.view_for(&self.focus_dir());
            self.set_sort(key.next(), order);
        }
        if presses.flip_sort > 0 {
            let (_, key, order) = self.view_for(&self.focus_dir());
            self.set_sort(key, order.flipped());
        }
        if presses.copy > 0 {
            self.copy_selection(false);
        }
        if presses.cut > 0 {
            self.copy_selection(true);
        }
        if presses.paste > 0 {
            self.service.clipboard_read(self.w.viewport, self.w.tabs[self.w.active].id, self.focus_dir());
        }
        if presses.split > 0 {
            self.toggle_split();
        }
        if (presses.switch_pane + pane_switches) % 2 == 1 {
            self.switch_pane();
        }
        if presses.rename > 0 && !self.start_rename_many() {
            if let Some(path) = self.selection() {
                self.start_rename(path);
            }
        }
        if presses.new_folder > 0 {
            self.create_folder();
        }
        if presses.trash > 0 {
            let paths = self.selected_paths();
            if !paths.is_empty() {
                self.start_op(OpRequest::Trash { paths }, false);
            }
        }
        if presses.purge > 0 {
            self.ask_delete(self.selected_paths());
        }
        if presses.duplicate > 0 {
            let paths = self.selected_paths();
            if !paths.is_empty() {
                self.start_op(OpRequest::Duplicate { paths }, false);
            }
        }
        if presses.group > 0 {
            self.ask_group(self.selected_paths());
        }
        for _ in 0..presses.back {
            self.walk_history(true, ctx);
        }
        for _ in 0..presses.forward {
            self.walk_history(false, ctx);
        }
        if presses.open_tab > 0 {
            let selection = self.selection();
            self.apply_menu(MenuAction::OpenInNewTab, selection, ctx);
        }

        for _ in 0..presses.parent {
            let tab = &self.w.tabs[self.w.active];
            let pending = tab.pending_directory(self.w.pending_path.as_ref());
            if pending.is_none() && self.columns().stack.len() > 1 {
                self.columns_mut().collapse();
            } else if let Some(parent) = tab.parent_target(pending) {
                self.navigate_to(parent, ctx);
            }
        }
        if presses.select_all > 0 {
            let tab = &mut self.w.tabs[self.w.active];
            tab.sync_selection();
            let (_, cursor, entries) = tab.focus();
            let count = entries.map(|e| e.len()).unwrap_or(0);
            let cursor = tab.selection.all(count, cursor);
            tab.set_cursor(cursor);
        }
        for delta in std::iter::repeat_n(-1, presses.extend_up).chain(std::iter::repeat_n(1, presses.extend_down)) {
            let tab = &mut self.w.tabs[self.w.active];
            tab.sync_selection();
            if tab.columns.move_selection(delta) {
                let (_, cursor, _) = tab.focus();
                if let Some(index) = cursor {
                    tab.selection.extend_to(index);
                }
            }
        }
        if matches!(self.w.chrome.view, ViewMode::Icons | ViewMode::Gallery) {
            // Side by side, as in Recents: only columns and lists go in and out of folders.
            presses.up += std::mem::take(&mut presses.left);
            presses.down += std::mem::take(&mut presses.right);
        }
        for _ in 0..presses.up {
            self.columns_mut().move_selection(-1);
        }
        for _ in 0..presses.down {
            self.columns_mut().move_selection(1);
        }
        if presses.up + presses.down > 0 {
            // A plain arrow leaves one item selected.
            let tab = &mut self.w.tabs[self.w.active];
            let dir = tab.columns.focus_path();
            let cursor = tab.columns.stack.last().and_then(|c| c.selected);
            tab.selection.reset(dir, cursor);
        }
        for _ in 0..presses.right {
            self.columns_mut().expand_selection();
        }
        for _ in 0..presses.left {
            self.columns_mut().collapse();
        }
        for _ in 0..presses.escape {
            if !self.w.chrome.search.is_empty() || self.w.recent_home.is_some() {
                self.clear_results();
            } else if self.w.tag_filter.is_some() {
                self.leave_tag_filter();
            } else if self.picker.is_some() {
                // An open menu takes this Escape for itself.
                if !egui::Popup::is_any_open(ctx) {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            } else {
                if !egui::Popup::is_any_open(ctx) {
                    self.cancel_cut();
                }
                if let Some(column) = self.columns_mut().stack.last_mut() {
                    column.selected = None;
                }
            }
        }
        for _ in 0..presses.enter + presses.open {
            if self.in_results() {
                if let Some(index) = self.w.search_selected {
                    self.open_search_hit(index, ctx);
                }
                continue;
            }
            let Some(entry) = self.columns().stack.last().and_then(|c| c.selected_entry()).cloned()
            else {
                continue;
            };
            self.open_path(&entry.path, ctx);
        }

        self.sync_sidebar_selection();
    }

    /// Adds `typed` to what was typed in the last second and selects the
    /// first item whose name starts with it.
    pub(super) fn find_typed(&mut self, typed: &str) {
        let mut text = match self.w.type_ahead.take() {
            Some((text, at)) if at.elapsed() < TYPE_AHEAD_TTL => text,
            _ => String::new(),
        };
        text.push_str(typed);
        let tab = &mut self.w.tabs[self.w.active];
        let (dir, _, entries) = tab.focus();
        let dir = dir.to_path_buf();
        let found = entries.and_then(|entries| {
            entries.iter().position(|e| qk_core::name_starts_with(&e.name.to_string_lossy(), &text))
        });
        if let Some(index) = found {
            tab.set_cursor(Some(index));
            tab.selection.reset(&dir, Some(index));
        }
        self.w.type_ahead = Some((text, Instant::now()));
    }

    pub(super) fn open_select_pattern(&mut self) {
        let tab = &mut self.w.tabs[self.w.active];
        tab.sync_selection();
        let (_, cursor, entries) = tab.focus();
        let total = entries.map_or(0, |e| e.len());
        let path_of = |i: usize| entries.and_then(|e| e.get(i)).map(|e| e.path.clone());
        let before = tab.marked().iter().filter_map(|&i| path_of(i)).collect();
        let cursor = cursor.and_then(path_of);
        self.w.select_pattern = Some((qk_ui::select_pattern::SelectPattern::new(total), before, cursor));
    }

    /// Where `paths` sit in the focused folder now.
    pub(super) fn indices_of(&self, paths: &[PathBuf], cursor: Option<&PathBuf>) -> (BTreeSet<usize>, Option<usize>) {
        let (_, _, entries) = self.w.tabs[self.w.active].focus();
        let Some(entries) = entries else { return (BTreeSet::new(), None) };
        let at = |path: &PathBuf| entries.iter().position(|e| &e.path == path);
        (paths.iter().filter_map(at).collect(), cursor.and_then(at))
    }

    /// Selects exactly `items` in the focused folder.
    pub(super) fn select_items(&mut self, items: BTreeSet<usize>, cursor: Option<usize>) {
        let tab = &mut self.w.tabs[self.w.active];
        let dir = tab.columns.focus_path().to_path_buf();
        let cursor = tab.selection.set(&dir, items, cursor);
        tab.set_cursor(cursor);
    }

    /// The indices of the focused folder whose names `pattern` picks.
    pub(super) fn matching(&self, pattern: &str) -> BTreeSet<usize> {
        let filter = qk_core::picker::select_filter(pattern);
        let (_, _, entries) = self.w.tabs[self.w.active].focus();
        entries
            .map(|entries| {
                entries.iter().enumerate().filter(|(_, e)| qk_core::picker::matches(&filter, &e.name, None)).map(|(i, _)| i).collect()
            })
            .unwrap_or_default()
    }

    /// Ctrl+Shift+I: every item not selected, and none that was.
    pub(super) fn invert_selection(&mut self) {
        let tab = &mut self.w.tabs[self.w.active];
        tab.sync_selection();
        let (_, _, entries) = tab.focus();
        let total = entries.map_or(0, |e| e.len());
        let marked = tab.marked().into_owned();
        let items: BTreeSet<usize> = (0..total).filter(|i| !marked.contains(i)).collect();
        self.select_items(items, None);
    }

    /// F6 / Shift+F6: cycles keyboard focus across sidebar -> main view -> pane/split -> toolbar search.
    pub(super) fn cycle_focus_region(&mut self, ctx: &egui::Context, reverse: bool) {
        let count = 4usize;
        self.w.focus_region = if reverse {
            (self.w.focus_region + count - 1) % count
        } else {
            (self.w.focus_region + 1) % count
        };
        let search_id = qk_ui::chrome::search_field_id(ctx);
        match self.w.focus_region {
            0 => {
                ctx.memory_mut(|m| m.surrender_focus(search_id));
                self.notify(tr!("Focus: sidebar", "Foco: barra lateral"));
            }
            1 => {
                ctx.memory_mut(|m| m.surrender_focus(search_id));
                self.notify(tr!("Focus: file list", "Foco: lista de arquivos"));
            }
            2 => {
                ctx.memory_mut(|m| m.surrender_focus(search_id));
                if self.w.tabs[self.w.active].split.is_some() {
                    self.switch_pane();
                } else {
                    self.w.pane_hidden = false;
                    self.notify(tr!("Focus: side panel", "Foco: painel lateral"));
                }
            }
            _ => {
                self.w.chrome.search_focus = true;
            }
        }
    }

    pub(super) fn palette_commands(&self) -> Vec<qk_ui::palette_modal::PaletteCommand> {
        let sc = |label: &str, default: &str| {
            self.config.keybindings.get(label).cloned().unwrap_or_else(|| default.to_string())
        };
        let cmd = |id: &str, label: &str, shortcut: String| qk_ui::palette_modal::PaletteCommand {
            id: id.into(),
            label: label.into(),
            shortcut,
        };
        vec![
            cmd("search", tr!("Search", "Buscar"), sc("Search", "Ctrl+F")),
            cmd("server", tr!("Connect to server", "Conectar a servidor"), sc("Connect to server", "Ctrl+K")),
            cmd("goto", tr!("Go to folder", "Ir para pasta"), sc("Go to folder", "Ctrl+L")),
            cmd("new_folder", tr!("New folder", "Nova pasta"), sc("New folder", "Ctrl+Shift+N")),
            cmd("new_tab", tr!("New tab", "Nova aba"), sc("New tab", "Ctrl+T")),
            cmd("new_window", tr!("New window", "Nova janela"), sc("New window", "Ctrl+N")),
            cmd("toggle_hidden", tr!("Toggle hidden files", "Alternar arquivos ocultos"), sc("Hidden files", "Ctrl+H")),
            cmd("toggle_split", tr!("Split pane", "Dividir painel"), "F3".into()),
            cmd("toggle_pane", tr!("Toggle preview panel", "Alternar painel de prévia"), "Alt+P".into()),
            cmd("compare", tr!("Compare panes", "Comparar painéis"), String::new()),
            cmd("dupes", tr!("Find duplicates", "Procurar duplicados"), String::new()),
            cmd("quicklook", "Quick Look", sc("Quick Look", tr!("Space", "Espaço"))),
            cmd("info", tr!("Info", "Informações"), sc("Info", "Ctrl+I")),
            cmd("undo", tr!("Undo", "Desfazer"), sc("Undo", "Ctrl+Z")),
            cmd("settings", tr!("Settings", "Configurações"), sc("Settings", "Ctrl+,")),
            cmd("view_columns", tr!("View: Columns", "Vista: Colunas"), "Ctrl+1".into()),
            cmd("view_list", tr!("View: List", "Vista: Lista"), "Ctrl+2".into()),
            cmd("view_icons", tr!("View: Icons", "Vista: Ícones"), "Ctrl+3".into()),
            cmd("view_gallery", tr!("View: Gallery", "Vista: Galeria"), "Ctrl+4".into()),
            cmd("refresh", tr!("Refresh folder", "Atualizar pasta"), String::new()),
        ]
    }

    pub(super) fn run_palette_command(&mut self, id: &str, ctx: &egui::Context) {
        match id {
            "search" => self.w.chrome.search_focus = true,
            "server" => self.ask_server(),
            "goto" => {
                let focus = self.focus_dir();
                self.open_path_box(&focus);
            }
            "new_folder" => self.apply_menu(MenuAction::NewFolder, self.selection(), ctx),
            "new_tab" => self.new_tab(),
            "new_window" => self.new_window(None, ctx),
            "toggle_hidden" => self.apply_menu(MenuAction::ToggleHidden, self.selection(), ctx),
            "toggle_split" => self.toggle_split(),
            "toggle_pane" => self.w.pane_hidden = !self.w.pane_hidden,
            "compare" => self.open_compare(ctx),
            "dupes" => self.open_dupes(None, ctx),
            "quicklook" => self.open_quicklook(),
            "info" => self.apply_menu(MenuAction::Info, self.selection(), ctx),
            "undo" => self.undo(),
            "settings" => self.open_settings(),
            "view_columns" => self.set_view(ViewMode::Columns),
            "view_list" => self.set_view(ViewMode::List),
            "view_icons" => self.set_view(ViewMode::Icons),
            "view_gallery" => self.set_view(ViewMode::Gallery),
            "refresh" => self.reload(),
            _ => {}
        }
    }

    fn is_rebound(&self, label: &str) -> bool {
        let Some(spec) = self.config.keybindings.get(label) else { return false };
        let Some(custom) = qk_core::keybindings::parse(spec) else { return false };
        let default = qk_core::keybindings::default_binding(label)
            .and_then(|d| qk_core::keybindings::parse(&d));
        Some(custom) != default
    }

    /// Fires any user-customized binding defined in `config.keybindings` with
    /// exact modifier matching, respecting current view mode guards.
    pub(super) fn handle_custom_keybindings(&mut self, ctx: &egui::Context, folder_keys: bool) -> bool {
        if self.config.keybindings.is_empty() || ctx.memory(|m| m.focused().is_some()) {
            return false;
        }
        let entries: Vec<(String, String)> = self
            .config
            .keybindings
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (action_label, spec) in entries {
            // A name typed wrong in the file takes no key away.
            if qk_core::keybindings::default_binding(&action_label).is_none() {
                continue;
            }
            let Some(binding) = qk_core::keybindings::parse(&spec) else { continue };
            let Some(key) = egui_key_from_canonical(&binding.key) else { continue };
            let allowed = if matches!(
                action_label.as_str(),
                "Search" | "New tab" | "New window" | "Settings" | "Undo" | "Go to folder" | "Connect to server"
            ) {
                !self.settings_open() || matches!(action_label.as_str(), "New tab" | "New window")
            } else {
                folder_keys
            };
            if !allowed {
                continue;
            }
            if take_chord(ctx, &binding, key).is_none() {
                continue;
            }
            match action_label.as_str() {
                "Search" => {
                    if self.w.chrome.search.trim().is_empty() && !self.focus_indexed() {
                        self.w.search_here = true;
                    }
                    self.w.chrome.search_focus = true;
                }
                "Connect to server" => self.ask_server(),
                "Quick Look" => self.open_quicklook(),
                "Go to folder" => {
                    let focus = self.focus_dir();
                    self.open_path_box(&focus);
                }
                "Back" => self.walk_history(true, ctx),
                "Forward" => self.walk_history(false, ctx),
                "Parent folder" => {
                    let tab = &self.w.tabs[self.w.active];
                    let pending = tab.pending_directory(self.w.pending_path.as_ref());
                    if pending.is_none() && self.columns().stack.len() > 1 {
                        self.columns_mut().collapse();
                    } else if let Some(parent) = tab.parent_target(pending) {
                        self.navigate_to(parent, ctx);
                    }
                }
                "Open" => {
                    if let Some(entry) = self.columns().stack.last().and_then(|c| c.selected_entry()).cloned() {
                        self.open_path(&entry.path, ctx);
                    }
                }
                "Open in new tab" => {
                    let selection = self.selection();
                    self.apply_menu(MenuAction::OpenInNewTab, selection, ctx);
                }
                "New folder" => self.apply_menu(MenuAction::NewFolder, self.selection(), ctx),
                "Group into folder" => self.ask_group(self.selected_paths()),
                "Rename" => self.apply_menu(MenuAction::Rename, self.selection(), ctx),
                "Duplicate" => self.apply_menu(MenuAction::Duplicate, self.selection(), ctx),
                "Delete permanently" => self.ask_delete(self.selected_paths()),
                "Info" => self.apply_menu(MenuAction::Info, self.selection(), ctx),
                "Undo" => self.undo(),
                "Hidden files" => self.apply_menu(MenuAction::ToggleHidden, self.selection(), ctx),
                "New tab" => self.new_tab(),
                "New window" => self.new_window(None, ctx),
                "Settings" => self.open_settings(),
                _ => continue,
            }
            return true;
        }
        false
    }

    /// Runs the custom action whose chord was pressed, on the selection. The
    /// app's own shortcuts win over a chord written by hand in the config.
    fn handle_action_keys(&mut self, ctx: &egui::Context) -> bool {
        if !ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))) {
            return false;
        }
        for index in 0..self.config.actions.len() {
            let Some(chord) = self.config.actions[index].shortcut.as_deref().and_then(qk_core::keybindings::parse) else { continue };
            let Some(key) = egui_key_from_canonical(&chord.key) else { continue };
            let asking = qk_core::keybindings::Asking::Action(Some(index));
            if !chord.suits_an_action() || qk_core::keybindings::taken_by(&chord, &self.config, asking).is_some() {
                continue;
            }
            match take_chord(ctx, &chord, key) {
                Some(false) => self.run_action(index, None),
                // Held down: one press starts one program.
                Some(true) => {}
                None => continue,
            }
            return true;
        }
        false
    }

}

/// Takes a press of `chord` out of this frame's events: `Some(repeat)` if
/// there was one.
pub(super) fn take_chord(ctx: &egui::Context, chord: &qk_core::keybindings::KeyBinding, chord_key: Key) -> Option<bool> {
    ctx.input_mut(|i| {
        let (index, repeat) = i.events.iter().enumerate().find_map(|(index, event)| match event {
            egui::Event::Key { key, pressed: true, repeat, modifiers: m, .. }
                if *key == chord_key && chord.matches_modifiers(m.ctrl, m.shift, m.alt, m.mac_cmd || (m.command && !m.ctrl)) =>
            {
                Some((index, *repeat))
            }
            _ => None,
        })?;
        i.events.remove(index);
        Some(repeat)
    })
}

/// H, J, K and L turned into ←, ↓, ↑ and →, their text dropped so it finds no
/// file by name. With a preview open, L keeps its own job: the loop.
pub(super) fn arrows_for_letters(events: &mut Vec<egui::Event>, previewing: bool) {
    let arrow = |key: Key| match key {
        Key::H => Some(Key::ArrowLeft),
        Key::J => Some(Key::ArrowDown),
        Key::K => Some(Key::ArrowUp),
        Key::L if !previewing => Some(Key::ArrowRight),
        _ => None,
    };
    events.retain_mut(|event| match event {
        egui::Event::Key { key, physical_key, modifiers, .. } if !(modifiers.ctrl || modifiers.alt || modifiers.command) => {
            if let Some(to) = arrow(*key) {
                (*key, *physical_key) = (to, Some(to));
            }
            true
        }
        egui::Event::Text(text) => !matches!(Key::from_name(&text.to_uppercase()), Some(key) if arrow(key).is_some()),
        _ => true,
    });
}

fn egui_key_from_canonical(canonical: &str) -> Option<Key> {
    match canonical {
        "Space" => Some(Key::Space),
        "Enter" => Some(Key::Enter),
        "Tab" => Some(Key::Tab),
        "Backspace" => Some(Key::Backspace),
        "Escape" => Some(Key::Escape),
        "Delete" => Some(Key::Delete),
        "Insert" => Some(Key::Insert),
        "Home" => Some(Key::Home),
        "End" => Some(Key::End),
        "PageUp" => Some(Key::PageUp),
        "PageDown" => Some(Key::PageDown),
        "ArrowUp" => Some(Key::ArrowUp),
        "ArrowDown" => Some(Key::ArrowDown),
        "ArrowLeft" => Some(Key::ArrowLeft),
        "ArrowRight" => Some(Key::ArrowRight),
        "," => Some(Key::Comma),
        "." => Some(Key::Period),
        "/" => Some(Key::Slash),
        ";" => Some(Key::Semicolon),
        "'" => Some(Key::Quote),
        "[" => Some(Key::OpenBracket),
        "]" => Some(Key::CloseBracket),
        "\\" => Some(Key::Backslash),
        "-" => Some(Key::Minus),
        "=" => Some(Key::Equals),
        "+" => Some(Key::Plus),
        "`" => Some(Key::Backtick),
        other => Key::from_name(other),
    }
}

