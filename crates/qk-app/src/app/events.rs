use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};


use qk_core::actions::Action;
use qk_core::group::GroupBy;
use super::navigation::groups;
use qk_core::{
    OpFailure,
    OpRequest, ReadOptions, UndoAction, home,
};
use qk_ui::{
    ChromeState, ColumnsState, IndexState, InlineEdit, ViewMode, status_bar, views,
};

use crate::service::{
    SearchQuery, ServiceEvent, TagAnswer,
};

use super::QuackApp;
use super::state::*;
use super::SEARCH_LIMIT;
use super::ops::*;

impl QuackApp {
    /// A listing for tab `owner`, in its active pane when `shown`.
    pub(super) fn apply_listed(&mut self, owner: usize, shown: bool, dir: PathBuf, gen: u64, listing: qk_core::Listing) {
        let tab = &mut self.w.tabs[owner];
        let Some(index) = tab.columns.stack.iter().position(|c| c.gen == gen && c.dir == dir) else {
            return;
        };
        let focused = shown && owner == self.w.active && index + 1 == tab.columns.stack.len();
        let column = &mut tab.columns.stack[index];
        let refreshed = column.refreshing;
        match (listing.denied, listing.error) {
            (Some(owner), _) => column.load = qk_ui::ColumnLoad::Denied { owner },
            (None, Some(error)) => column.load = qk_ui::ColumnLoad::Error(error),
            (None, None) => column.set_entries(Arc::new(listing.entries)),
        }
        if column.landed() {
            column.refresh();
        }
        if refreshed {
            tab.columns.drop_orphans(index);
        }
        let Some(column) = tab.columns.stack.get_mut(index) else { return };
        // The same files stay selected when the folder is listed again.
        let created = self.w.new_folder.as_ref().filter(|path| focused && path.parent() == Some(dir.as_path()));
        let made = created.and_then(|path| {
            column.entries().and_then(|e| e.iter().position(|entry| &entry.path == path))
        });
        if let Some(index) = made {
            column.selected = Some(index);
            tab.selection.reset(&dir, Some(index));
            let path = self.w.new_folder.take().unwrap_or_default();
            if !std::mem::take(&mut self.w.new_folder_named) {
                // A new file opens with its name selected up to the extension.
                let is_dir = column.entries().and_then(|e| e.get(index)).is_none_or(|e| e.is_dir());
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.w.rename = Some(InlineEdit::new(path, name, is_dir, true));
            }
            return;
        }
        if focused && tab.selection.dir == dir && tab.selection.is_multiple() {
            if let Some(after) = column.entries().cloned() {
                let cursor = tab.selection.remap(&after);
                column.selected = cursor.or_else(|| tab.selection.items.iter().next().copied());
            }
        }
        tab.apply_reveal(index);
    }

    // --- service ---------------------------------------------------------

