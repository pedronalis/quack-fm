use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;


use qk_core::home;
use qk_ui::{
    DiskView, IndexState, MenuAction,
};

use crate::service::{
    DiskOutcome, DiskRequest, DiskVerb,
};

use super::QuackApp;
use super::state::*;
use super::navigation::*;

impl QuackApp {
    /// What the main area shows now.
    pub(super) fn main_area(&self) -> MainArea {
        if self.unmounted_disk().is_some() {
            MainArea::Unmounted
        } else if self.in_trash() {
            MainArea::Trash
        } else if self.welcome_shown() {
            MainArea::Welcome
        } else if self.in_recent() {
            MainArea::Recent
        } else if self.in_results() {
            MainArea::Search
        } else if self.w.dupes.is_some() {
            MainArea::Dupes
        } else if self.w.compare.is_some() {
            MainArea::Compare
        } else if self.w.tabs[self.w.active].split.is_some() {
            MainArea::Split
        } else {
            MainArea::Folder
        }
    }

    /// Whether the open folder is the trash, shown as its own place.
    pub(super) fn in_trash(&self) -> bool {
        !self.in_results()
            && self.unmounted_disk().is_none()
            && self.trash.as_deref() == Some(self.focus_path())
    }

    /// The unmounted disk on screen: only while its tab and folder are still
    /// the ones it was opened over, and the disk is still unmounted.
    pub(super) fn unmounted_disk(&self) -> Option<&DiskView> {
        let place = self.w.unmounted.as_ref()?;
        if place.tab != self.w.active || self.in_results() || self.focus_path() != place.over {
            return None;
        }
        self.disks.iter().find(|d| !d.mounted && d.path == place.device)
    }

    /// The welcome is on screen: first run, index still building, nothing
    /// moved yet.
    pub(super) fn welcome_shown(&self) -> bool {
        self.w.welcome.as_ref().is_some_and(|(tab, dir)| {
            *tab == self.w.active && *dir == self.focus_path() && !self.in_results() && self.w.unmounted.is_none()
        }) && matches!(self.index_state, IndexState::Building { .. } | IndexState::Unknown)
    }

    /// Leaving the disk's place in any way forgets it, so coming back to the
    /// folder under it shows the folder.
    pub(super) fn drop_stale_unmounted(&mut self) {
        let stale = self.w.unmounted.as_ref().is_some_and(|place| {
            place.tab != self.w.active || self.in_results() || self.focus_path() != place.over
        });
        if stale {
            self.w.unmounted = None;
        }
        if self.w.welcome.is_some() && !self.welcome_shown() {
            self.w.welcome = None;
        }
    }

    pub(super) fn show_unmounted(&mut self, device: PathBuf) {
        if let Some(disk) = self.disks.iter().find(|d| d.path == device && d.locked).cloned() {
            self.ask_unlock(&disk, None);
            return;
        }
        self.w.pending_path = None;
        self.leave_tag_filter();
        self.clear_results();
        self.w.unmounted = Some(UnmountedPlace { device, tab: self.w.active, over: self.focus_dir() });
    }

    pub(super) fn mount_shown(&mut self) {
        let Some(disk) = self.unmounted_disk().cloned() else { return };
        if disk.fstype.is_none() {
            self.disk_menu(disk.path, MenuAction::DiskFormat);
            return;
        }
        let device = disk.path;
        if self.disk_busy.insert(device.clone()) {
            self.service.mount(device);
        }
    }

    /// The key `disk_busy` holds while an action on a disk runs: its
    /// device, which stays the same mounted or not.
    pub(super) fn disk_key(disk: &DiskView) -> PathBuf {
        disk.device.clone().unwrap_or_else(|| disk.path.clone())
    }

    /// Mounts a disc image read-only and opens it, from the menu or a double click.
    pub(super) fn open_as_disk(&mut self, image: PathBuf) {
        if self.claim_disk(&image) {
            self.remember_place(image.clone());
            self.notify(tr!("Opening the image…", "Abrindo a imagem…"));
            self.service.disk(DiskRequest::OpenImage(image));
        }
    }

