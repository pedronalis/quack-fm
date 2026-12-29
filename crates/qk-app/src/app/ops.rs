use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;


use qk_core::actions::{Action, FileClass};
use qk_core::{
    ConflictPolicy, Entry,
    OpRequest,
};
use qk_ui::{
    ConflictDecision, ConflictDialogView, MenuAction, PaneTab,
    ProgressView, Section, status_bar,
};

use crate::service::DiskRequest;
use crate::trash_place::Confirm;

use super::QuackApp;
use super::state::*;
use super::search::*;

impl QuackApp {
    // --- operations ------------------------------------------------------

    /// Items let go on a folder move there; with Ctrl held, a copy goes.
    /// Items already in that folder stay where they are.
    pub(super) fn drop_items(&mut self, dropped: qk_ui::dnd::Dropped, ctx: &egui::Context) {
        let target = dropped.target;
        let sources: Vec<PathBuf> =
            dropped.paths.into_iter().filter(|p| p.parent() != Some(target.as_path())).collect();
        if sources.is_empty() || !qk_ui::dnd::takes(&target, &sources) {
            return;
        }
        let copy = ctx.input(|i| i.modifiers.ctrl || i.modifiers.command);
        let request = if copy {
            OpRequest::Copy { sources, dest_dir: target }
        } else {
            OpRequest::Move { sources, dest_dir: target }
        };
        self.start_op(request, false);
    }

    /// A quick action from the item menu: on the clicked file, or on the
    /// marked ones of its kind when it is marked (folders never).
    pub(super) fn run_quick_action(&mut self, action: Action, path: Option<&Path>) {
        let Some(path) = path else { return };
        let Some(class) = FileClass::of_path(path) else { return };
        let marked = self.w.tabs[self.w.active].marked_entries();
        let inputs: Vec<PathBuf> = if marked.iter().any(|entry| entry.path == path) {
            marked
                .into_iter()
                .filter(|entry| !entry.is_dir() && FileClass::of_path(&entry.path) == Some(class))
                .map(|entry| entry.path.clone())
                .collect()
        } else {
            vec![path.to_path_buf()]
        };
        if !inputs.is_empty() {
            self.start_op(OpRequest::Action { action, inputs }, false);
        }
    }

    pub(super) fn should_verify(&self, request: &OpRequest) -> bool {
        self.config.verify_copies
            && matches!(
                request,
                OpRequest::Copy { .. } | OpRequest::Move { .. } | OpRequest::Duplicate { .. }
            )
    }

    /// Runs with `Ask`: the worker checks for conflicts and answers with the
    /// list when there are any, so the UI never stats the destination.
    pub(super) fn start_op(&mut self, request: OpRequest, verify: bool) {
        // Something new was done: what was undone before cannot come back on top of it.
        self.w.message = None;
        self.redo.clear();
        self.stale_undos = self.undos_in_flight;
        let verify = verify || self.should_verify(&request);
        self.run_op(request, ConflictPolicy::Ask, verify);
    }

    /// Runs the last undone operation again, as it was asked.
    pub(super) fn redo(&mut self) {
        self.w.toast = None;
        self.w.message = None;
        match self.redo.pop() {
            Some(request) => {
                self.stale_undos = self.undos_in_flight;
                let verify = self.should_verify(&request);
                self.run_op(request, ConflictPolicy::Ask, verify);
            }
            None => self.notify(tr!("Nothing to redo", "Nada para refazer")),
        }
    }

    /// A new file in the focused folder; its name opens for editing once listed.
    pub(super) fn create_file(&mut self, name: std::ffi::OsString, template: Option<PathBuf>) {
        let parent = self.focus_dir();
        self.start_op(OpRequest::CreateFile { parent, name, template }, false);
    }

    /// A link to each item, in the folder of the first one.
    pub(super) fn create_shortcuts(&mut self, targets: Vec<PathBuf>) {
        let Some(dir) = targets.first().and_then(|p| p.parent()).map(Path::to_path_buf) else {
            self.notify(tr!("Nothing selected", "Nada selecionado"));
            return;
        };
        self.start_op(OpRequest::Symlink { targets, dir }, false);
    }

    pub(super) fn run_op(&mut self, request: OpRequest, policy: ConflictPolicy, verify: bool) {
        let view_of = request.clone();
        let handle = self.service.run_op(request, policy, verify);
        self.ops.running.push(RunningOp::new(handle, &view_of, verify));
    }

    /// Shows the next operation waiting on a conflict, once the dialog is free.
    pub(super) fn next_conflict(&mut self) {
        if self.ops.dialog.is_some() {
            return;
        }
        if let Some((request, verify, conflicts)) = self.ops.waiting.pop_front() {
            self.ops.dialog = Some(ConflictDialogView::new(conflicts, request.verb()));
            self.ops.pending = Some((request, verify));
        }
    }

