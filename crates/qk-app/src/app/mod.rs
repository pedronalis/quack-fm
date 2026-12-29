//! Application state and the egui frame loop.

mod dialogs;
mod disks;
mod events;
mod input;
mod navigation;
mod ops;
mod search;
mod state;
mod ui;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use qk_core::{
    Config, DirSize,
    OpRequest, Place,
};
use qk_ui::theme::{self, Look};
use qk_ui::{
    ChromeState, DiskView, IndexState, PaneTab, PreviewCache, Section, ViewMode, views,
};

use crate::service::{
    Searcher, Service,
    StatusTargets,
};

use navigation::{folder_view, title_for};
use state::*;

/// BLAKE3 results kept for the pane before the old ones are dropped.
const HASHES_KEPT: usize = 64;

/// How long the toast stays.
const TOAST_TTL: Duration = Duration::from_secs(6);

/// Letters typed to find an item add up while each comes within this of the last.
const TYPE_AHEAD_TTL: Duration = Duration::from_secs(1);

pub(super) type GitJob = (PathBuf, mpsc::Receiver<Option<HashMap<PathBuf, &'static str>>>);

pub struct QuackApp {
    /// The window being drawn; `windows` holds the others.
    w: Window,
    /// Which window each Wayland surface is (by protocol id), learned when
    /// the pointer moves over it: a drop names its surface.
    surface_windows: HashMap<u32, egui::ViewportId>,
    wayland: Option<crate::wl::WlLink>,
    incoming_target: Option<PathBuf>,
    service: Service,
    /// The screen scale the egui style was last built for.
    styled_ppp: f32,
    /// The desktop's dark preference from the settings portal; winit gives
    /// none on Wayland.
    portal_dark: Option<bool>,
    /// Home and the XDG folders: the favorites until the list is edited.
    default_favorites: Vec<Place>,
    favorites: Vec<qk_core::Favorite>,
    disks: Vec<DiskView>,
    network_places: Vec<qk_core::network::NetPlace>,
    network_next: u64,
    network_pending: HashMap<u64, (u64, u64)>,
    network_uris: HashMap<u64, String>,
    git_debounce: crate::git_status::GitDebounce,
    /// `QUACK_DEBUG_VIEW`: the view of folders without a choice, for tests.
    debug_view: Option<ViewMode>,
    network_disconnect: HashMap<u64, PathBuf>,
    trash: Option<PathBuf>,
    trash_items: usize,
    index_state: IndexState,
    config: Config,
    /// BLAKE3 asked for in Info, by file and the time it was last
    /// changed: a newer version of the file starts over.
    hashes: std::collections::HashMap<(PathBuf, Option<std::time::SystemTime>), HashState>,
    /// Operations undone in this session, the last one on top: Ctrl+Shift+Z runs it again.
    redo: Vec<OpRequest>,
    /// Undos sent and not answered yet, and how many of those answers come
    /// after something new was done (what they offer to redo is stale).
    undos_in_flight: usize,
    stale_undos: usize,
    next_app_picker: u64,
    next_phone: u64,
    ops: OpsState,
    clipboard_cut: bool,
    /// Items this app last put in the clipboard, for "Paste 3 items".
    clipboard_count: usize,
    /// Wayland selection generation recorded when Quack wrote files to the clipboard.
    clipboard_gen: Option<u64>,
    cut: Option<PendingCut>,
    /// Operations currently sitting in the undo journal.
    undo_count: usize,
    debug_hooks: Option<crate::debug::Hooks>,
    searcher: Searcher,
    suggester: crate::suggest::Suggester,
    index_events: Option<Receiver<qk_index::IndexEvent>>,
    /// The thread that writes the index, its database and where it reports.
    indexer: Option<qk_index::IndexerHandle>,
    /// Set when this window answers a file picker request.
    picker: Option<crate::picker::Session>,
    index_shutdown: mpsc::Sender<crate::service::Shutdown>,
    index_path: PathBuf,
    index_tx: mpsc::Sender<qk_index::IndexEvent>,
    /// Entries the index holds below each indexed folder, for Settings.
    root_counts: HashMap<PathBuf, i64>,
    counts_asked: Option<Instant>,
    /// The index changed since the counts were asked.
    counts_stale: bool,
    /// Files per tag bit, for Settings › Tags; stale like `root_counts`.
    tag_counts: HashMap<u8, i64>,
    /// Files with any tag, counted once each.
    tagged_files: Option<i64>,
    tag_counts_asked: Option<Instant>,
    /// The version out there, when newer, and when it was asked.
    newer_release: Option<String>,
    release_asked: Option<Instant>,
    tag_counts_stale: bool,
    /// Tags being deleted: (id, bit), waiting for the index's list of their files.
    dropping_tags: Vec<(String, u8)>,
    recent_file: PathBuf,
    recent_request: u64,
    /// Quack's own list of what Recents leaves out.
    recent_hidden: PathBuf,
    /// The request whose answer follows a hide being written; hides asked for
    /// meanwhile wait here, and a change seen meanwhile asks for a new list.
    recent_hiding: Option<u64>,
    recent_hide_queue: Vec<PathBuf>,
    recent_stale: bool,
    previews: PreviewCache,
    thumbs: qk_ui::ThumbCache,
    thumbnailer: Option<qk_media::thumb::Thumbnailer>,
    conflict_hook: Option<String>,
    progress_hook: bool,
    toast_hook: bool,
    conflict_hook_done: bool,
    progress_hook_done: bool,
    toast_hook_done: bool,
    /// Where the window was when a password was sent or an image opened as
    /// a disk, one per disk opening: it is shown only if the window is still there.
    opening: Vec<UnmountedPlace>,
    /// Devices being mounted and mount points being unmounted: one request
    /// each at a time.
    disk_busy: std::collections::HashSet<PathBuf>,
    /// The keys an image write holds busy besides its whole disk: every
    /// partition the sidebar showed on it, freed when the write ends.
    write_claims: HashMap<PathBuf, Vec<PathBuf>>,
    /// The other windows (Ctrl+N), and the one with the keyboard: answers
    /// from the workers land in it.
    windows: Vec<Window>,
    focused_viewport: egui::ViewportId,
    next_window: u64,
    /// Ctrl+Q: every window closes, none takes the first one's place.
    quitting: bool,
    /// Cached folder sizes in bytes; reloads keep the last known value.
    dir_sizes: HashMap<PathBuf, DirSize>,
    /// The folders last asked of the size worker.
    sizes_asked: Vec<PathBuf>,
}

impl QuackApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        startup: crate::service::Startup,
        index_shutdown: mpsc::Sender<crate::service::Shutdown>,
        bus: Option<crate::bus::Attachment>,
    ) -> Self {
        let crate::service::Startup { activation_token, properties, mut config, config_mistakes, favorites: default_favorites, places, tabs: startup_tabs, active_tab, extra_windows, date_clock, system_dark, picker } =
            startup;
        let start = startup_tabs[0].dir.clone();
        views::set_date_clock(&cc.egui_ctx, date_clock);
        qk_ui::tag_set::set(&cc.egui_ctx, &config.tags);
        qk_ui::menu::set_actions(&cc.egui_ctx, &config.actions);
        let favorites = qk_core::favorites::resolve(config.favorites.as_deref(), &default_favorites);
        qk_ui::favorite_set::set(&cc.egui_ctx, &favorites);
        qk_ui::art::set_places(&cc.egui_ctx, &default_favorites);
        config.dark = config.is_dark(system_dark.or_else(|| Self::window_dark(&cc.egui_ctx)));
        theme::install(&cc.egui_ctx, Look::from_config(&config));
        cc.egui_ctx.set_zoom_factor(f32::from(config.ui_scale) / 100.0);
        // Ctrl+= / Ctrl+- / Ctrl+0 size the items (and the interface scale
        // lives in Settings): egui's own unsaved zoom stays off.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);

        // The trash is always a place, even before anything was ever trashed.
        let trash = Some(qk_core::places::trash_dir());
        let disks: Vec<DiskView> = places
            .iter()
            .filter(|p| p.icon == qk_core::PlaceIcon::Drive)
            .map(|p| DiskView {
                label: p.label.clone(),
                path: p.path.clone(),
                space: None,
                mounted: true,
                device: None,
                detail: String::new(),
                ejectable: false,
                external: false,
                locked: false,
                size: 0,
                fstype: None,
                disk: None,
                read_only: false,
            })
            .collect();
        let tab = Tab::new(start.clone(), config.show_hidden);
        let mut chrome = ChromeState::new(title_for(&start));
        // Test hook: the headless harness starts straight in a view.
        #[cfg(feature = "test-hooks")]
        let debug_view = match std::env::var("QUACK_DEBUG_VIEW").unwrap_or_default().as_str() {
            "lista" | "list" => Some(ViewMode::List),
            "icones" | "icons" => Some(ViewMode::Icons),
            "galeria" | "gallery" => Some(ViewMode::Gallery),
            _ => None,
        };
        #[cfg(not(feature = "test-hooks"))]
        let debug_view = None;
        chrome.view = folder_view(&config, debug_view, &start).0;
        let service = Service::new(
            cc.egui_ctx.clone(),
            StatusTargets { focus: start.clone() },
            index_shutdown.clone(),
            picker.is_some(),
        );
        if let Some(session) = &picker {
            service.set_pick_show(session.show());
        }

        let wayland = service.attach_wayland(cc);
        if let (Some(link), Some(session)) = (&wayland, &picker) {
            link.send(crate::wl::WlRequest::SetParent { parent_window: session.request.parent_window.clone() });
        }
        let mut picker = picker;
        if let Some(session) = &mut picker {
            session.attach(&cc.egui_ctx);
        }
        if let (Some(link), Some(token)) = (&wayland, activation_token) {
            link.send(crate::wl::WlRequest::Activate { token });
        }
        if let Some(bus) = bus { service.attach_bus(bus); }

        // Global index: built in the background, searched on its own thread (WAL).
        let index_path = qk_core::places::data_dir().join("index.sqlite");
        let searcher = Searcher::new(cc.egui_ctx.clone(), index_path.clone());
        let suggester = crate::suggest::Suggester::new(cc.egui_ctx.clone(), index_path.clone());
        let thumb_ctx = cc.egui_ctx.clone();
        let thumbnailer = qk_media::thumb::Thumbnailer::spawn(qk_media::thumb::default_cache_root(), move || {
            thumb_ctx.request_repaint()
        });
        let (index_tx, index_rx) = mpsc::channel();
        // The picker only reads the index the main window keeps.
        let indexer = picker.is_none().then(|| Self::start_indexer(&index_path, &config, None, index_tx.clone(), &cc.egui_ctx, false));

        let mut app = Self {
            surface_windows: HashMap::new(),
            w: {
                let mut w = Window::new(egui::ViewportId::ROOT, egui::Vec2::ZERO, vec![tab], chrome, &cc.egui_ctx);
                w.pane_tab = if properties { PaneTab::Info } else { PaneTab::default() };
                w.pane_shown = properties;
                // Held longer than the others: it names a file to look at.
                w.toast = config_mistakes.map(|mistakes| Toast { icon: None, text: mistakes.notice(), undo: false, at: Instant::now() + 4 * TOAST_TTL });
                // Test hook: the check's dialog held open for a capture.
                w.disk_dialog = if cfg!(feature = "test-hooks") && std::env::var_os("QUACK_DEBUG_DISK_CHECK").is_some() {
                    Some(DiskDialog::Checking {
                        device: PathBuf::new(),
                        name: "SanDisk".into(),
                        progress: Some(0.62),
                        cancel: Default::default(),
                    })
                } else {
                    None
                };
                w
            },
            wayland,
            incoming_target: None,
            service,
            styled_ppp: 0.0,
            portal_dark: system_dark,
            default_favorites,
            favorites,
            disks,
            network_places: Vec::new(),
            network_next: 0,
            network_pending: HashMap::new(),
            network_uris: HashMap::new(),
            git_debounce: crate::git_status::GitDebounce { last_checked: HashMap::new() },
            debug_view,
            network_disconnect: HashMap::new(),
            trash,
            trash_items: 0,
            index_state: IndexState::Unknown,
            config,
            hashes: Default::default(),
            redo: Vec::new(),
            undos_in_flight: 0,
            stale_undos: 0,
            next_app_picker: 0,
            next_phone: 0,
            ops: OpsState::default(),
            clipboard_cut: false,
            clipboard_count: 0,
            clipboard_gen: None,
            cut: None,
            undo_count: 0,
            debug_hooks: crate::debug::Hooks::from_env(),
            searcher,
            suggester,
            index_events: Some(index_rx),
            indexer,
            picker,
            index_shutdown,
            index_path,
            index_tx,
            root_counts: HashMap::new(),
            counts_asked: None,
            counts_stale: true,
            tag_counts: HashMap::new(),
            tagged_files: None,
            tag_counts_asked: None,
            newer_release: None,
            release_asked: None,
            tag_counts_stale: true,
            dropping_tags: Vec::new(),
            recent_file: qk_core::places::data_dir().with_file_name("recently-used.xbel"),
            recent_request: 0,
            recent_hidden: qk_core::places::data_dir().join("recent-hidden"),
            recent_hiding: None,
            recent_hide_queue: Vec::new(),
            recent_stale: false,
            previews: PreviewCache::default(),
            thumbs: qk_ui::ThumbCache::default(),
            thumbnailer: Some(thumbnailer),
            conflict_hook: if cfg!(feature = "test-hooks") {
                std::env::var_os("QUACK_DEBUG_CONFLICT").map(|s| s.to_string_lossy().into_owned())
            } else {
                None
            },
            progress_hook: cfg!(feature = "test-hooks") && std::env::var_os("QUACK_DEBUG_PROGRESS").is_some(),
            toast_hook: cfg!(feature = "test-hooks") && std::env::var_os("QUACK_DEBUG_TOAST").is_some(),
            conflict_hook_done: false,
            progress_hook_done: false,
            toast_hook_done: false,
            opening: Vec::new(),
            disk_busy: Default::default(),
            write_claims: Default::default(),
            windows: Vec::new(),
            focused_viewport: egui::ViewportId::ROOT,
            next_window: 0,
            quitting: false,
            dir_sizes: HashMap::new(),
            sizes_asked: Vec::new(),
        };
        let remotes: Vec<_> = startup_tabs.iter().enumerate().filter_map(|(i, tab)| tab.uri.clone().map(|uri| (i, uri))).collect();
        let notice = startup_tabs.iter().find_map(|tab| tab.notice.clone());
        app.w.tabs = startup_tabs.into_iter().map(|tab| {
            let root = app.column_root(&tab.dir);
            let other_root = tab.split.as_ref().and_then(|s| app.column_root(&s.other_dir));
            Tab::launched(tab, root.as_deref(), other_root.as_deref(), app.config.show_hidden)
        }).collect();
        app.w.active = active_tab.min(app.w.tabs.len().saturating_sub(1));
        {
            let active_dir = app.w.tabs[app.w.active].columns.focus_dir();
            app.w.chrome = ChromeState::new(title_for(&active_dir));
            app.w.chrome.view = folder_view(&app.config, app.debug_view, &active_dir).0;
        }
        for (extra_tabs, extra_active) in extra_windows {
            let tabs: Vec<Tab> = extra_tabs.into_iter().map(|tab| {
                let root = app.column_root(&tab.dir);
                let other_root = tab.split.as_ref().and_then(|s| app.column_root(&s.other_dir));
                Tab::launched(tab, root.as_deref(), other_root.as_deref(), app.config.show_hidden)
            }).collect();
            if tabs.is_empty() {
                continue;
            }
            let active = extra_active.min(tabs.len() - 1);
            let active_dir = tabs[active].columns.focus_dir();
            let mut chrome = ChromeState::new(title_for(&active_dir));
            chrome.view = folder_view(&app.config, app.debug_view, &active_dir).0;
            app.next_window += 1;
            let viewport = egui::ViewportId::from_hash_of(("quack-window", app.next_window));
            let mut win = Window::new(viewport, egui::vec2(1120.0, 720.0), tabs, chrome, &cc.egui_ctx);
            win.active = active;
            app.windows.push(win);
        }
        for (tab, uri) in remotes { app.connect_server(tab, uri); }
        if let Some(notice) = notice { app.notify(notice); }
        app.sync_sidebar_selection();
        // Test hook: the harness opens Settings at a section, by its name.
        #[cfg(feature = "test-hooks")]
        if let Ok(name) = std::env::var("QUACK_DEBUG_SETTINGS") {
            app.open_settings();
            let section = Section::ALL.into_iter().find(|s| s.label() == name || format!("{s:?}").eq_ignore_ascii_case(&name));
            app.w.tabs[app.w.active].settings = Some(section.unwrap_or_default());
        }
        app
    }
    pub(super) fn current_session(&self) -> qk_core::session::Session {
        let mut windows = Vec::new();
        for win in std::iter::once(&self.w).chain(self.windows.iter()) {
            let mut tabs = Vec::new();
            let mut active_tab = 0usize;
            for (i, tab) in win.tabs.iter().enumerate() {
                if tab.settings.is_some() {
                    continue;
                }
                if i == win.active {
                    active_tab = tabs.len();
                }
                let split = tab.split.as_ref().map(|s| qk_core::session::SplitSession {
                    other_dir: s.other.columns.focus_dir(),
                    right_active: !s.left_active,
                    ratio: s.ratio.clamp(0.25, 0.75),
                });
                tabs.push(qk_core::session::TabSession {
                    dir: tab.columns.focus_dir(),
                    pinned: tab.pinned,
                    split,
                });
            }
            if !tabs.is_empty() {
                let len = tabs.len();
                windows.push(qk_core::session::WindowSession {
                    tabs,
                    active_tab: active_tab.min(len.saturating_sub(1)),
                });
            }
        }
        qk_core::session::Session {
            version: qk_core::session::SESSION_VERSION,
            windows,
        }
    }

    pub(super) fn save_session(&self) {
        if self.picker.is_some() {
            return;
        }
        let session = self.current_session();
        if !session.windows.is_empty() {
            self.service.save_session(session);
        }
    }
}