    /// Marks the disk busy; false (and says so) when an action already runs on it.
    pub(super) fn claim_disk(&mut self, device: &Path) -> bool {
        let free = self.disk_busy.insert(device.to_path_buf());
        if !free {
            self.notify(tr!("The disk is busy with another action", "O disco está ocupado com outra ação"));
        }
        free
    }

    /// An item of a disk's menu in the sidebar; `path` is its row's.
    pub(super) fn disk_menu(&mut self, path: PathBuf, action: MenuAction) {
        let Some(disk) = self.disks.iter().find(|d| d.path == path).cloned() else { return };
        let device = Self::disk_key(&disk);
        match action {
            MenuAction::OpenInDisks => self.service.disk(DiskRequest::OpenInDisks(device)),
            _ if self.disk_busy.contains(&device) => self.notify(tr!("The disk is busy with another action", "O disco está ocupado com outra ação")),
            MenuAction::DiskMount if disk.locked => self.ask_unlock(&disk, None),
            MenuAction::DiskMount => {
                self.disk_busy.insert(device.clone());
                self.service.mount(device);
            }
            MenuAction::DiskUnmount => self.eject(path),
            MenuAction::DiskRename => {
                self.w.sidebar.disk_rename = Some(qk_ui::InlineEdit::new(path, disk.label, true, false));
            }
            MenuAction::DiskFormat => {
                self.w.disk_dialog = Some(DiskDialog::Format(qk_ui::disk_dialogs::FormatDialog::new(
                    device,
                    path,
                    disk.label,
                    disk.size,
                    disk.fstype.as_deref(),
                )));
            }
            MenuAction::DiskCheck => {
                self.release_disk(&disk);
                self.disk_busy.insert(device.clone());
                let cancel = Arc::new(AtomicBool::new(false));
                self.w.disk_dialog =
                    Some(DiskDialog::Checking { device: device.clone(), name: disk.label, progress: None, cancel: cancel.clone() });
                self.service.disk(DiskRequest::Check { device, path, cancel });
            }
            MenuAction::DiskPowerOff => {
                self.release_disk(&disk);
                self.disk_busy.insert(device.clone());
                self.service.disk(DiskRequest::PowerOff { device, path });
            }
            _ => {}
        }
    }

    /// Notes where the window is while `device` opens: see `opening`.
    pub(super) fn remember_place(&mut self, device: PathBuf) {
        let over = self.focus_path().to_path_buf();
        self.opening.retain(|p| p.device != device);
        self.opening.push(UnmountedPlace { device, tab: self.w.active, over });
    }

    /// Whether the window is still where it was when `device` began to open.
    pub(super) fn stayed(&mut self, device: &Path) -> bool {
        let Some(at) = self.opening.iter().position(|p| p.device == device) else { return false };
        let place = self.opening.remove(at);
        place.tab == self.w.active && place.over == self.focus_path() && self.w.unmounted.is_none()
    }

    /// The image is a disk now: its folder opens if the window stayed put.
    pub(super) fn image_opened(&mut self, image: PathBuf, result: Result<PathBuf, String>, ctx: &egui::Context) {
        self.disk_busy.remove(&image);
        match result {
            Ok(point) if self.stayed(&image) => self.navigate_to(point, ctx),
            Ok(_) => {}
            Err(error) => self.notify(trf!("Could not open the image: {error}", "Não foi possível abrir a imagem: {error}")),
        }
        self.service.refresh_status(self.status_targets());
    }

    /// The password prompt for a locked disk; `error` says why the last try failed.
    pub(super) fn ask_unlock(&mut self, disk: &DiskView, error: Option<String>) {
        let dialog =
            qk_ui::disk_dialogs::UnlockDialog::new(Self::disk_key(disk), disk.path.clone(), disk.label.clone(), error);
        self.w.disk_dialog = Some(DiskDialog::Unlock(dialog));
    }