    /// The close button of a panel row: stops the operation, or only its check.
    pub(super) fn close_op_row(&mut self, row: OpRow) {
        match row {
            OpRow::Op(id) => {
                if let Some(op) = self.ops.running.iter_mut().find(|op| op.handle.id == id) {
                    op.handle.cancel.store(true, Ordering::Relaxed);
                    op.cancelled = true;
                }
                self.notify(tr!("Canceling…", "Cancelando…"));
            }
            OpRow::Verify(id) => {
                if let Some(op) = self.ops.running.iter_mut().find(|op| op.handle.id == id) {
                    op.handle.verify.store(false, Ordering::Relaxed);
                    op.verifying = false;
                }
            }
        }
    }

    /// Runs the paused operation with the dialog's answers. Different answers
    /// per item split a copy or move into one run per answer.
    pub(super) fn resolve_conflict(&mut self, last: ConflictDecision) {
        let Some((request, verify)) = self.ops.pending.take() else { return };
        let Some(dialog) = self.ops.dialog.take() else { return };
        if last == ConflictDecision::Cancel {
            self.notify(tr!("Operation canceled", "Operação cancelada"));
        } else {
            for (request, policy) in split_by_decision(request, &dialog) {
                self.run_op(request, policy, verify);
            }
        }
        self.next_conflict();
    }

    pub(super) fn write_clipboard(&mut self, paths: Vec<PathBuf>, cut: bool) {
        self.clipboard_cut = cut;
        self.clipboard_count = paths.len();
        self.clipboard_gen = self.wayland.as_ref().map(|w| w.clipboard_gen());
        self.cut = cut.then(|| PendingCut {
            paths: std::sync::Arc::new(paths.iter().cloned().collect()),
            events: self.clipboard_gen.unwrap_or_default(),
            seen: false,
        });
        self.service.clipboard_write(paths, cut);
    }

    /// Gives up a cut: the files stay where they are and nothing pastes.
    pub(super) fn cancel_cut(&mut self) {
        if self.cut.take().is_some() {
            self.clipboard_count = 0;
            self.w.message = None;
            self.service.clipboard_write_text(String::new());
        }
    }

