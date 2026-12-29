use std::path::PathBuf;

use egui::ViewportCommand;

use qk_core::OpRequest;
use qk_ui::fav_editor::{self, FavEditor, FavEditorAction};
use qk_ui::tag_editor::{self, TagEditor, TagEditorAction};
use qk_ui::theme::Palette;
use qk_ui::{
    ConflictDecision, DiskView, MenuAction,
    ProgressView,
    ToastAction, ops_ui, resize_borders, window_outline,
};

use crate::service::DiskRequest;

use super::QuackApp;
use super::state::*;
use super::{TOAST_TTL, TYPE_AHEAD_TTL};

impl QuackApp {
    pub(super) fn batch_rename_dialog(&mut self, ctx: &egui::Context, palette: &qk_ui::Palette) {
        use qk_ui::batch_rename::BatchAction;
        let Some(state) = self.w.batch_rename.as_mut() else { return };
        match qk_ui::batch_rename::batch_rename(ctx, palette, state) {
            Some(BatchAction::Rename(pairs)) => {
                self.w.batch_parked = self.w.batch_rename.take();
                if !pairs.is_empty() {
                    self.start_op(OpRequest::RenameMany { pairs }, false);
                }
            }
            Some(BatchAction::Cancel) => self.w.batch_rename = None,
            None => {}
        }
    }