    /// The locked disk is open and mounted: its folder opens.
    pub(super) fn unlocked(&mut self, device: PathBuf, path: PathBuf, result: Result<PathBuf, String>, ctx: &egui::Context) {
        self.disk_busy.remove(&device);
        let stayed = self.stayed(&device);
        match result {
            Ok(point) if stayed => self.navigate_to(point, ctx),
            Ok(_) => {}
            Err(error) if error == tr!("Wrong password", "Senha incorreta") => {
                if let Some(disk) = self.disks.iter().find(|d| d.path == path).cloned() {
                    self.ask_unlock(&disk, Some(error));
                }
            }
            Err(error) => self.notify(trf!("Could not unlock: {error}", "Não foi possível desbloquear: {error}")),
        }
        self.service.refresh_status(self.status_targets());
    }

    /// Quick Look playing from the disk (any of its partitions) would keep it busy.
    pub(super) fn release_disk(&mut self, disk: &DiskView) {
        let on_disk = |d: &&DiskView| d.mounted && (d.path == disk.path || (d.disk.is_some() && d.disk == disk.disk));
        let points: Vec<PathBuf> = self.disks.iter().filter(on_disk).map(|d| d.path.clone()).collect();
        for w in std::iter::once(&mut self.w).chain(self.windows.iter_mut()) {
            if w.quicklook.path().is_some_and(|p| points.iter().any(|point| p.starts_with(point))) {
                w.quicklook.close();
            }
        }
    }

    /// The disk's name typed in its row: Enter renames, Esc leaves it. An
    /// edit whose row is gone (the disk left) is dropped.
    pub(super) fn finish_disk_rename(&mut self) {
        let Some(edit) = self.w.sidebar.disk_rename.as_mut() else { return };
        edit.missed = edit.missed.saturating_add(1);
        if edit.outcome.is_none() && edit.missed <= 2 {
            return;
        }
        let Some(edit) = self.w.sidebar.disk_rename.take() else { return };
        let Some(qk_ui::EditOutcome::Submit(label)) = edit.outcome else { return };
        let Some(disk) = self.disks.iter().find(|d| d.path == edit.path).cloned() else { return };
        let device = Self::disk_key(&disk);
        if label == disk.label || !self.claim_disk(&device) {
            return;
        }
        self.service.disk(DiskRequest::SetLabel { device, path: edit.path, label });
    }

    pub(super) fn disk_done(
        &mut self,
        device: PathBuf,
        path: PathBuf,
        verb: DiskVerb,
        left: Vec<PathBuf>,
        result: Result<DiskOutcome, String>,
        ctx: &egui::Context,
    ) {
        self.disk_busy.remove(&device);
        for point in &left {
            self.leave_disk(point, ctx);
        }
        if matches!(&self.w.disk_dialog, Some(DiskDialog::Checking { device: d, .. }) if *d == device) {
            self.w.disk_dialog = None;
        }
        let name = self.disks.iter().find(|d| d.path == path).map(|d| d.label.clone()).unwrap_or_default();
        match (verb, result) {
            (DiskVerb::Rename, Ok(_)) => {}
            (DiskVerb::Rename, Err(error)) => self.notify(trf!("Could not rename: {error}", "Não foi possível renomear: {error}")),
            (DiskVerb::PowerOff, Ok(_)) => {
                let text = trf!("You can now unplug {name}", "Pode tirar o {name}");
                self.w.toast = Some(Toast { icon: Some(qk_ui::icons::Icon::Plug), text, undo: false, at: Instant::now() });
            }
            (DiskVerb::PowerOff, Err(error)) => self.notify(trf!("Could not power it off: {error}", "Não foi possível desligar: {error}")),
            (DiskVerb::Format, Ok(_)) => self.notify(tr!("Disk formatted", "Disco formatado")),
            (DiskVerb::Format, Err(error)) => self.notify(trf!("Could not format: {error}", "Não foi possível formatar: {error}")),
            (DiskVerb::Check, Ok(outcome)) => {
                let text = match outcome {
                    DiskOutcome::Repaired => trf!("Problems fixed on “{name}”", "Problemas corrigidos em “{name}”"),
                    _ => trf!("No problems on “{name}”", "Nenhum problema em “{name}”"),
                };
                self.w.toast = Some(Toast { icon: Some(qk_ui::icons::Icon::Check), text, undo: false, at: Instant::now() });
            }
            (DiskVerb::Check, Err(error)) => self.notify(trf!("Could not check: {error}", "Não foi possível verificar: {error}")),
        }
        self.service.refresh_status(self.status_targets());
    }