    pub(super) fn copy_selection(&mut self, cut: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            self.notify(tr!("Nothing selected", "Nada selecionado"));
            return;
        }
        self.write_clipboard(paths, cut);
    }

    pub(super) fn undo(&mut self) {
        self.w.toast = None;
        self.undos_in_flight += 1;
        self.service.undo();
    }

    pub(super) fn open_path(&mut self, path: &Path, _ctx: &egui::Context) {
        self.check_path(path.to_path_buf(), PathIntent::Open);
    }

    pub(super) fn open_with_default(&mut self, path: &Path) {
        self.launch(crate::apps::AppRequest::Default(path.to_path_buf()));
    }

    /// Every way of opening a file in an app ends here. In the picker none
    /// launches anything: the file opened is the answer.
    pub(super) fn launch(&mut self, request: crate::apps::AppRequest) {
        if self.picker.is_none() {
            self.service.apps(request);
            return;
        }
        match request {
            crate::apps::AppRequest::Default(path) => self.pick_file(&path),
            crate::apps::AppRequest::Open { paths, .. } => {
                if let Some(path) = paths.first() {
                    self.pick_file(path);
                }
            }
            crate::apps::AppRequest::Picker { .. } => {}
            menu @ (crate::apps::AppRequest::Menu(_) | crate::apps::AppRequest::Templates) => self.service.apps(menu),
        }
    }

    // --- file picker -------------------------------------------------------

    /// What the picker would answer with: the marked items, or the selected one.
    pub(super) fn picked(&self) -> Vec<Entry> {
        if self.in_recent() {
            let marked = self.recent_marked_entries();
            if marked.len() > 1 {
                return marked.into_iter().cloned().collect();
            }
            return self.recent_entry().cloned().into_iter().collect();
        }
        if self.in_results() {
            return self.w.search_selected.and_then(|i| self.w.search_hits.get(i)).map(hit_entry).into_iter().collect();
        }
        let marked = self.w.tabs[self.w.active].marked_entries();
        if marked.len() > 1 {
            return marked.into_iter().cloned().collect();
        }
        self.columns().selected_entry().cloned().into_iter().collect()
    }

    /// The folder the picker answers with or saves into: the selected
    /// folder, or the one shown. Over results, a file stands for its folder
    /// only when saving; the folder hidden behind them never counts.
    pub(super) fn picker_dir(&self, storing: bool) -> Option<PathBuf> {
        if self.in_results() {
            let (path, dir) = match self.recent_entry() {
                Some(entry) => (&entry.path, entry.is_dir()),
                None => self.w.search_selected.and_then(|i| self.w.search_hits.get(i)).map(|hit| (&hit.path, hit.kind.is_dir()))?,
            };
            if dir {
                return Some(path.clone());
            }
            return if storing { path.parent().map(Path::to_path_buf) } else { None };
        }
        match self.picked().as_slice() {
            [entry] if entry.is_dir() => Some(entry.path.clone()),
            _ => Some(self.focus_dir()),
        }
    }

    /// A file opened in the picker: opening answers with it (and the other
    /// marked files); saving takes its name and asks before replacing it.
    pub(super) fn pick_file(&mut self, path: &Path) {
        let picked = self.picked();
        let Some(session) = &mut self.picker else { return };
        if session.saving() {
            let (Some(name), Some(dir)) = (path.file_name().and_then(|n| n.to_str()), path.parent()) else { return };
            session.name = name.to_string();
            session.named_from = Some(path.to_path_buf());
            session.save_in(dir.to_path_buf());
            return;
        }
        if session.wants_folder() {
            return;
        }
        let files: Vec<PathBuf> = picked.into_iter().filter(|e| !e.is_dir()).map(|e| e.path).collect();
        let paths = if session.request.multiple && files.iter().any(|p| p == path) { files } else { vec![path.to_path_buf()] };
        session.open(paths);
    }

    pub(super) fn picker_accept(&mut self, ctx: &egui::Context) {
        let picked = self.picked();
        let storing = self.picker.as_ref().is_some_and(crate::picker::Session::storing);
        let dir = self.picker_dir(storing);
        let Some(session) = &mut self.picker else { return };
        if let Some((paths, _)) = session.confirm.take() {
            session.finish(paths);
            return;
        }
        if session.storing() || session.request.directory {
            let Some(dir) = dir else { return };
            if session.storing() { session.save_in(dir) } else { session.open(vec![dir]) }
            return;
        }
        let mut files: Vec<PathBuf> = picked.iter().filter(|e| !e.is_dir()).map(|e| e.path.clone()).collect();
        if files.is_empty() {
            // A folder selected: Open goes into it.
            if let Some(folder) = picked.iter().find(|e| e.is_dir()) {
                let folder = folder.path.clone();
                self.open_path(&folder, ctx);
            }
            return;
        }
        if !session.request.multiple {
            files.truncate(1);
        }
        session.open(files);
    }

    pub(super) fn open_terminal(&mut self, dir: &Path) {
        self.service.open_terminal(dir.to_path_buf());
    }

    // --- menus -----------------------------------------------------------

    pub(super) fn apply_menu(&mut self, action: MenuAction, path: Option<PathBuf>, ctx: &egui::Context) {
        if action == MenuAction::ConnectServer { self.ask_server(); return; }
        // The trash's inner folder is never acted on directly: only what keeps
        // the window going works there, and the trash's own actions.
        if self.in_trash() {
            match action {
                MenuAction::SetView(_) | MenuAction::ToggleHidden | MenuAction::NewTab | MenuAction::GoToPath => {}
                MenuAction::QuickLook => return self.trash_look(),
                MenuAction::Undo => return self.restore_trashed(),
                MenuAction::Settings => return self.open_settings(),
                MenuAction::DeletePermanently | MenuAction::MoveToTrash => return self.ask_purge(),
                MenuAction::Refresh => return self.service.list_trash(),
                _ => return,
            }
        }
        // Recents opens, copies, hides and trashes; nothing files into it.
        if self.in_recent() {
            match action {
                MenuAction::Open => {
                    let index = path.and_then(|path| self.w.recent_entries.iter().position(|e| e.path == path));
                    if let Some(index) = index {
                        self.open_recent(index, ctx);
                    }
                    return;
                }
                MenuAction::CopyPath => {
                    let paths = self.targets(path.as_deref());
                    let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
                    ctx.copy_text(text.clone());
                    match paths.len() {
                        0 => {}
                        1 => self.notify(trf!("Path copied: {text}", "Caminho copiado: {text}")),
                        n => self.notify(trf!("{n} paths copied", "{n} caminhos copiados")),
                    }
                    return;
                }
                MenuAction::OpenWith(_) | MenuAction::OpenWithOther | MenuAction::QuickLook | MenuAction::RevealInFolder
                | MenuAction::Copy | MenuAction::HideFromRecent | MenuAction::MoveToTrash | MenuAction::SetView(_)
                | MenuAction::ToggleHidden | MenuAction::NewTab | MenuAction::GoToPath | MenuAction::Refresh
                | MenuAction::Undo | MenuAction::Redo | MenuAction::Settings | MenuAction::Info => {}
                _ => return,
            }
        }
        let focus = self.focus_dir();
        let paths = self.targets(path.as_deref());

        match action {
            MenuAction::ConnectServer => self.ask_server(),
            MenuAction::RevealInFolder => {
                if let Some(path) = path {
                    self.reveal_here(path);
                }
            }
            MenuAction::HideFromRecent => self.hide_recent(paths),
            MenuAction::OpenWith(app_id) => self.launch(crate::apps::AppRequest::Open { app_id, paths, always: false }),
            MenuAction::OpenWithOther => {
                if !paths.is_empty() {
                    self.next_app_picker += 1;
                    let id = self.next_app_picker;
                    self.launch(crate::apps::AppRequest::Picker { id, paths: paths.clone() });
                    self.w.app_picker = Some((id, qk_ui::app_picker::AppPicker::new(&paths), paths));
                }
            }
            MenuAction::Open => {
                if let Some(path) = &path {
                    self.open_path(path, ctx);
                }
            }
            MenuAction::NewFolder => self.create_folder(),
            MenuAction::Rename => {
                if paths.len() > 1 && self.start_rename_many() {
                    return;
                }
                if let Some(path) = path {
                    self.start_rename(path);
                }
            }
            MenuAction::MoveToTrash => {
                if !paths.is_empty() {
                    self.start_op(OpRequest::Trash { paths }, false);
                }
            }
            MenuAction::DeletePermanently => self.ask_delete(paths),
            MenuAction::EditSymlinkTarget => {
                if let Some(target_path) = path.as_ref() {
                    let initial = self
                        .columns()
                        .stack
                        .last()
                        .and_then(|c| c.entries())
                        .and_then(|e| e.iter().find(|entry| &entry.path == target_path))
                        .and_then(|e| e.link_target.as_ref())
                        .map(|t| t.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.w.symlink_edit = Some((target_path.clone(), initial, true));
                }
            }
            MenuAction::CopySymlinkTarget => {
                let target = path.as_ref().and_then(|target_path| {
                    self.columns()
                        .stack
                        .last()
                        .and_then(|c| c.entries())
                        .and_then(|e| e.iter().find(|entry| &entry.path == target_path))
                        .and_then(|e| e.link_target.as_ref())
                });
                if let Some(target) = target {
                    ctx.copy_text(target.to_string_lossy().into_owned());
                    self.notify(tr!("Link target copied", "Destino do link copiado"));
                }
            }
            MenuAction::NewFolderWith => self.ask_group(paths),
            MenuAction::Duplicate => {
                if !paths.is_empty() {
                    self.start_op(OpRequest::Duplicate { paths }, false);
                }
            }
            MenuAction::CreateShortcut => self.create_shortcuts(paths),
            MenuAction::Redo => self.redo(),
            MenuAction::NewTextFile => self.create_file(tr!("Untitled.txt", "Sem título.txt").into(), None),
            MenuAction::NewMarkdown => self.create_file(tr!("Untitled.md", "Sem título.md").into(), None),
            MenuAction::NewFromTemplate(template) => {
                let name = template.file_name().unwrap_or_default().to_os_string();
                self.create_file(name, Some(template));
            }
            MenuAction::OpenTemplates(dir) => self.navigate_to(dir, ctx),
            MenuAction::Compress => {
                if let Some(first) = paths.first() {
                    let parent = first.parent().unwrap_or(&focus);
                    let dest = parent.join(qk_core::archives::zip_name(&paths));
                    self.start_op(
                        OpRequest::Compress {
                            sources: paths,
                            dest,
                            options: qk_core::ops::CompressOptions::default(),
                        },
                        false,
                    );
                }
            }
            MenuAction::CompressAs => {
                if let Some(first) = paths.first() {
                    let dest_dir = first.parent().unwrap_or(&focus).to_path_buf();
                    let format = qk_core::ops::ArchiveFormat::Zip;
                    let name = qk_core::archives::archive_name(&paths, format).to_string_lossy().into_owned();
                    self.w.compress_dialog = Some(CompressDialog {
                        sources: paths,
                        dest_dir,
                        name,
                        format,
                        level: 6,
                        password: String::new(),
                        fresh: true,
                    });
                }
            }
            MenuAction::Extract => {
                // Every part of a RAR set extracts the whole set: one part of each is enough.
                // shortcut: by name, so unrelated `X.part1.rar` and `X.part2.rar` picked together extract one; check the volume flag on the task thread if that ever shows up.
                let mut sets = std::collections::HashSet::new();
                let one_per_set = |p: &PathBuf| sets.insert(qk_core::archives::first_part(p).unwrap_or_else(|| p.clone()));
                for archive in paths.into_iter().filter(|p| qk_core::archives::can_extract(p)).filter(one_per_set) {
                    if let Some(dir) = archive.parent() {
                        let dest_dir = dir.to_path_buf();
                        self.start_op(OpRequest::Extract { archive, dest_dir, password: None }, false);
                    }
                }
            }
            MenuAction::Run(action) => self.run_quick_action(action, path.as_deref()),
            MenuAction::SendToPhone => {
                if let Some(path) = path {
                    self.next_phone += 1;
                    self.w.phone = Some(PhoneDialog { id: self.next_phone, offer: None, sent: false });
                    self.service.send_to_phone(self.next_phone, path);
                }
            }
            MenuAction::ExtractPages => {
                if let Some(pdf) = path {
                    self.w.pages = Some(PagesDialog { pdf, text: "1-3, 7".into(), fresh: true });
                }
            }
            MenuAction::Copy => self.copy_selection(false),
            MenuAction::Cut => self.copy_selection(true),
            MenuAction::Paste => self.service.clipboard_read(self.w.viewport, self.w.tabs[self.w.active].id, self.focus_dir()),
            MenuAction::CopyPath => {
                let text = if paths.is_empty() {
                    focus.display().to_string()
                } else {
                    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n")
                };
                ctx.copy_text(text.clone());
                match paths.len() {
                    0 | 1 => self.notify(trf!("Path copied: {text}", "Caminho copiado: {text}")),
                    n => self.notify(trf!("{n} paths copied", "{n} caminhos copiados")),
                }
            }
            MenuAction::OpenInTerminal => {
                self.check_path(path.unwrap_or(focus), PathIntent::Terminal);
            }
            MenuAction::SortBy(key) => {
                let (_, _, order) = self.view_for(&focus);
                self.set_sort(key, order);
            }
            MenuAction::SetSortOrder(order) => {
                let (_, key, _) = self.view_for(&focus);
                self.set_sort(key, order);
            }
            MenuAction::GroupBy(group) => self.set_group(group),
            MenuAction::ToggleSplit => self.toggle_split(),
            MenuAction::ComparePanes => self.open_compare(ctx),
            MenuAction::FindDupes => self.open_dupes(path, ctx),
            MenuAction::RunAction(index) => self.run_action(index, path),
            MenuAction::EditActions => {
                self.open_settings();
                if let Some(tab) = self.w.tabs.get_mut(self.w.active).filter(|t| t.settings.is_some()) {
                    tab.settings = Some(Section::Actions);
                }
            }
            MenuAction::ToggleHidden => {
                self.config.show_hidden = !self.columns().show_hidden;
                self.service.save_config(self.config.clone());
                self.reload();
            }
            MenuAction::NewTab => self.new_tab(),
            MenuAction::NewWindow => self.new_window(None, ctx),
            MenuAction::MoveTabToWindow => self.move_tab_to_window(self.w.active, ctx),
            MenuAction::DuplicateTab => self.duplicate_tab(self.w.active),
            MenuAction::TogglePinTab => self.toggle_pin_tab(self.w.active),
            MenuAction::CloseOtherTabs => self.close_other_tabs(self.w.active),
            MenuAction::CloseTabsRight => self.close_tabs_right(self.w.active),
            MenuAction::ReopenClosedTab => self.reopen_closed_tab(),
            MenuAction::CloseTab => self.close_tab(),
            MenuAction::OpenInNewTab => {
                if let Some(dir) = path.filter(|_| self.columns().selected_entry().is_some_and(|e| e.is_dir())) {
                    self.new_tab();
                    self.open_columns(dir.clone());
                    self.w.tabs[self.w.active].history.push(dir.clone());
                    self.sync_sidebar_selection();
                    self.save_session();
                }
            }
            MenuAction::FolderInfo => {
                if let Some(column) = self.columns_mut().stack.last_mut() {
                    column.selected = None;
                }
                self.w.pane_folder = true;
                self.w.pane_tab = PaneTab::Info;
            }
            MenuAction::ToggleTag(id) => {
                if !paths.is_empty() {
                    self.service.tag(paths, id);
                }
            }
            MenuAction::NewTag => {
                let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
                self.open_tag_editor(at, paths);
            }
            MenuAction::GoToPath => {
                self.open_path_box(&focus);
            }
            MenuAction::AddFavorite => {
                if let Some(dir) = path {
                    self.add_favorite(dir, None, ctx);
                }
            }
            MenuAction::RemoveFavorite => {
                if let Some(dir) = path {
                    self.edit_favorites(ctx, |list| match list.iter().position(|f| f.path == dir) {
                        Some(index) => qk_core::favorites::remove(list, index).is_some(),
                        None => false,
                    });
                }
            }
            MenuAction::OpenAsDisk => {
                if let Some(image) = path {
                    self.open_as_disk(image);
                }
            }
            MenuAction::WriteImage => {
                if let Some(image) = path {
                    self.w.disk_dialog = Some(DiskDialog::Write(qk_ui::disk_dialogs::WriteDialog::new(image.clone())));
                    self.service.disk(DiskRequest::WriteTargets(image));
                }
            }
            // Only a favorite's or a disk's own menu has these.
            MenuAction::ChangeIcon
            | MenuAction::DiskMount
            | MenuAction::DiskUnmount
            | MenuAction::DiskRename
            | MenuAction::DiskFormat
            | MenuAction::DiskCheck
            | MenuAction::DiskPowerOff
            | MenuAction::OpenInDisks => {}
            MenuAction::Refresh => {
                self.service.sizes_forget(self.sizes_asked.clone());
                self.reload();
            },
            MenuAction::QuickLook => self.open_quicklook(),
            MenuAction::Undo => self.undo(),
            MenuAction::Settings => self.open_settings(),
            MenuAction::Info => self.show_info(),
            MenuAction::SetView(view) => self.set_view(view),
        }
    }

    /// Reads the trash when it comes on screen; leaving it forgets the answer
    /// to a confirmation nobody can see any more.
    pub(super) fn sync_trash(&mut self) {
        let in_trash = self.in_trash();
        if in_trash && !self.w.trash_place.shown {
            self.w.trash_place.shown = true;
            self.service.list_trash();
        } else if !in_trash && self.w.trash_place.shown {
            self.w.trash_place.shown = false;
            self.w.trash_place.confirm = None;
        }
    }

    pub(super) fn trash_look(&mut self) {
        match self.w.trash_place.selected_row() {
            Some(row) => self.w.quicklook.open(row.entry.clone()),
            None => self.notify(tr!("Select an item to preview", "Selecione um item para pré-visualizar")),
        }
    }

    pub(super) fn restore_trashed(&mut self) {
        match self.w.trash_place.selected_item() {
            Some(item) => {
                let info_files = vec![item.info_file.clone()];
                self.start_op(OpRequest::Restore { info_files }, false);
            }
            None => self.notify(tr!("Nothing selected", "Nada selecionado")),
        }
    }

    /// Deleting for good always asks first; the answer acts on these paths,
    /// whatever the selection becomes meanwhile.
    pub(super) fn ask_delete(&mut self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            self.w.confirm_delete = Some(paths);
        }
    }

    /// Asks the name of a folder for `paths`, suggesting what their names
    /// have in common.
    pub(super) fn ask_group(&mut self, paths: Vec<PathBuf>) {
        let Some(parent) = paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) else { return };
        if paths.iter().any(|p| p.parent() != Some(parent.as_path())) {
            self.notify(tr!("The items are in different folders", "Os itens estão em pastas diferentes").to_string());
            return;
        }
        let names: Vec<&std::ffi::OsStr> = paths.iter().filter_map(|p| p.file_name()).collect();
        let text = qk_core::naming::group_name(&names)
            .unwrap_or_else(|| trf!("New folder with {}", "Nova pasta com {}", status_bar::count(paths.len(), "item", tr!("items", "itens"))));
        self.w.group = Some(GroupDialog { parent, sources: paths, text, fresh: true });
    }

    pub(super) fn ask_purge(&mut self) {
        let Some(item) = self.w.trash_place.selected_item() else { return };
        let info_file = item.info_file.clone();
        let name = self.w.trash_place.selected_row().map(|r| r.entry.display_name().into_owned()).unwrap_or_default();
        self.w.trash_place.confirm = Some(Confirm::Purge { info_file, name });
    }

    /// The status bar's running operation, or the one paused on a conflict.
    pub(super) fn status_op(&self) -> Option<(String, f32)> {
        match (self.ops.running.iter().find(|op| !op.cancelled), &self.ops.pending) {
            (Some(op), _) => {
                let view = &op.view;
                Some((format!("{} · {:.0} %", view.short, view.fraction * 100.0), view.fraction))
            }
            // Waiting on the conflict dialog.
            (None, Some((request, _))) => Some((trf!("{} · paused", "{} · pausado", progress_view(request).short), 0.0)),
            (None, None) => None,
        }
    }

}