    pub(super) fn drain_events(&mut self, ctx: &egui::Context) {
        for event in self.service.drain() {
            match event {
                ServiceEvent::NetworkPlaces(places) => { self.network_places = places; self.sync_sidebar_selection(); }
                ServiceEvent::NetworkStarted(id) => {
                    if let Some(&(tab, _)) = self.network_pending.get(&id) {
                        if let Some(window) = self.window_with_tab(tab) {
                            self.in_window(window, |app| app.w.network_dialog = Some(NetworkDialog { id: Some(id), prompt: 0, field: qk_ui::network_prompt::NetworkPrompt::working() }));
                        } else {
                            self.network_pending.remove(&id);
                            self.network_uris.remove(&id);
                            self.service.network(crate::network::Request::Cancel(id));
                        }
                    }
                }
                ServiceEvent::NetworkAuth { id, prompt, kind, default } => {
                    if let Some(&(tab, _)) = self.network_pending.get(&id) {
                        if let Some(window) = self.window_with_tab(tab) {
                            let field = match kind {
                                crate::network::Credential::HostKey { host, fingerprint, accept_token, mismatch } => {
                                    qk_ui::network_prompt::NetworkPrompt::host_key_with_token(
                                        &host,
                                        &fingerprint,
                                        Some(accept_token),
                                        mismatch,
                                    )
                                }
                                other => {
                                    let secret = other.is_password();
                                    qk_ui::network_prompt::NetworkPrompt::credential(other.label(), default, secret)
                                }
                            };
                            self.in_window(window, |app| app.w.network_dialog = Some(NetworkDialog { id: Some(id), prompt, field }));
                        } else {
                            self.network_pending.remove(&id);
                            self.network_uris.remove(&id);
                            self.service.network(crate::network::Request::Cancel(id));
                        }
                    } else { self.service.network(crate::network::Request::Cancel(id)); }
                }
                ServiceEvent::NetworkDone { id, uri, unmount, result } => {
                    let window = self.network_pending.get(&id).and_then(|(tab, _)| self.window_with_tab(*tab));
                    if let Some(window) = window {
                        self.in_window(window, |app| app.network_done(id, uri, unmount, result));
                    } else {
                        self.network_pending.remove(&id);
                        self.network_uris.remove(&id);
                    }
                }
                ServiceEvent::RecentListed { id, mut entries } => {
                    if id != self.recent_request {
                        continue;
                    }
                    if self.recent_hiding == Some(id) {
                        self.recent_hiding = None;
                    }
                    if !self.recent_hide_queue.is_empty() {
                        let paths = std::mem::take(&mut self.recent_hide_queue);
                        entries.retain(|entry| !paths.contains(&entry.path));
                        self.send_hide(paths);
                    } else if std::mem::take(&mut self.recent_stale) && self.w.recent_home.is_some() {
                        self.refresh_recent();
                    }
                    let want_main = self.w.recent_home.is_some();
                    if want_main {
                        self.take_recent(entries.clone());
                    }
                    for i in 0..self.windows.len() {
                        if self.windows[i].recent_home.is_some() {
                            let clone = entries.clone();
                            self.in_window(Some(i), |app| app.take_recent(clone));
                        }
                    }
                }
                ServiceEvent::DragOut { dropped } => {
                    // The compositor owns the release after start_drag; winit
                    // may never see it. Reset the primary grab on every finish.
                    egui::DragAndDrop::clear_payload(ctx);
                    ctx.stop_dragging();
                    ctx.input_mut(|i| i.pointer = Default::default());
                    if dropped { ctx.request_repaint(); }
                }
                ServiceEvent::DropInRead { pos, surface } => {
                    let (viewport, window) = self.window_of_surface(surface);
                    self.in_window(window, |app| app.incoming_target = Some(qk_ui::dnd::external_target(ctx, viewport, pos, &app.focus_dir())));
                }
                ServiceEvent::DropInFailed => { self.incoming_target = None; }
                ServiceEvent::DropIn(event) => match event {
                    crate::wl::DropIn::Enter { pos, surface } | crate::wl::DropIn::Motion { pos, surface } => {
                        let (viewport, _) = self.window_of_surface(surface);
                        for other in std::iter::once(self.w.viewport).chain(self.windows.iter().map(|w| w.viewport)) {
                            qk_ui::dnd::external_motion(ctx, other, (other == viewport).then_some(pos));
                        }
                    }
                    crate::wl::DropIn::Leave => {
                        for viewport in std::iter::once(self.w.viewport).chain(self.windows.iter().map(|w| w.viewport)) {
                            qk_ui::dnd::external_motion(ctx, viewport, None);
                        }
                    }
                    crate::wl::DropIn::Drop { pos, uris, surface, own } => {
                        let (viewport, window) = self.window_of_surface(surface);
                        qk_ui::dnd::external_motion(ctx, viewport, None);
                        let mut target = self.incoming_target.take().unwrap_or_default();
                        if target.as_os_str().is_empty() {
                            self.in_window(window, |app| target = qk_ui::dnd::external_target(ctx, viewport, pos, &app.focus_dir()));
                        }
                        // From another Quack window: as a drop inside one (moves; Ctrl copies).
                        // The window it landed on answers (its toast, its undo hint).
                        self.in_window(window, |app| {
                            if own {
                                let paths = uris.iter().filter_map(|uri| qk_core::paths::uri_to_path(uri)).collect();
                                app.drop_items(qk_ui::dnd::Dropped { paths, target }, ctx);
                                return;
                            }
                            let (sources, ignored) = crate::wl::drag::local_sources(&uris, &target);
                            if !sources.is_empty() {
                                app.start_op(OpRequest::Copy { sources, dest_dir: target }, false);
                            }
                            if ignored { app.notify(tr!("Only files on disk; links are not downloaded", "Só arquivos do disco; links não são baixados")); }
                        });
                    }
                },
                ServiceEvent::ExtractRequested(archive) => {
                    if let Some(dir) = archive.parent() {
                        let dest_dir = dir.to_path_buf();
                        self.start_op(OpRequest::Extract { archive, dest_dir, password: None }, false);
                    }
                }
                ServiceEvent::OpenAsDiskRequested(image) => self.open_as_disk(image),
                ServiceEvent::AppsFor { path, apps, icons } => qk_ui::app_picker::fill_menu(ctx, path, apps, icons),
                ServiceEvent::Templates(templates) => qk_ui::menu::set_templates(ctx, templates),
                ServiceEvent::AppPickerLoaded { id, apps, mime } => {
                    let window = if self.w.app_picker.as_ref().is_some_and(|(pending, _, _)| *pending == id) {
                        None
                    } else {
                        self.windows.iter().position(|w| w.app_picker.as_ref().is_some_and(|(pending, _, _)| *pending == id))
                    };
                    if window.is_some() || self.w.app_picker.as_ref().is_some_and(|(pending, _, _)| *pending == id) {
                        self.in_window(window, |app| {
                            if let Some((pending, picker, _)) = &mut app.w.app_picker {
                                if *pending == id { picker.loaded(apps, mime); }
                            }
                        });
                    }
                }
                ServiceEvent::AppOpened { result, paths, always } => {
                    qk_ui::app_picker::clear_menus(ctx);
                    if always { for path in paths { self.previews.forget(&path); } }
                    if let Err(message) = result { self.notify(message); }
                }
                ServiceEvent::External(request) => self.open_external(request),
                ServiceEvent::PathChecked { id, path, is_dir } => {
                    let owner = if self.w.pending_path.as_ref().is_some_and(|p| p.id == id) {
                        Some(None)
                    } else {
                        self.windows
                            .iter()
                            .position(|w| w.pending_path.as_ref().is_some_and(|p| p.id == id))
                            .map(Some)
                    };
                    let Some(window) = owner else { continue };
                    self.in_window(window, |app| {
                        let Some(pending) = PendingPath::take_response(&mut app.w.pending_path, id, &app.w.tabs[app.w.active]) else { return };
                        match pending.intent {
                            PathIntent::Navigate if is_dir => app.navigate_checked(path),
                            PathIntent::Navigate => app.notify(trf!("Can't open {}", "Não é possível abrir {}", path.display())),
                            PathIntent::Open if is_dir => {
                                app.w.pane_folder = false;
                                app.w.unmounted = None;
                                app.navigate_checked(path);
                            }
                            PathIntent::Open => app.open_with_default(&path),
                            PathIntent::Terminal => {
                                let dir = if is_dir { Some(path.as_path()) } else { path.parent() };
                                if let Some(dir) = dir { app.open_terminal(dir); }
                            }
                        }
                    });
                }
                ServiceEvent::UndoStarted(label) => self.notify(trf!("Undoing: {label}", "Desfazendo: {label}")),
                ServiceEvent::Listed { dir, gen, listing } => {
                    // The listing goes to the tab that asked, which may have
                    // left the front since (gens are unique across tabs), and
                    // to whichever of its panes asked.
                    let asked = |c: &ColumnsState| c.stack.iter().any(|c| c.gen == gen && c.dir == dir);
                    let owner_in = |tabs: &[Tab]| tabs.iter().position(|tab| tab.all_columns().any(asked));
                    // A tab of another window: its fields come in for the listing.
                    let (window, owner) = match owner_in(&self.w.tabs) {
                        Some(owner) => (None, owner),
                        None => match self.windows.iter().enumerate().find_map(|(i, w)| owner_in(&w.tabs).map(|o| (i, o))) {
                            Some((window, owner)) => (Some(window), owner),
                            None => continue,
                        },
                    };
                    if let Some(window) = window {
                        self.swap_window(window);
                    }
                    self.service.listing_applied(&dir, gen);
                    let hidden = !asked(&self.w.tabs[owner].columns);
                    if hidden {
                        self.w.tabs[owner].swap_panes();
                    }
                    self.apply_listed(owner, !hidden, dir, gen, listing);
                    if hidden {
                        self.w.tabs[owner].swap_panes();
                    }
                    if let Some(window) = window {
                        self.swap_window(window);
                    }
                }
                ServiceEvent::Status { space, disks, trash_items, trash_stamp, date_clock } => {
                    views::set_date_clock(ctx, date_clock);
                    self.w.space = space;
                    self.trash_items = trash_items;
                    // An operation here, or another program, changed the trash.
                    if self.w.trash_place.wants_read(trash_stamp) {
                        self.service.list_trash();
                    }
                    if self.disks != disks {
                        self.disks = disks;
                        self.sync_sidebar_selection();
                    }
                }
                ServiceEvent::OpStarted(id) => {
                    if let Some(op) = self.ops.running.iter_mut().find(|op| op.handle.id == id) {
                        op.view.queued = false;
                        op.view.started = Instant::now();
                    }
                }
                ServiceEvent::OpProgress(id, progress) => {
                    if let Some(op) = self.ops.running.iter_mut().find(|op| op.handle.id == id) {
                        op.progress(&progress);
                    }
                }
                ServiceEvent::OpFinished { id, request, result } => {
                    if let Some(compare) = self.w.compare.as_mut() {
                        compare.again = true;
                    }
                    // The list already dropped what went to the trash; only a
                    // failure leaves the disk unlike it.
                    if let Some(dupes) = self.w.dupes.as_mut().filter(|_| result.is_err()) {
                        dupes.again = true;
                    }
                    // Files may have changed under the cached previews.
                    let mut dirty_dirs: Vec<PathBuf> = Vec::new();
                    fn push_parent(dirs: &mut Vec<PathBuf>, p: &Path) {
                        if let Some(parent) = p.parent() {
                            dirs.push(parent.to_path_buf());
                        }
                    }
                    match &request {
                        OpRequest::Copy { sources, dest_dir } | OpRequest::Move { sources, dest_dir } => {
                            dirty_dirs.push(dest_dir.clone());
                            for s in sources {
                                push_parent(&mut dirty_dirs, s);
                            }
                        }
                        OpRequest::Trash { paths } | OpRequest::Delete { paths } | OpRequest::Duplicate { paths } => {
                            for p in paths {
                                push_parent(&mut dirty_dirs, p);
                            }
                            if matches!(request, OpRequest::Trash { .. }) {
                                for td in qk_core::TrashDirs::all_user() {
                                    dirty_dirs.push(td.files);
                                }
                            }
                        }
                        OpRequest::Rename { from, to } => {
                            push_parent(&mut dirty_dirs, from);
                            push_parent(&mut dirty_dirs, to);
                        }
                        OpRequest::RenameMany { pairs } => {
                            for (from, to) in pairs {
                                push_parent(&mut dirty_dirs, from);
                                push_parent(&mut dirty_dirs, to);
                            }
                        }
                        OpRequest::CreateDir { parent, .. }
                        | OpRequest::CreateFile { parent, .. }
                        | OpRequest::CreateDirWith { parent, .. }
                        | OpRequest::Symlink { dir: parent, .. }
                        | OpRequest::Extract { dest_dir: parent, .. }
                        | OpRequest::ExtractSelected { dest_dir: parent, .. } => {
                            dirty_dirs.push(parent.clone());
                        }
                        OpRequest::Compress { dest, .. } => push_parent(&mut dirty_dirs, dest),
                        OpRequest::SetAccess { path, .. }
                        | OpRequest::ToggleExec { path }
                        | OpRequest::ApplyAccessRecursive { root: path, .. }
                        | OpRequest::RetargetSymlink { path, .. } => {
                            push_parent(&mut dirty_dirs, path);
                            dirty_dirs.push(path.clone());
                        }
                        OpRequest::Restore { .. } | OpRequest::Purge { .. } => {
                            for td in qk_core::TrashDirs::all_user() {
                                dirty_dirs.push(td.files);
                            }
                            for w in &self.windows {
                                for tab in &w.tabs {
                                    dirty_dirs.push(tab.columns.focus_dir());
                                }
                            }
                        }
                        OpRequest::Action { inputs, .. } => {
                            for p in inputs {
                                push_parent(&mut dirty_dirs, p);
                            }
                        }
                        OpRequest::WriteImage { .. } => {}
                    }
                    self.previews.invalidate_dirs(&dirty_dirs);
                    if self.w.recent_home.is_some() {
                        self.refresh_recent();
                    }
                    if let OpRequest::WriteImage { device, .. } = &request {
                        self.disk_busy.remove(device);
                        for key in self.write_claims.remove(device).unwrap_or_default() {
                            self.disk_busy.remove(&key);
                        }
                        self.service.refresh_status(self.status_targets());
                    }
                    if matches!(request, OpRequest::RenameMany { .. }) && result.is_ok() {
                        self.w.batch_parked = None;
                    }
                    let finished = self.ops.running.iter().position(|op| op.handle.id == id);
                    let verify = finished.is_some_and(|i| self.ops.running[i].handle.verify.load(Ordering::Relaxed));
                    let elapsed = finished.map(|i| self.ops.running[i].view.started.elapsed()).unwrap_or_default();
                    if let Some(index) = finished {
                        self.ops.running.remove(index);
                    }
                    let should_notify_bg = elapsed >= Duration::from_secs(3) && !self.w.window_focused;
                    match result {
                        Ok(outcome) => {
                            // A new folder opens its name for editing once it is listed.
                            let created = match (&request, outcome.undo.first()) {
                                (OpRequest::CreateDir { .. }, Some(UndoAction::RemoveCreated(path)))
                                | (OpRequest::CreateFile { .. }, Some(UndoAction::TrashCreated(path))) => {
                                    Some(path.clone())
                                }
                                _ => None,
                            };
                            // A folder made from the selection ends up selected.
                            if let (OpRequest::CreateDirWith { .. }, Some(UndoAction::RemoveCreatedDir(path))) =
                                (&request, outcome.undo.first())
                            {
                                self.w.new_folder = Some(path.clone());
                                self.w.new_folder_named = true;
                            }
                            let undoable = !outcome.undo.is_empty();
                            let clean = outcome.failed.is_empty()
                                && outcome.corrupted.is_empty()
                                && outcome.skipped == 0
                                && !outcome.cancelled;
                            let mut done = clean.then(|| done_text(&request, outcome.completed)).flatten();
                            if let OpRequest::Action { .. } = &request {
                                self.reveal_results(&outcome.undo);
                            }
                            // The folder's real name: a free one, maybe "IMG 2".
                            if let (true, OpRequest::CreateDirWith { .. }, Some(UndoAction::RemoveCreatedDir(dir))) =
                                (clean, &request, outcome.undo.first())
                            {
                                let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                let items = status_bar::count(outcome.completed, "item", tr!("items", "itens"));
                                let moved = if outcome.completed == 1 { "movido" } else { "movidos" };
                                done = Some(trf!("{items} moved to {name}", "{items} {moved} para {name}"));
                            }
                            let mut message = trf!(
                                "{}: {} done", "{}: {} concluído(s)",
                                request.verb(),
                                outcome.completed
                            );
                            if outcome.skipped > 0 {
                                message.push_str(&trf!(", {} skipped", ", {} ignorado(s)", outcome.skipped));
                            }
                            if !outcome.failed.is_empty() {
                                message.push_str(&trf!(", {} failed", ", {} falha(s)", outcome.failed.len()));
                                if let Some((path, error)) = outcome.failed.first() {
                                    message.push_str(&format!(
                                        " — {}: {error}",
                                        path.file_name().unwrap_or_default().to_string_lossy()
                                    ));
                                }
                            }
                            if !outcome.corrupted.is_empty() {
                                message.push_str(&trf!(
                                    " · {} copied with a different hash", " · {} cópia(s) com hash divergente",
                                    outcome.corrupted.len()
                                ));
                            }
                            // An action that made nothing says only why ("avifenc is not installed").
                            if let (OpRequest::Action { .. }, 0, Some((_, error))) =
                                (&request, outcome.completed, outcome.failed.first())
                            {
                                message = error.clone();
                            }
                            if let Some((_, error)) = outcome.failed.first() {
                                if qk_core::archives::is_password_error(error) {
                                    let tried_pw = match &request {
                                        OpRequest::Extract { password, .. }
                                        | OpRequest::ExtractSelected { password, .. } => password.is_some(),
                                        _ => false,
                                    };
                                    match request {
                                        OpRequest::Extract { archive, dest_dir, .. } => {
                                            self.w.archive_password = Some(ArchivePasswordDialog {
                                                archive,
                                                dest_dir,
                                                selected: None,
                                                password: String::new(),
                                                error: tried_pw.then(|| tr!("Wrong password. Try again.", "Senha incorreta. Tente novamente.").to_string()),
                                                fresh: true,
                                            });
                                            self.reload();
                                            continue;
                                        }
                                        OpRequest::ExtractSelected { archive, dest_dir, entries, .. } => {
                                            self.w.archive_password = Some(ArchivePasswordDialog {
                                                archive,
                                                dest_dir,
                                                selected: Some(entries),
                                                password: String::new(),
                                                error: tried_pw.then(|| tr!("Wrong password. Try again.", "Senha incorreta. Tente novamente.").to_string()),
                                                fresh: true,
                                            });
                                            self.reload();
                                            continue;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            if outcome.cancelled {
                                message = tr!("Operation canceled", "Operação cancelada").to_string();
                            }
                            // "Copy text" said what it copied when the text came.
                            let copied = clean
                                && matches!(&request, OpRequest::Action { action: Action::CopyText, .. });
                            let notify_body = done.as_deref().unwrap_or(&message).to_string();
                            if created.is_some() {
                                self.w.new_folder = created;
                                self.w.new_folder_named = false;
                            } else if let Some(text) = done.filter(|_| !copied) {
                                self.w.message = None;
                                self.w.toast = Some(Toast { icon: None, text, undo: undoable, at: Instant::now() });
                            } else if !copied {
                                self.notify(message);
                            }
                            if should_notify_bg {
                                crate::notify::send(request.verb(), &notify_body);
                            }
                            self.w.git_dirty = true;
                            for w in &mut self.windows {
                                w.git_dirty = true;
                            }
                            self.reload();
                            self.service.refresh_status(self.status_targets());
                        }
                        Err(OpFailure::NeedsDecision(conflicts)) => {
                            self.ops.waiting.push_back((request, verify, conflicts));
                            self.next_conflict();
                        }
                        Err(OpFailure::Failed(message)) => {
                            if let (OpRequest::RenameMany { .. }, Some(mut dialog)) = (&request, self.w.batch_parked.take()) {
                                dialog.failed(message);
                                self.w.batch_rename = Some(dialog);
                            } else {
                                if should_notify_bg {
                                    crate::notify::send(request.verb(), &message);
                                }
                                self.notify(message);
                            }
                        }
                    }
                }
                ServiceEvent::CopyText { text, written } => {
                    let count = text.chars().count();
                    // Without the data-control protocol (X11, or a desktop that
                    // lacks it), the window's own selection.
                    if !written {
                        ctx.copy_text(text);
                    }
                    let text = trf!("Text copied ({count} {})", "Texto copiado ({count} {})", if count == 1 { "caractere" } else { "caracteres" });
                    self.w.toast = Some(Toast { icon: None, text, undo: false, at: Instant::now() });
                }
                ServiceEvent::Mounted { device, result } => self.mounted(device, result, ctx),
                ServiceEvent::Unmounted { path, device, result } => self.unmounted_done(path, device, result, ctx),
                ServiceEvent::DiskDone { device, path, verb, left, result } => {
                    self.disk_done(device, path, verb, left, result, ctx)
                }
                ServiceEvent::Unlocked { device, path, result } => self.unlocked(device, path, result, ctx),
                ServiceEvent::ImageOpened { image, result } => self.image_opened(image, result, ctx),
                ServiceEvent::WriteTargets { image, targets } => {
                    if let Some(DiskDialog::Write(dialog)) = self.w.disk_dialog.as_mut() {
                        if dialog.image == image {
                            dialog.targets = Some(targets);
                        }
                    }
                }
                ServiceEvent::DiskProgress { device, fraction } => {
                    if let Some(DiskDialog::Checking { device: d, progress, .. }) = self.w.disk_dialog.as_mut() {
                        if *d == device {
                            *progress = fraction;
                        }
                    }
                }
                ServiceEvent::Redoable(request) => {
                    self.undos_in_flight = self.undos_in_flight.saturating_sub(1);
                    if self.stale_undos > 0 {
                        self.stale_undos -= 1;
                    } else if let Some(request) = request {
                        self.redo.push(request);
                    } else {
                        // Undone out of order (or nothing undone): what waited to be redone no longer fits.
                        self.redo.clear();
                    }
                }
                ServiceEvent::Undone(result) => {
                    // A copy from the comparison undone: read both folders again.
                    if let Some(compare) = self.w.compare.as_mut() {
                        compare.again = true;
                    }
                    if let Some(dupes) = self.w.dupes.as_mut() {
                        dupes.again = true;
                    }
                    // An undone chmod or rename changes what the pane shows.
                    let mut dirty_dirs: Vec<PathBuf> = Vec::new();
                    for td in qk_core::TrashDirs::all_user() {
                        dirty_dirs.push(td.files);
                    }
                    for w in &self.windows {
                        for tab in &w.tabs {
                            for col in &tab.columns.stack {
                                dirty_dirs.push(col.dir.clone());
                            }
                        }
                        if let Some(ql_parent) = w.quicklook.path().and_then(Path::parent) {
                            dirty_dirs.push(ql_parent.to_path_buf());
                        }
                    }
                    self.previews.invalidate_dirs(&dirty_dirs);
                    match result {
                        Ok(0) => self.notify(tr!("Undone", "Desfeito")),
                        Ok(failures) => self.notify(trf!("Undone, with {failures} failed", "Desfeito com {failures} falha(s)")),
                        Err(message) => self.notify(message),
                    }
                    self.w.git_dirty = true;
                    for w in &mut self.windows {
                        w.git_dirty = true;
                    }
                    self.reload();
                    self.service.refresh_status(self.status_targets());
                }
                ServiceEvent::Clipboard { viewport, tab_id, dest_dir, paths, cut } => {
                    let window = if self.w.viewport == viewport {
                        Some(None)
                    } else {
                        self.windows.iter().position(|w| w.viewport == viewport).map(Some)
                    };
                    let Some(window) = window else { continue };
                    self.in_window(window, |app| {
                        let valid = app.w.tabs[app.w.active].id == tab_id
                            && app.focus_dir() == dest_dir
                            && !app.in_trash()
                            && !app.in_recent()
                            && !app.in_results()
                            && !app.settings_open();
                        if !valid {
                            app.notify(tr!("The folder changed before pasting", "Pasta mudou antes de colar"));
                            return;
                        }
                        if paths.is_empty() {
                            app.notify(tr!("The clipboard has no files", "A área de transferência não tem arquivos"));
                        } else {
                            app.clipboard_cut = cut;
                            app.cut = None;
                            let request = if cut {
                                OpRequest::Move { sources: paths, dest_dir }
                            } else {
                                OpRequest::Copy { sources: paths, dest_dir }
                            };
                            app.start_op(request, false);
                        }
                    });
                }
                ServiceEvent::ClipboardWritten => {
                    self.notify(if self.clipboard_cut {
                        tr!("Cut to the clipboard", "Recortado para a área de transferência")
                    } else {
                        tr!("Copied to the clipboard", "Copiado para a área de transferência")
                    });
                }
                ServiceEvent::Notice(message) => self.notify(message),
                ServiceEvent::Tagged => {
                    self.tag_counts_stale = true;
                    self.reload();
                }
                ServiceEvent::DirSized { path, size } => {
                    if self.dir_sizes.len() >= 50_000 && !self.dir_sizes.contains_key(&path) {
                        let drop_keys: Vec<_> = self.dir_sizes.keys().take(5_000).cloned().collect();
                        for key in drop_keys {
                            self.dir_sizes.remove(&key);
                        }
                    }
                    self.dir_sizes.insert(path, size);
                }
                ServiceEvent::Hashed { path, mtime, result } => {
                    // Only the version it was asked for: a newer one starts over.
                    if let Some(state) = self.hashes.get_mut(&(path, mtime)) {
                        *state = match result {
                            Ok((blake3, sha256)) => HashState::Done { blake3, sha256 },
                            Err(error) => HashState::Failed(error),
                        };
                    }
                }
                ServiceEvent::TrashListed(items, stamp) => {
                    self.w.trash_place.fill(items.clone(), stamp);
                    for w in &mut self.windows {
                        w.trash_place.fill(items.clone(), stamp);
                    }
                }
                ServiceEvent::Preview { path, page, generation, preview } => self.previews.fill(path, page, generation, preview.map(|p| *p)),
                ServiceEvent::PhoneReady { id, offer } => {
                    if let Some(phone) = self.phone(id) {
                        phone.offer = Some(offer);
                    }
                }
                ServiceEvent::PhoneSent(id) => {
                    if let Some(phone) = self.phone(id) {
                        phone.sent = true;
                    }
                }
                ServiceEvent::Release(newer) => self.newer_release = newer,
                ServiceEvent::SystemTheme(dark) => self.portal_dark = dark,
                ServiceEvent::UndoCount(count) => self.undo_count = count,
                ServiceEvent::ClipboardText { viewport, text, system } => {
                    // The window that asked; gone since, nobody pastes.
                    let window = self.windows.iter().position(|w| w.viewport == viewport);
                    if window.is_none() && self.w.viewport != viewport {
                        continue;
                    }
                    self.in_window(window, |app| {
                        if let Some((field, fallback, count)) = app.w.paste_wait.take() {
                            let text = if system { text.unwrap_or_default() } else { fallback }.replace("\r\n", "\n");
                            app.w.paste_ready = (!text.is_empty()).then_some((field, text.repeat(count)));
                        }
                    });
                    ctx.request_repaint_of(viewport);
                }
                ServiceEvent::FoldersChanged(dirs) => {
                    self.previews.invalidate_dirs(&dirs);
                    if dirs.iter().any(|d| self.w.title_dir.starts_with(d) || d.starts_with(&self.w.title_dir)) {
                        self.w.git_dirty = true;
                    }
                    for w in &mut self.windows {
                        if dirs.iter().any(|d| w.title_dir.starts_with(d) || d.starts_with(&w.title_dir)) {
                            w.git_dirty = true;
                        }
                    }
                    if self.w.recent_home.is_some() && self.recent_file.parent().is_some_and(|parent| dirs.iter().any(|dir| dir == parent)) {
                        self.refresh_recent();
                    }
                    let others = self.windows.iter_mut().flat_map(|w| w.tabs.iter_mut());
                    for column in self.w.tabs.iter_mut().chain(others).flat_map(|tab| tab.all_columns_mut()).flat_map(|c| c.stack.iter_mut()) {
                        if dirs.contains(&column.dir) {
                            column.refresh();
                        }
                    }
                }
            }
        }
    }

    pub(super) fn dispatch_requests(&mut self, ctx: &egui::Context) {
        // The first window keeps and watches for all: from each window's own
        // frame, the order would change and the watch be sent again each time.
        let first = self.w.viewport == egui::ViewportId::ROOT;
        if first {
            let others = self.windows.iter().flat_map(|w| w.tabs.iter());
            self.service.retain_listings(self.w.tabs.iter().chain(others).flat_map(|tab| tab.all_columns()).flat_map(|c| c.stack.iter().map(|c| c.gen)));
        }
        self.apply_folder_view();
        let options = self.read_options();
        let mut pending = Vec::new();
        // Only the tab on screen lists: its events are the ones taken, and the
        // others ask when they come to the front. Settings lists nothing.
        let tab = &mut self.w.tabs[self.w.active];
        if tab.settings.is_none() {
            let day = views::display_day(ctx);
            let other = tab.split.as_ref().and_then(|s| s.other.pane_view).unwrap_or(ViewMode::List);
            for (columns, view) in tab.all_columns_mut().zip([self.w.chrome.view, other]) {
                let config = &self.config;
                let grouping = |dir: &Path| {
                    let by = if groups(view) { config.folder_group(dir) } else { GroupBy::None };
                    (by, (by == GroupBy::Date).then_some(day))
                };
                // Another view, another choice or another day gathers what is on screen anew.
                if let Some(shown) = columns.stack.last_mut().filter(|c| c.entries().is_some()) {
                    if shown.asked != grouping(&shown.dir) {
                        shown.refresh();
                    }
                }
                for column in &mut columns.stack {
                    if column.take_request() {
                        column.asked = grouping(&column.dir);
                        pending.push((column.dir.clone(), column.gen, column.asked.0));
                    }
                }
            }
        }
        // Only folders someone can see, in every tab: the columns on screen
        // (the others in the stack are ancestors scrolled away, or hidden by
        // the list). A tab at the back only notes the change, and lists when
        // it returns.
        let shown = |chrome: &ChromeState| if chrome.view == ViewMode::Columns { usize::from(self.config.columns_on_screen) } else { 1 };
        let windows = std::iter::once((&self.w.tabs, shown(&self.w.chrome))).chain(self.windows.iter().map(|w| (&w.tabs, shown(&w.chrome))));
        let recent = self.w.recent_home.is_some() || self.windows.iter().any(|w| w.recent_home.is_some());
        if first {
            self.service.watch_folders(windows.flat_map(|(tabs, shown)| tabs.iter().flat_map(|tab| tab.all_columns()).map(move |c| (c, shown))).flat_map(|(columns, shown)| {
                let stack = &columns.stack;
                stack[stack.len().saturating_sub(shown)..].iter().map(|c| c.dir.as_path())
            }).chain(self.recent_file.parent().filter(|_| recent)));
        }
        for (dir, gen, group) in pending {
            // Each column sorts as its own folder asks.
            let (_, sort, order) = self.view_for(&dir);
            self.service.list(dir, gen, ReadOptions { sort, order, group, ..options });
        }

        // Previews for the pane and for Quick Look, decoded by the worker.
        let mut wanted: Vec<(PathBuf, qk_core::EntryKind, u32)> = Vec::new();
        if self.in_recent() {
            if let Some(entry) = self.recent_entry() {
                wanted.push((entry.path.clone(), entry.kind, 0));
            }
        } else if self.in_results() {
            if let Some(hit) = self.w.search_selected.and_then(|i| self.w.search_hits.get(i)) {
                wanted.push((hit.path.clone(), hit.kind, 0));
            }
        } else if self.in_trash() {
            if let Some(row) = self.w.trash_place.selected_row() {
                wanted.push((row.entry.path.clone(), row.entry.kind, 0));
            }
        } else if let Some(entry) = self.columns().selected_entry() {
            wanted.push((entry.path.clone(), entry.kind, 0));
        } else if self.w.pane_folder || self.config.pane_pinned {
            // The pane describes the open folder itself.
            wanted.push((self.focus_dir(), qk_core::EntryKind::Dir, 0));
        }
        wanted.extend(self.w.quicklook.wanted());
        if let Some(first) = self.ops.dialog.as_ref().and_then(|d| d.shown()) {
            for (path, is_dir) in [(&first.source, first.source_is_dir), (&first.target, first.target_is_dir)] {
                let kind = if is_dir { qk_core::EntryKind::Dir } else { qk_core::EntryKind::File };
                wanted.push((path.clone(), kind, 0));
            }
        }
        for (path, kind, page) in wanted {
            if let Some(generation) = self.previews.want(&path, page) {
                self.service.preview(path, kind, page, generation);
            }
        }
    }

    pub(super) fn drain_index_events(&mut self) {
        let Some(rx) = &self.index_events else { return };
        let events: Vec<_> = rx.try_iter().collect();
        if !events.is_empty() {
            self.counts_stale = true;
            self.tag_counts_stale = true;
        }
        for event in events {
            self.index_state = match event {
                // The very first run opens on the welcome while the index is built.
                qk_index::IndexEvent::Started { fresh } => {
                    if fresh && self.focus_path() == home() {
                        self.w.welcome = Some((self.w.active, home()));
                    }
                    IndexState::Building { scanned: 0 }
                }
                qk_index::IndexEvent::Progress { scanned } => IndexState::Building { scanned },
                qk_index::IndexEvent::Ready { total } => {
                    // Saved results may have changed during reconciliation; a
                    // search inside files does not read the index.
                    if !matches!(self.w.search_query_done, Some(SearchQuery::Content(_))) {
                        self.w.search_query_done = None;
                    }
                    IndexState::Ready { total }
                }
                qk_index::IndexEvent::Error(_) => IndexState::Failed,
                qk_index::IndexEvent::Rescan(roots) => {
                    self.service.sizes_rescan(roots);
                    continue;
                }
                qk_index::IndexEvent::Updated(paths) => {
                    self.service.sizes_changed(paths);
                    // A tag may have changed on disk: the tag listing asks again.
                    if self.w.tag_filter.is_some() {
                        self.w.search_query_done = None;
                    }
                    continue;
                }
            };
        }
    }

    /// Tag counts, and the files of a tag being deleted: those come off the
    /// files, and then the tag off the config.
    pub(super) fn drain_tag_answers(&mut self, ctx: &egui::Context) {
        for answer in self.searcher.drain_tags() {
            match answer {
                TagAnswer::Counts(counts, tagged) => {
                    self.tagged_files = Some(tagged);
                    // A tag no file carries counts as none, not as unknown.
                    self.tag_counts = self.config.tags.iter().map(|tag| (tag.bit, 0)).collect();
                    self.tag_counts.extend(counts);
                }
                TagAnswer::Paths(bit, paths) => {
                    let Some(at) = self.dropping_tags.iter().position(|(_, b)| *b == bit) else { continue };
                    let (id, _) = self.dropping_tags.remove(at);
                    if !paths.is_empty() {
                        self.service.drop_tag(id.clone(), paths);
                    }
                    let mut config = self.config.clone();
                    config.tags.retain(|tag| tag.id != id);
                    self.apply_config(config, ctx);
                    // The freed bit may go to a new tag: its old count goes with it.
                    self.tag_counts.remove(&bit);
                    self.tag_counts_stale = true;
                }
            }
        }
    }

    /// Takes the searcher's answers; stale ones (an older query) are dropped.
    /// `shared`: this window also takes the app's name searcher and path
    /// suggester; a name answer for another window's question goes to it.
    pub(super) fn drain_search(&mut self, shared: bool) {
        if shared {
            for answer in self.suggester.drain() {
                if let Some(path_box) = self.w.chrome.path.as_mut() {
                    path_box.answer(&answer.text, answer.suggestions, answer.typed_is_dir);
                }
            }
        }
        let content = self.w.content.drain().into_iter().map(|done| {
            let query = SearchQuery::Content(done.query);
            let (hits, snippets): (Vec<_>, Vec<_>) = done.hits.into_iter().unzip();
            let snippets: Vec<_> = hits.iter().map(|hit: &qk_index::IndexHit| hit.path.clone()).zip(snippets).collect();
            let capped = done.capped;
            let missing_rg = done.missing_rg;
            (crate::service::SearchDone { query, hits, elapsed_ms: done.elapsed_ms }, Some((snippets, done.done, capped, missing_rg)))
        });
        let names = if shared { self.searcher.drain() } else { Vec::new() };
        let answers: Vec<SearchAnswer> = names.into_iter().map(|done| (done, None)).chain(content).collect();
        let mut left = self.take_search_answers(answers);
        for index in 0..self.windows.len() {
            if left.is_empty() {
                break;
            }
            self.in_window(Some(index), |app| left = app.take_search_answers(std::mem::take(&mut left)));
        }
    }

    /// Shows the answers to this window's question; returns the others.
    pub(super) fn take_search_answers(&mut self, answers: Vec<SearchAnswer>) -> Vec<SearchAnswer> {
        let mut left = Vec::new();
        for (done, found) in answers {
            if Some(&done.query) != self.results_query().as_ref() {
                left.push((done, found));
                continue;
            }
            let cut = found.as_ref().is_some_and(|(_, _, capped, _)| *capped);
            if let Some((snippets, finished, _, missing_rg)) = found {
                self.w.search_snippets = snippets.into_iter().collect();
                self.w.search_running = !finished;
                self.w.search_missing_rg = missing_rg;
            } else if matches!(done.query, SearchQuery::Name { walk_disk: true, .. }) {
                self.w.search_running = false;
                self.w.search_missing_rg = false;
            } else {
                self.w.search_missing_rg = false;
            }
            // An answer to the same question again (a tag changed) keeps the
            // selected file; a new question starts at the top.
            if Some(&done.query) != self.w.search_answered.as_ref() {
                self.w.search_selected = None;
                self.w.search_selected_set.clear();
                self.w.search_anchor = None;
            }
            self.w.search_answered = Some(done.query);
            self.w.search_capped = cut || done.hits.len() > SEARCH_LIMIT;
            self.w.search_ranked = done.hits;
            self.w.search_ranked.truncate(SEARCH_LIMIT);
            self.order_search_hits();
            if self.w.search_selected.is_none() && !self.w.search_hits.is_empty() {
                self.w.search_selected = Some(0);
            }
            self.w.search_ms = Some(done.elapsed_ms);
        }
        left
    }

}