    pub(super) fn eject(&mut self, path: PathBuf) {
        let device = self.disks.iter().find(|d| d.path == path).map_or_else(|| path.clone(), Self::disk_key);
        if !self.disk_busy.insert(device) {
            return;
        }
        // Quick Look playing from the disk would keep it busy.
        for w in std::iter::once(&mut self.w).chain(self.windows.iter_mut()) {
            if w.quicklook.path().is_some_and(|p| p.starts_with(&path)) {
                w.quicklook.close();
            }
        }
        self.service.unmount(path);
    }

    /// Opens what was just mounted when Mount was clicked on its own place.
    pub(super) fn mounted(&mut self, device: PathBuf, result: Result<PathBuf, String>, ctx: &egui::Context) {
        self.disk_busy.remove(&device);
        let shown = self
            .w.unmounted
            .as_ref()
            .is_some_and(|p| p.device == device && p.tab == self.w.active && p.over == self.focus_path());
        match result {
            Ok(path) => {
                // The sidebar learns of the mount before the columns are rooted
                // in it; the next status read fills in the rest.
                let was = self.disks.iter().find(|d| d.path == device).cloned();
                self.disks.retain(|d| d.path != device && d.path != path);
                self.disks.push(DiskView {
                    label: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    path: path.clone(),
                    space: None,
                    mounted: true,
                    device: Some(device),
                    detail: String::new(),
                    ejectable: true,
                    external: was.as_ref().is_some_and(|d| d.external),
                    locked: false,
                    size: was.as_ref().map_or(0, |d| d.size),
                    fstype: was.as_ref().and_then(|d| d.fstype.clone()),
                    read_only: was.as_ref().is_some_and(|d| d.read_only),
                    disk: was.and_then(|d| d.disk),
                });
                if shown {
                    self.w.unmounted = None;
                    self.navigate_to(path, ctx);
                } else {
                    self.notify(tr!("Disk mounted", "Disco montado"));
                }
            }
            Err(error) => self.notify(trf!("Could not mount: {error}", "Não foi possível montar: {error}")),
        }
        self.service.refresh_status(self.status_targets());
    }

    /// Tabs inside the disk mounted at `path` go home: its folders are gone.
    pub(super) fn leave_disk(&mut self, path: &Path, ctx: &egui::Context) {
        let home = home();
        let root = self.place_for(&home);
        for w in self.windows.iter_mut() {
            if w.quicklook.path().is_some_and(|p| p.starts_with(path)) {
                w.quicklook.close();
            }
            for tab in &mut w.tabs {
                if tab.columns.focus_dir().starts_with(path) {
                    tab.columns.navigate_from(root.as_deref(), home.clone());
                    tab.history.push(home.clone());
                }
                if let Some(split) = tab.split.as_mut() {
                    if split.other.columns.focus_dir().starts_with(path) {
                        split.other.columns.navigate_from(root.as_deref(), home.clone());
                        split.other.history.push(home.clone());
                    }
                }
            }
        }
        if self.w.quicklook.path().is_some_and(|p| p.starts_with(path)) {
            self.w.quicklook.close();
        }
        for index in 0..self.w.tabs.len() {
            let tab = &mut self.w.tabs[index];
            if let Some(split) = tab.split.as_mut() {
                if split.other.columns.focus_dir().starts_with(path) {
                    split.other.columns.navigate_from(root.as_deref(), home.clone());
                    split.other.history.push(home.clone());
                }
            }
            if index == self.w.active || !tab.columns.focus_dir().starts_with(path) {
                continue;
            }
            tab.columns.navigate_from(root.as_deref(), home.clone());
            tab.history.push(home.clone());
        }
        if self.focus_path().starts_with(path) {
            self.navigate_to(home, ctx);
        }
    }