pub(super) fn policy_for(decision: ConflictDecision) -> ConflictPolicy {
    match decision {
        ConflictDecision::Replace => ConflictPolicy::Replace,
        ConflictDecision::Merge => ConflictPolicy::Merge,
        ConflictDecision::KeepBoth => ConflictPolicy::KeepBoth,
        ConflictDecision::Skip | ConflictDecision::Cancel => ConflictPolicy::Skip,
    }
}

/// One request per distinct answer. Sources without a conflict ride along
/// with the first group; a single answer keeps the request whole.
pub(super) fn split_by_decision(request: OpRequest, dialog: &ConflictDialogView) -> Vec<(OpRequest, ConflictPolicy)> {
    let answers: Vec<ConflictPolicy> = dialog.decided.iter().map(|d| policy_for(*d)).collect();
    let Some(&first) = answers.first() else { return Vec::new() };
    if let OpRequest::Action { action, inputs } = &request {
        return split_action(action, inputs, dialog, &answers, first);
    }
    let (sources, dest_dir, moving) = match &request {
        OpRequest::Copy { sources, dest_dir } => (sources, dest_dir, false),
        OpRequest::Move { sources, dest_dir } => (sources, dest_dir, true),
        _ => return vec![(request, first)],
    };
    if answers.iter().all(|a| *a == first) {
        return vec![(request, first)];
    }
    let mut groups: Vec<(ConflictPolicy, Vec<PathBuf>)> = Vec::new();
    for source in sources {
        let policy = dialog
            .conflicts
            .iter()
            .position(|c| &c.source == source)
            .and_then(|i| answers.get(i).copied())
            .unwrap_or(first);
        match groups.iter_mut().find(|(p, _)| *p == policy) {
            Some((_, list)) => list.push(source.clone()),
            None => groups.push((policy, vec![source.clone()])),
        }
    }
    groups
        .into_iter()
        .map(|(policy, sources)| {
            let dest_dir = dest_dir.clone();
            let request =
                if moving { OpRequest::Move { sources, dest_dir } } else { OpRequest::Copy { sources, dest_dir } };
            (request, policy)
        })
        .collect()
}