impl Drop for QuackApp {
    fn drop(&mut self) {
        if let Some(thumbnailer) = self.thumbnailer.take() {
            let _ = self.index_shutdown.send(crate::service::Shutdown::Thumbnailer(thumbnailer));
        }
    }
}

impl eframe::App for QuackApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, _raw_input: &mut egui::RawInput) {}

    /// Above 100% scale the panels leave a one-pixel seam between them; eframe's
    /// default clear color turns it into a black line on the light theme.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Join before eframe destroys the borrowed wl_surface/wl_display.
        self.wayland.take();
        // The indexer joins on the main thread after the event loop exits;
        // no disk IO or indexer join runs in this callback.
        if let Some(indexer) = self.indexer.take() {
            let _ = self.index_shutdown.send(crate::service::Shutdown::Indexer(indexer));
        }
        // The folder last on screen and multi-window session; written as the service drops.
        self.service.save_config(self.config.clone());
        self.save_session();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let start = Instant::now();
        let due = self.release_asked.is_none_or(|at| at.elapsed() >= qk_core::release::LOOK_IN);
        if !self.config.release_notice {
            self.release_asked = None;
        } else if due && self.picker.is_none() {
            self.release_asked = Some(start);
            self.service.ask_release();
        }
        self.frame(ui);
        self.draw_windows(ui.ctx());
        self.sync_dir_sizes();
        // The thumbnails of what every window drew this pass, most visible first.
        if let Some(wanted) = self.thumbs.take_wanted() {
            if let Some(thumbnailer) = &self.thumbnailer {
                thumbnailer.want(wanted);
            }
        }
        if let Some(indexer) = &self.indexer {
            indexer.repaint_on_update.store(
                self.w.tag_filter.is_some()
                    || self.w.tabs[self.w.active].settings == Some(Section::Index)
                    || self.windows.iter().any(|w| w.tag_filter.is_some() || w.tabs[w.active].settings == Some(Section::Index)),
                Ordering::Relaxed,
            );
        }
        if let Some(hooks) = &mut self.debug_hooks {
            hooks.after_frame(ui.ctx(), start.elapsed().as_secs_f32() * 1000.0);
        }
    }
}

/// Least width the content keeps between the sidebar and the pane.
const CONTENT_MIN: f32 = 320.0;

/// Search and index asks the index for its counts at most this often.
const COUNTS_EVERY: Duration = Duration::from_secs(1);

/// Most results a tag listing shows; past it the header says there are more.
pub const SEARCH_LIMIT: usize = 2000;