    /// Tabs inside the disk that left go home; its folders are gone.
    pub(super) fn unmounted_done(&mut self, path: PathBuf, device: Option<PathBuf>, result: Result<(), String>, ctx: &egui::Context) {
        self.disk_busy.remove(device.as_ref().unwrap_or(&path));
        match result {
            Ok(()) => {
                self.leave_disk(&path, ctx);
                self.notify(tr!("Disk unmounted", "Disco desmontado"));
            }
            Err(error) => self.notify(trf!("Could not unmount: {error}", "Não foi possível desmontar: {error}")),
        }
        self.service.refresh_status(self.status_targets());
    }

    pub(super) fn ask_server(&mut self) {
        if self.w.network_dialog.is_none() { self.w.network_dialog = Some(NetworkDialog { id: None, prompt: 0, field: qk_ui::network_prompt::NetworkPrompt::address() }); }
    }

    pub(super) fn connect_server(&mut self, tab: usize, uri: String) {
        let uri = match qk_core::network::server_uri(&uri) { Ok(uri) => uri, Err(error) => { self.notify(error); return; } };
        self.network_next += 1;
        let id = self.network_next;
        let tab = &self.w.tabs[tab];
        self.network_pending.insert(id, (tab.id, tab.columns.navigation_id()));
        self.network_uris.insert(id, uri.clone());
        self.service.network(crate::network::Request::Connect { id, uri });
        self.w.network_dialog = Some(NetworkDialog { id: Some(id), prompt: 0, field: qk_ui::network_prompt::NetworkPrompt::working() });
    }

    pub(super) fn disconnect_server(&mut self, uri: String) {
        let Some(place) = self.network_places.iter().find(|p| p.uri == uri) else { return };
        if self.network_disconnect.values().any(|p| p == &place.path) { return; }
        self.network_next += 1;
        let id = self.network_next;
        self.network_disconnect.insert(id, place.path.clone());
        self.service.network(crate::network::Request::Disconnect { id, uri });
    }

    pub(super) fn network_done(&mut self, id: u64, uri: String, unmount: bool, result: Result<Option<PathBuf>, String>) {
        if self.w.network_dialog.as_ref().is_some_and(|d| d.id == Some(id)) { self.w.network_dialog = None; }
        let pending = self.network_pending.remove(&id);
        self.network_uris.remove(&id);
        let disconnected = self.network_disconnect.remove(&id);
        match result {
            Err(error) => self.notify(error),
            Ok(path) => {
                if unmount {
                    if let Some(root) = disconnected {
                        for tab in self.w.tabs.iter_mut().chain(self.windows.iter_mut().flat_map(|w| w.tabs.iter_mut())) {
                            let leave = |tab: &mut Tab| if tab.columns.focus_path().starts_with(&root) {
                                let home = home();
                                tab.columns.navigate_from(None, home.clone()); tab.history.push(home);
                            };
                            leave(tab);
                            tab.with_other(leave);
                        }
                        self.sync_sidebar_selection(); self.service.refresh_status(self.status_targets());
                    }
                } else {
                    qk_core::network::remember(&mut self.config.servers, &uri);
                    if let Some((tab_id, navigation)) = pending {
                        if let Some(index) = self.w.tabs.iter().position(|tab| tab.id == tab_id && tab.columns.navigation_id() == navigation) {
                            if let Some(path) = path {
                                let root = self.column_root(&path);
                                self.w.tabs[index].columns.navigate_from(root.as_deref(), path.clone());
                                self.w.tabs[index].history.push(path.clone());
                                if index == self.w.active {
                                    self.w.pending_path = None;
                                    self.leave_tag_filter(); self.clear_results();
                                    self.config.last_dirs = vec![path];
                                    self.sync_sidebar_selection(); self.service.refresh_status(self.status_targets());
                                }
                            }
                        }
                    }
                }
                self.service.save_config(self.config.clone());
            }
        }
    }

}

pub(super) fn network_title(dir: &Path, places: &[qk_core::network::NetPlace]) -> String {
    places.iter().find(|p| p.path == dir).map(|p| p.label.clone()).unwrap_or_else(|| title_for(dir))
}