/// A quick action split like a copy: one run per answer, each input with
/// the answer to its result (a merge has one result, so one answer).
pub(super) fn split_action(
    action: &Action,
    inputs: &[PathBuf],
    dialog: &ConflictDialogView,
    answers: &[ConflictPolicy],
    first: ConflictPolicy,
) -> Vec<(OpRequest, ConflictPolicy)> {
    let whole = || vec![(OpRequest::Action { action: action.clone(), inputs: inputs.to_vec() }, first)];
    if action.merges(inputs.len()) || answers.iter().all(|a| *a == first) {
        return whole();
    }
    let mut groups: Vec<(ConflictPolicy, Vec<PathBuf>)> = Vec::new();
    for input in inputs {
        // An input with several results (ad formats) takes the first answer about it.
        let policy = dialog
            .conflicts
            .iter()
            .position(|c| &c.source == input)
            .and_then(|i| answers.get(i).copied())
            .unwrap_or(first);
        match groups.iter_mut().find(|(p, _)| *p == policy) {
            Some((_, list)) => list.push(input.clone()),
            None => groups.push((policy, vec![input.clone()])),
        }
    }
    groups.into_iter().map(|(policy, inputs)| (OpRequest::Action { action: action.clone(), inputs }, policy)).collect()
}

/// "2 items moved to Trash": what a finished operation did, for the
/// toast. `None` for those that say it another way (a new folder opens its
/// name for editing).
pub(super) fn done_text(request: &OpRequest, count: usize) -> Option<String> {
    let place = |dir: &Path| dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
    let (one, many) = (count == 1, if count == 1 { "1 item".to_string() } else { trf!("{count} items", "{count} itens") });
    // Portuguese agrees with the count; English says it one way.
    let past = |en: &'static str, singular: &'static str, plural: &'static str| {
        if !qk_core::lang::pt() { en } else if one { singular } else { plural }
    };
    Some(match request {
        OpRequest::Copy { dest_dir, .. } => trf!("{many} {} to {}", "{many} {} para {}", past("copied", "copiado", "copiados"), place(dest_dir)),
        OpRequest::Move { dest_dir, .. } => trf!("{many} {} to {}", "{many} {} para {}", past("moved", "movido", "movidos"), place(dest_dir)),
        OpRequest::Trash { .. } => trf!("{many} {} to Trash", "{many} {} para a Lixeira", past("moved", "movido", "movidos")),
        OpRequest::Delete { .. } => format!("{many} {}", past("deleted", "apagado", "apagados")),
        OpRequest::Duplicate { .. } => format!("{many} {}", past("duplicated", "duplicado", "duplicados")),
        OpRequest::Rename { to, .. } => trf!("Renamed to {}", "Renomeado para {}", place(to)),
        OpRequest::Restore { .. } => format!("{many} {}", past("restored", "restaurado", "restaurados")),
        OpRequest::Purge { .. } => trf!("{many} {} permanently", "{many} {} para sempre", past("deleted", "apagado", "apagados")),
        // A merge made one file out of every input.
        OpRequest::Action { action, inputs } => {
            action.done(action_class(inputs), if action.merges(inputs.len()) { inputs.len() } else { count })
        }
        OpRequest::SetAccess { .. } | OpRequest::ToggleExec { .. } | OpRequest::ApplyAccessRecursive { .. } => {
            tr!("Permissions changed", "Permissões alteradas").to_string()
        }
        OpRequest::RetargetSymlink { .. } => tr!("Link target updated", "Destino do link atualizado").to_string(),
        OpRequest::WriteImage { image, .. } => trf!("{} written", "{} gravado", place(image)),
        OpRequest::Compress { .. } => tr!("Archive created", "Arquivo compactado").to_string(),
        OpRequest::Extract { .. } | OpRequest::ExtractSelected { .. } => tr!("Archive extracted", "Arquivo extraído").to_string(),
        OpRequest::CreateDirWith { .. } => trf!("{many} {} to a new folder", "{many} {} para uma pasta nova", past("moved", "movido", "movidos")),
        OpRequest::RenameMany { .. } => format!("{many} {}", past("renamed", "renomeado", "renomeados")),
        OpRequest::Symlink { .. } => if one { tr!("Link created", "Atalho criado").to_string() } else { trf!("{count} links created", "{count} atalhos criados") },
        OpRequest::CreateDir { .. } | OpRequest::CreateFile { .. } => return None,
    })
}