    /// The picker's bar, in place of the status bar.
    pub(super) fn picker_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, palette: &Palette) {
        let picked = self.picked();
        let storing = self.picker.as_ref().is_some_and(crate::picker::Session::storing);
        let dir = self.picker_dir(storing);
        let Some(session) = &mut self.picker else { return };
        match session.poll(dir.as_deref()) {
            Some(crate::picker::Check::Ready(paths)) => session.finish(paths),
            Some(crate::picker::Check::Exists(paths, existing)) => session.confirm = Some((paths, existing)),
            Some(crate::picker::Check::Refused(why)) => {
                session.error = Some(why);
                // The name takes the keyboard back, so Enter stays with it.
                session.fresh = session.saving();
            }
            None => {}
        }
        // A file clicked while saving lends its name, once per click.
        if let [entry] = picked.as_slice() {
            if session.saving() && !entry.is_dir() && session.named_from.as_ref() != Some(&entry.path) {
                if let Some(name) = entry.name.to_str() {
                    session.name = name.to_string();
                    session.error = None;
                }
                session.named_from = Some(entry.path.clone());
            }
        }
        let counted = picked.len();
        let summary = match counted {
            0 => String::new(),
            1 => tr!("1 selected", "1 selecionado").to_string(),
            n => trf!("{n} selected", "{n} selecionados"),
        };
        let accept_enabled = match session.request.mode {
            qk_core::picker::PickMode::Save => dir.is_some() && !session.name.trim().is_empty(),
            qk_core::picker::PickMode::SaveFiles => dir.is_some(),
            qk_core::picker::PickMode::Open if session.request.directory => dir.is_some(),
            qk_core::picker::PickMode::Open => !picked.is_empty(),
        };
        let confirm = session.confirm.as_ref().map(|(_, existing)| match existing.as_slice() {
            [one] => trf!("Replace “{}”?", "Substituir “{}”?", one.file_name().unwrap_or_default().to_string_lossy()),
            many => trf!("Replace {} files?", "Substituir {} arquivos?", many.len()),
        });
        let filters: Vec<String> = session.request.filters.iter().map(|f| f.name.clone()).collect();
        let accept_label = session.accept_label().to_string();
        let saving = session.saving();
        let typed = session.name.clone();
        let choices = session
            .request
            .choices
            .iter()
            .zip(&session.values)
            .map(|(c, value)| qk_ui::picker_bar::ChoiceView { id: &c.id, label: &c.label, options: &c.options, value })
            .collect();
        let bar = qk_ui::picker_bar::PickerBar {
            name: saving.then_some(&mut session.name),
            fresh: &mut session.fresh,
            summary,
            filters: &filters,
            filter: session.filter,
            choices,
            accept_label: &accept_label,
            accept_enabled,
            error: session.error.as_deref(),
            confirm,
        };
        let mut actions = Vec::new();
        egui::Panel::bottom("quack-picker")
            .exact_size(qk_ui::picker_bar::BAR_H)
            .frame(egui::Frame::NONE.fill(palette.chrome))
            .show(ui, |ui| {
                actions = qk_ui::picker_bar::show(ui, palette, bar);
            });
        if let Some(session) = &mut self.picker {
            if session.name != typed {
                session.error = None;
            }
        }
        for action in actions {
            use qk_ui::picker_bar::PickerAction;
            match action {
                PickerAction::Accept => self.picker_accept(ctx),
                PickerAction::Cancel => {
                    let Some(session) = &mut self.picker else { continue };
                    if session.confirm.take().is_none() {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    } else {
                        // Back to the name, selected for a new one.
                        session.fresh = true;
                    }
                }
                PickerAction::Filter(index) => {
                    let Some(session) = &mut self.picker else { continue };
                    session.filter = Some(index);
                    if session.saving() {
                        session.name = qk_core::picker::swap_extension(&session.name, &session.request.filters[index]);
                    }
                    self.service.set_pick_show(session.show());
                    self.reload();
                }
                PickerAction::Choice(id, value) => {
                    let Some(session) = &mut self.picker else { continue };
                    if let Some(at) = session.request.choices.iter().position(|c| c.id == id) {
                        session.values[at] = value;
                    }
                }
            }
        }
    }

    /// Select by pattern, drawn over the folder.
    pub(super) fn select_pattern_dialog(&mut self, ctx: &egui::Context, palette: &qk_ui::Palette) {
        use qk_ui::select_pattern::SelectAction;
        if self.w.select_pattern.is_none() {
            return;
        }
        let screen = ctx.content_rect();
        let left = screen.left() + self.side_widths(palette, screen.width()).0;
        let center_x = (left + screen.right()) / 2.0;
        let bottom = screen.bottom() - palette.m.status_h - 205.0;
        let Some((state, _, _)) = self.w.select_pattern.as_mut() else { return };
        let Some(action) = qk_ui::select_pattern::select_pattern(ctx, palette, state, center_x, bottom) else { return };
        match action {
            SelectAction::Changed(text) => {
                let items = if text.is_empty() { None } else { Some(self.matching(&text)) };
                let Some((_, before, cursor)) = self.w.select_pattern.as_ref() else { return };
                let (count, (items, cursor)) = match items {
                    Some(items) => (items.len(), (items, None)),
                    None => (0, self.indices_of(before, cursor.as_ref())),
                };
                if let Some((state, _, _)) = self.w.select_pattern.as_mut() {
                    state.count.0 = count;
                }
                self.select_items(items, cursor);
            }
            SelectAction::Apply => self.w.select_pattern = None,
            SelectAction::Invert => {
                self.w.select_pattern = None;
                self.invert_selection();
            }
            SelectAction::Cancel => {
                if let Some((_, before, cursor)) = self.w.select_pattern.take() {
                    let (items, cursor) = self.indices_of(&before, cursor.as_ref());
                    self.select_items(items, cursor);
                }
            }
        }
    }

    /// The disk dialogs: Format's answer, the password, and the check's progress.
    pub(super) fn disk_dialogs(&mut self, ctx: &egui::Context, palette: &qk_ui::Palette) {
        use qk_ui::disk_dialogs::{FormatAction, UnlockAction, WriteAction};
        match self.w.disk_dialog.as_mut() {
            Some(DiskDialog::Format(dialog)) => match qk_ui::disk_dialogs::format_dialog(ctx, palette, dialog) {
                Some(FormatAction::Format(label)) => {
                    let Some(DiskDialog::Format(dialog)) = self.w.disk_dialog.take() else { return };
                    // The device node may now be another disk: the same size and place, or nothing.
                    let same = self.disks.iter().find(|d| {
                        d.path == dialog.path && Self::disk_key(d) == dialog.device && d.size == dialog.size
                    });
                    let Some(disk) = same.cloned() else {
                        self.notify(tr!("The disk changed; open Format again", "O disco mudou; abra Formatar de novo"));
                        return;
                    };
                    if !self.claim_disk(&dialog.device) {
                        return;
                    }
                    self.release_disk(&disk);
                    self.notify(trf!("Formatting “{}”…", "Formatando “{}”…", dialog.name));
                    let fstype = dialog.fstype().to_string();
                    self.service.disk(DiskRequest::Format { device: dialog.device, path: dialog.path, fstype, label });
                }
                Some(FormatAction::Cancel) => self.w.disk_dialog = None,
                None => {}
            },
            Some(DiskDialog::Unlock(dialog)) => match qk_ui::disk_dialogs::unlock_dialog(ctx, palette, dialog) {
                Some(UnlockAction::Unlock(passphrase)) => {
                    let Some(DiskDialog::Unlock(dialog)) = self.w.disk_dialog.take() else { return };
                    if self.claim_disk(&dialog.device) {
                        let (device, path) = (dialog.device, dialog.path);
                        self.remember_place(device.clone());
                        self.service.disk(DiskRequest::Unlock { device, path, passphrase: passphrase.into() });
                    }
                }
                Some(UnlockAction::Cancel) => self.w.disk_dialog = None,
                None => {}
            },
            Some(DiskDialog::Checking { name, progress, cancel, .. })
                if qk_ui::disk_dialogs::check_dialog(ctx, palette, name, *progress) =>
            {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                self.w.disk_dialog = None;
            }
            Some(DiskDialog::Write(dialog)) => match qk_ui::disk_dialogs::write_dialog(ctx, palette, dialog) {
                Some(WriteAction::Write(drive)) => {
                    let Some(DiskDialog::Write(dialog)) = self.w.disk_dialog.take() else { return };
                    let on_drive: Vec<DiskView> =
                        self.disks.iter().filter(|d| d.disk.as_deref() == Some(drive.device.as_path())).cloned().collect();
                    let busy = on_drive.iter().any(|d| self.disk_busy.contains(&Self::disk_key(d)));
                    if busy {
                        self.notify(tr!("The disk is busy with another action", "O disco está ocupado com outra ação"));
                        return;
                    }
                    if !self.claim_disk(&drive.device) {
                        return;
                    }
                    // Its partitions are busy too: nothing else reaches the disk while it is written.
                    let keys: Vec<PathBuf> = on_drive.iter().map(Self::disk_key).collect();
                    self.disk_busy.extend(keys.iter().cloned());
                    self.write_claims.insert(drive.device.clone(), keys);
                    for disk in &on_drive {
                        self.release_disk(disk);
                        // The write unmounts it at once: no tab stays on a folder that is gone.
                        if disk.mounted {
                            self.leave_disk(&disk.path, ctx);
                        }
                    }
                    self.start_op(OpRequest::WriteImage { image: dialog.image, device: drive.device, expected_size: drive.size }, false);
                }
                Some(WriteAction::Cancel) => self.w.disk_dialog = None,
                None => {}
            },
            Some(DiskDialog::Checking { .. }) | None => {}
        }
    }

    /// A paste that met files of the same name waits on this.
    pub(super) fn conflict_dialog(&mut self, ctx: &egui::Context, palette: &Palette) {
        if self.focused_viewport != self.w.viewport {
            return;
        }
        if let Some(dialog) = &mut self.ops.dialog {
            if let Some(decision) = ops_ui::conflict_dialog(ctx, palette, dialog, &mut self.previews) {
                if decision == ConflictDecision::Cancel || dialog.answer(decision) {
                    self.resolve_conflict(decision);
                }
            }
        }
    }

    /// What floats over any page: the operations, the toast, the window edges.
    pub(super) fn floating(&mut self, ctx: &egui::Context, palette: &Palette) {
        let screen = ctx.content_rect();
        let (views, rows): (Vec<ProgressView>, Vec<OpRow>) = self.ops.running.iter().flat_map(RunningOp::rows).unzip();
        if !views.is_empty() {
            let corner = egui::pos2(screen.right() - 14.0, screen.bottom() - palette.m.status_h - 12.0);
            if let Some(index) = ops_ui::ops_panel(ctx, palette, &views, corner) {
                self.close_op_row(rows[index]);
            }
        }
        if let Some((text, at)) = &self.w.type_ahead {
            // Test hook: the pill held on screen for a capture.
            let held = cfg!(feature = "test-hooks") && std::env::var_os("QUACK_DEBUG_TYPE_AHEAD").is_some();
            let left = if held { TYPE_AHEAD_TTL } else { TYPE_AHEAD_TTL.saturating_sub(at.elapsed()) };
            if left.is_zero() {
                self.w.type_ahead = None;
            } else {
                ctx.request_repaint_after(left);
                let x = screen.left() + self.side_widths(palette, screen.width()).0 + 22.0;
                let corner = egui::pos2(x, screen.bottom() - palette.m.status_h - 17.0);
                qk_ui::select_pattern::type_ahead_pill(ctx, palette, corner, text);
            }
        }
        if let Some(toast) = self.w.toast.clone() {
            let left = TOAST_TTL.saturating_sub(toast.at.elapsed());
            if left.is_zero() {
                self.w.toast = None;
            } else {
                ctx.request_repaint_after(left);
                let bottom = egui::pos2(screen.center().x, screen.bottom() - palette.m.status_h - 20.0);
                match ops_ui::toast(ctx, palette, toast.icon, &toast.text, toast.undo, bottom) {
                    Some(ToastAction::Undo) => self.undo(),
                    Some(ToastAction::Close) => self.w.toast = None,
                    None => {}
                }
            }
        }
        resize_borders(ctx, screen);
        window_outline(ctx, palette);
    }

    /// Drains menu requests and opens the paths captured by the picker.
    pub(super) fn app_picker(&mut self, ctx: &egui::Context, palette: &Palette) {
        for path in qk_ui::app_picker::take_wanted(ctx) {
            self.service.apps(crate::apps::AppRequest::Menu(path));
        }
        if qk_ui::menu::take_templates_wanted(ctx) {
            self.service.apps(crate::apps::AppRequest::Templates);
        }
        if self.ops.dialog.is_some() { return; }
        let answer = self.w.app_picker.as_mut().and_then(|(_, picker, _)| qk_ui::app_picker::show(ctx, palette, picker));
        if let Some(answer) = answer {
            if let Some((_, picker, paths)) = self.w.app_picker.take() {
                if let qk_ui::app_picker::AppPickerAction::Open(app_id) = answer {
                    self.launch(crate::apps::AppRequest::Open { app_id, paths, always: picker.always });
                }
            }
        }
    }

    /// Opens the new-tag editor hanging from `at`; the tag it makes goes onto
    /// `paths`. With every bit taken there is no room for one more.
    pub(super) fn open_tag_editor(&mut self, at: egui::Pos2, paths: Vec<PathBuf>) {
        if self.config.tags.len() >= qk_core::tags::MAX_TAGS {
            return;
        }
        let used: Vec<String> = self.config.tags.iter().map(|tag| tag.color.clone()).collect();
        self.w.new_tag = Some((TagEditor::new(at, &used), paths));
    }

    pub(super) fn tag_editor(&mut self, ctx: &egui::Context, palette: &Palette) {
        self.w.sidebar.new_tag_open = self.w.new_tag.is_some();
        let Some((editor, _)) = self.w.new_tag.as_mut() else { return };
        let Some(answer) = tag_editor::show(ctx, palette, editor) else { return };
        let Some((_, paths)) = self.w.new_tag.take() else { return };
        self.w.sidebar.new_tag_open = false;
        let TagEditorAction::Create { name, color } = answer else { return };
        let Some(bit) = qk_core::tags::free_bit(&self.config.tags) else { return };
        let id = qk_core::tags::new_id(&self.config.tags);
        let mut config = self.config.clone();
        config.tags.push(qk_core::TagDef { id: id.clone(), name, color, bit });
        self.apply_config(config, ctx);
        if !paths.is_empty() {
            self.service.add_tag(paths, id);
        }
    }

    /// Applies `edit` to the favorites; when it changed something the whole
    /// list is saved, the default folders included.
    pub(super) fn edit_favorites(&mut self, ctx: &egui::Context, edit: impl FnOnce(&mut Vec<qk_core::Favorite>) -> bool) {
        let mut list = self.favorites.clone();
        if !edit(&mut list) {
            return;
        }
        let mut config = self.config.clone();
        config.favorites = Some(list);
        self.apply_config(config, ctx);
    }

    pub(super) fn add_favorite(&mut self, dir: PathBuf, at: Option<usize>, ctx: &egui::Context) {
        if !qk_core::favorites::storable(&dir) {
            self.notify(tr!("This folder's name can't be saved in the favorites", "Esta pasta tem um nome que não dá para guardar nos favoritos"));
            return;
        }
        self.edit_favorites(ctx, |list| qk_core::favorites::add(list, &dir, at));
    }

    /// A favorite's menu, by its place in the list.
    pub(super) fn favorite_menu(&mut self, index: usize, action: MenuAction, at: egui::Pos2, ctx: &egui::Context) {
        let Some(favorite) = self.favorites.get(index).cloned() else { return };
        match action {
            MenuAction::OpenInNewTab => {
                self.w.unmounted = None;
                self.new_tab();
                self.navigate_to(favorite.path, ctx);
            }
            MenuAction::OpenInTerminal => self.check_path(favorite.path, PathIntent::Terminal),
            MenuAction::ChangeIcon | MenuAction::Rename => {
                self.w.fav_editor = Some((FavEditor::new(at, index, &favorite.name, favorite.icon), favorite.path));
                self.w.sidebar.editing = Some(index);
            }
            MenuAction::RemoveFavorite => {
                self.edit_favorites(ctx, |list| qk_core::favorites::remove(list, index).is_some());
            }
            _ => {}
        }
    }

    pub(super) fn fav_editor(&mut self, ctx: &egui::Context, palette: &Palette) {
        self.w.sidebar.editing = self.w.fav_editor.as_ref().map(|(editor, _)| editor.index);
        let Some((editor, _)) = self.w.fav_editor.as_mut() else { return };
        let Some(answer) = fav_editor::show(ctx, palette, editor) else { return };
        let Some((_, path)) = self.w.fav_editor.take() else { return };
        self.w.sidebar.editing = None;
        let FavEditorAction::Save { name, icon } = answer else { return };
        // By folder, not by place: the list may have moved meanwhile.
        let Some(index) = self.favorites.iter().position(|f| f.path == path) else { return };
        self.edit_favorites(ctx, |list| {
            let renamed = list.get(index).is_some_and(|f| f.name != name) && qk_core::favorites::rename(list, index, &name);
            let changed = list.get(index).is_some_and(|f| f.icon != icon) && qk_core::favorites::set_icon(list, index, icon);
            renamed || changed
        });
    }

    pub(super) fn server_prompt(&mut self, ctx: &egui::Context, palette: &Palette) {
        if self.ops.dialog.is_some() || self.w.app_picker.is_some() || self.w.new_tag.is_some() || self.w.group.is_some() || self.w.pages.is_some() { return; }
        let Some(dialog) = self.w.network_dialog.as_mut() else { return };
        let answer = qk_ui::network_prompt::show(ctx, palette, &mut dialog.field, &self.config.servers);
        let Some(answer) = answer else { return };
        let dialog = self.w.network_dialog.take().unwrap();
        match answer {
            qk_ui::network_prompt::NetworkAction::Cancel => {
                if let Some(id) = dialog.id {
                    self.network_pending.remove(&id);
                    self.network_uris.remove(&id);
                    self.service.network(crate::network::Request::Cancel(id));
                }
            }
            qk_ui::network_prompt::NetworkAction::Submit { value, save_keyring } => {
                if let Some(id) = dialog.id {
                    if save_keyring && !value.is_empty() {
                        if let Some(uri) = self.network_uris.get(&id).cloned() {
                            let mut secret = value.clone();
                            let _ = std::thread::Builder::new().name("qk-keyring".into()).spawn(move || {
                                let label = format!("Quack ({uri})");
                                crate::network::secret_tool_store(&uri, &label, &secret);
                                qk_ui::deco::wipe_secret_field(&mut secret);
                            });
                        }
                    }
                    self.service.network(crate::network::Request::Answer { id, prompt: dialog.prompt, value: Some(value) });
                    self.w.network_dialog = Some(NetworkDialog { field: qk_ui::network_prompt::NetworkPrompt::working(), ..dialog });
                } else {
                    match qk_core::network::server_uri(&value) {
                        Ok(uri) => self.connect_server(self.w.active, uri),
                        Err(error) => { self.notify(error); self.w.network_dialog = Some(NetworkDialog { field: qk_ui::network_prompt::NetworkPrompt::address(), ..dialog }); }
                    }
                }
            }
        }
    }

    /// The dialog that waits for `id`, in whichever window it is.
    pub(super) fn phone(&mut self, id: u64) -> Option<&mut PhoneDialog> {
        std::iter::once(&mut self.w).chain(&mut self.windows).filter_map(|w| w.phone.as_mut()).find(|phone| phone.id == id)
    }

    pub(super) fn phone_dialog(&mut self, ctx: &egui::Context, palette: &Palette) {
        if self.ops.dialog.is_some() {
            return;
        }
        let Some(PhoneDialog { offer: Some(ready), sent, .. }) = &self.w.phone else { return };
        let (offer, entry) = &**ready;
        if ops_ui::phone_dialog(ctx, palette, &mut self.thumbs, &offer.code, entry, *sent) {
            self.w.phone = None;
        }
    }

    pub(super) fn archive_dialogs(&mut self, ctx: &egui::Context, palette: &Palette) {
        if let Some(dialog) = self.w.compress_dialog.as_mut().filter(|_| self.ops.dialog.is_none()) {
            match ops_ui::compress_dialog(
                ctx,
                palette,
                &mut dialog.name,
                &mut dialog.format,
                &mut dialog.level,
                &mut dialog.password,
                &mut dialog.fresh,
            ) {
                Some(true) => {
                    let name = dialog.name.trim().to_string();
                    if name.is_empty()
                        || name == "."
                        || name == ".."
                        || name.contains('/')
                        || name.contains('\0')
                    {
                        self.notify(tr!("Invalid file name", "Nome de arquivo inválido"));
                        return;
                    }
                    if let Some(mut d) = self.w.compress_dialog.take() {
                        let dest = d.dest_dir.join(&name);
                        let password = (!d.password.is_empty() && d.format.supports_password())
                            .then(|| qk_core::ops::SecretString::new(std::mem::take(&mut d.password)));
                        let options = qk_core::ops::CompressOptions {
                            format: d.format,
                            level: d.level,
                            password,
                        };
                        self.start_op(OpRequest::Compress { sources: d.sources.clone(), dest, options }, false);
                    }
                }
                Some(false) => self.w.compress_dialog = None,
                None => {}
            }
        }

        if let Some(dialog) = self.w.archive_password.as_mut().filter(|_| self.ops.dialog.is_none()) {
            let name = dialog.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match ops_ui::archive_password_dialog(
                ctx,
                palette,
                &name,
                &mut dialog.password,
                dialog.error.as_deref(),
                &mut dialog.fresh,
            ) {
                Some(true) => {
                    if let Some(mut d) = self.w.archive_password.take() {
                        let pw = Some(qk_core::ops::SecretString::new(std::mem::take(&mut d.password)));
                        let req = match d.selected.take() {
                            Some(entries) => OpRequest::ExtractSelected {
                                archive: d.archive.clone(),
                                dest_dir: d.dest_dir.clone(),
                                entries,
                                password: pw,
                            },
                            None => OpRequest::Extract {
                                archive: d.archive.clone(),
                                dest_dir: d.dest_dir.clone(),
                                password: pw,
                            },
                        };
                        self.start_op(req, false);
                    }
                }
                Some(false) => self.w.archive_password = None,
                None => {}
            }
        }
    }

}