/// The kind of file a quick action works on, from its first input.
pub(super) fn action_class(inputs: &[PathBuf]) -> FileClass {
    inputs.first().and_then(|input| FileClass::of_path(input)).unwrap_or(FileClass::Image)
}

/// Titles and icon for an operation's progress card.
pub(super) fn progress_view(request: &OpRequest) -> ProgressView {
    let count = request.item_count();
    let items = if count == 1 { "1 item".to_string() } else { trf!("{count} items", "{count} itens") };
    let place = |dir: &Path| dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
    let (short, title, icon) = match request {
        OpRequest::Copy { dest_dir, .. } => {
            let short = trf!("Copying {items}", "Copiando {items}");
            (short.clone(), trf!("{short} to {}", "{short} para {}", place(dest_dir)), qk_ui::icons::Icon::Copy)
        }
        OpRequest::Move { dest_dir, .. } => {
            let short = trf!("Moving {items}", "Movendo {items}");
            (short.clone(), trf!("{short} to {}", "{short} para {}", place(dest_dir)), qk_ui::icons::Icon::Forward)
        }
        OpRequest::Trash { .. } => {
            let short = trf!("Moving {items}", "Movendo {items}");
            (short.clone(), trf!("{short} to the Trash", "{short} para a Lixeira"), qk_ui::icons::Icon::Trash)
        }
        OpRequest::Delete { .. } => {
            let short = trf!("Deleting {items}", "Apagando {items}");
            (short.clone(), short, qk_ui::icons::Icon::Trash)
        }
        OpRequest::Duplicate { .. } => {
            let short = trf!("Duplicating {items}", "Duplicando {items}");
            (short.clone(), short, qk_ui::icons::Icon::Copy)
        }
        OpRequest::Compress { .. } => (tr!("Compressing", "Compactando").into(), tr!("Compressing", "Compactando").into(), qk_ui::icons::Icon::Archive),
        OpRequest::Extract { .. } | OpRequest::ExtractSelected { .. } => (tr!("Extracting", "Extraindo").into(), tr!("Extracting", "Extraindo").into(), qk_ui::icons::Icon::Archive),
        OpRequest::Rename { .. } => (tr!("Renaming", "Renomeando").into(), tr!("Renaming", "Renomeando").into(), qk_ui::icons::Icon::Pen),
        OpRequest::CreateDir { .. } => (tr!("Creating folder", "Criando pasta").into(), tr!("Creating folder", "Criando pasta").into(), qk_ui::icons::Icon::FolderPlus),
        OpRequest::CreateFile { .. } => (tr!("Creating file", "Criando arquivo").into(), tr!("Creating file", "Criando arquivo").into(), qk_ui::icons::Icon::Plus),
        OpRequest::Symlink { .. } => (tr!("Creating link", "Criando atalho").into(), tr!("Creating link", "Criando atalho").into(), qk_ui::icons::Icon::Shortcut),
        OpRequest::RenameMany { .. } => {
            let short = trf!("Renaming {items}", "Renomeando {items}");
            (short.clone(), short, qk_ui::icons::Icon::Pen)
        }
        OpRequest::CreateDirWith { .. } => {
            let short = trf!("Grouping {items}", "Agrupando {items}");
            (short.clone(), trf!("{short} into a new folder", "{short} numa pasta nova"), qk_ui::icons::Icon::FolderPlus)
        }
        OpRequest::SetAccess { .. } | OpRequest::ToggleExec { .. } | OpRequest::ApplyAccessRecursive { .. } => {
            (tr!("Changing permissions", "Alterando permissões").into(), tr!("Changing permissions", "Alterando permissões").into(), qk_ui::icons::Icon::Info)
        }
        OpRequest::RetargetSymlink { .. } => {
            (tr!("Editing link", "Editando link").into(), tr!("Editing link target", "Editando destino do link").into(), qk_ui::icons::Icon::Shortcut)
        }
        OpRequest::WriteImage { image, .. } => {
            let title = trf!("Writing {}", "Gravando {}", place(image));
            (tr!("Writing", "Gravando").into(), title, qk_ui::icons::Icon::Drive)
        }
        OpRequest::Restore { .. } => {
            let short = trf!("Restoring {items}", "Restaurando {items}");
            (short.clone(), short, qk_ui::icons::Icon::Restore)
        }
        OpRequest::Purge { .. } => {
            let short = trf!("Deleting {items}", "Apagando {items}");
            (short.clone(), trf!("{short} permanently", "{short} para sempre"), qk_ui::icons::Icon::Trash)
        }
        OpRequest::Action { action, inputs } => {
            let class = action_class(inputs);
            let icon = match class {
                FileClass::Image => qk_ui::icons::Icon::Pictures,
                FileClass::Video => qk_ui::icons::Icon::Film,
                FileClass::Audio => qk_ui::icons::Icon::Music,
                FileClass::Pdf => qk_ui::icons::Icon::File,
            };
            (format!("{} {}", action.verb(), class.count(count)), action.title(class, count), icon)
        }
    };
    ProgressView::new(title, short, icon)
}

