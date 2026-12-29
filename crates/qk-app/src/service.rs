//! Worker threads. The UI thread never touches the filesystem or the clipboard.

mod sizes;
mod changes;
mod clipboard;
mod disks;
mod search;
mod startup;
mod tasks;

pub use clipboard::ClipJob;
pub(crate) use clipboard::run_clipboard;
pub use disks::{read_disks, DiskOutcome, DiskRequest, DiskVerb};
pub(crate) use disks::{block_devices, device_mounted_at, disks_stamp};
pub use search::{SearchDone, SearchQuery, Searcher, TagAnswer, TagQuery};
use search::{DISKS_EVERY, STATUS_EVERY};
pub use startup::{Startup, StartupTab};
pub(crate) use startup::launch_tabs;
pub(crate) use tasks::{hash_regular_file, hide_recent, read_recent, run_listings, run_tasks, ListingTickets};
pub(crate) use changes::SizeInvalidator;

impl SizeInvalidator {
    /// A mount can hold a different tree even when old directory mtimes match.
    fn disk_event(&self, event: &ServiceEvent) {
        match event {
            ServiceEvent::DiskDone { left, .. } => self.rescan(left.clone()),
            ServiceEvent::Unmounted { path, result: Ok(()), .. } => self.rescan(vec![path.clone()]),
            ServiceEvent::Mounted { result: Ok(point), .. }
            | ServiceEvent::Unlocked { result: Ok(point), .. }
            | ServiceEvent::ImageOpened { result: Ok(point), .. } => self.rescan(vec![point.clone()]),
            _ => {},
        }
    }

}


use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use crate::journal::Journal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver, Sender},
};
use std::thread;
use std::time::Duration;

use qk_core::{
    Listing, OpFailure, OpOutcome, OpProgress, OpRequest, ReadOptions, SpaceInfo,
    TrashDirs, free_space, read_directory_with,
};

/// What the file picker lists: folders always, files only when they pass
/// the chosen type, and no files at all when it picks a folder.
#[derive(Clone, Debug, Default)]
pub struct PickShow {
    pub filter: Option<qk_core::picker::Filter>,
    pub folders_only: bool,
}

impl PickShow {
    fn keep(&self, entry: &qk_core::Entry, mimes: &mut qk_core::apps::mime::MimeCache) -> bool {
        if entry.is_dir() {
            return true;
        }
        if self.folders_only {
            return false;
        }
        let Some(filter) = &self.filter else { return true };
        if qk_core::picker::matches(filter, &entry.name, None) {
            return true;
        }
        let wants_mime = filter.patterns.iter().any(|p| matches!(p, qk_core::picker::Pattern::Mime(_)));
        if !wants_mime {
            return false;
        }
        // The name first; the file's bytes only when the name is ambiguous.
        let mime = mimes.type_by_name(&entry.name).or_else(|| {
            matches!(entry.kind, qk_core::EntryKind::File | qk_core::EntryKind::Symlink)
                .then(|| mimes.type_of(&entry.path))
                .flatten()
        });
        qk_core::picker::matches(filter, &entry.name, mime.as_deref())
    }
}

pub enum ListRequest {
    /// The GTK recent list, less what Quack's hidden list (`hidden`) covers.
    Recent { id: u64, file: PathBuf, hidden: PathBuf },
    /// `show` narrows the listing for the file picker.
    List { dir: PathBuf, gen: u64, options: ReadOptions, live: Arc<AtomicBool>, show: Option<Arc<PickShow>> },
}

pub enum TaskRequest {
    Op {
        id: u64,
        request: OpRequest,
        policy: qk_core::ConflictPolicy,
        /// Check each copy with BLAKE3 while true; the user can turn it off.
        verify: Arc<AtomicBool>,
        cancel: Arc<AtomicBool>,
    },
    Undo,
    /// Reads the trash (after any operation queued before it).
    ListTrash,
    /// Toggles the tag `id` on every path; `add` only ever adds it.
    Tag { paths: Vec<PathBuf>, id: String, add: bool },
    /// A deleted tag: takes `id` off every path, keeping their other tags.
    DropTag { id: String, paths: Vec<PathBuf> },
    /// What a quick action did, from its own thread, and when it ended:
    /// undone like the rest, in the order the operations ended.
    Journal { label: String, actions: Vec<qk_core::UndoAction>, finished: std::time::Instant, request: OpRequest },
}

/// What the status poller measures besides the disks: the focused folder's disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusTargets {
    pub focus: PathBuf,
}

pub enum ServiceEvent {
    NetworkPlaces(Vec<qk_core::network::NetPlace>),
    NetworkStarted(u64),
    NetworkAuth { id: u64, prompt: u64, kind: crate::network::Credential, default: String },
    NetworkDone { id: u64, uri: String, unmount: bool, result: Result<Option<PathBuf>, String> },
    /// Newest visit first; `accessed` holds the visit, `mtime` the real one.
    RecentListed { id: u64, entries: Vec<qk_core::Entry> },
    ExtractRequested(PathBuf),
    /// A disc image opened with a double click: mounted like "Open as disk".
    OpenAsDiskRequested(PathBuf),
    /// The file's apps, with the icons of those not sent before (by app id).
    AppsFor { path: PathBuf, apps: Vec<qk_core::apps::DesktopApp>, icons: Vec<(String, egui::ColorImage)> },
    /// The templates folder, `None` when there is none.
    Templates(Option<qk_ui::menu::Templates>),
    AppPickerLoaded { id: u64, apps: Vec<qk_core::apps::DesktopApp>, mime: Option<String> },
    AppOpened { result: Result<(), String>, paths: Vec<PathBuf>, always: bool },
    DragOut { dropped: bool },
    DropIn(crate::wl::DropIn),
    /// Snapshot the painted destination before an asynchronous URI read.
    DropInRead { pos: egui::Pos2, surface: u32 },
    DropInFailed,
    External(crate::bus::ExternalRequest),
    Listed { dir: PathBuf, gen: u64, listing: Listing },
    PathChecked { id: u64, path: PathBuf, is_dir: bool },
    UndoStarted(String),
    Status {
        date_clock: qk_core::date_labels::DateClock,
        space: Option<SpaceInfo>,
        /// Every disk, mounted or not, with its free space.
        disks: Vec<qk_ui::DiskView>,
        trash_items: usize,
        /// Changes when the trash does; see [`qk_core::trash::trash_stamp`].
        trash_stamp: u64,
    },
    /// The queued operation `id` left the queue and is running.
    OpStarted(u64),
    OpProgress(u64, OpProgress),
    OpFinished { id: u64, request: OpRequest, result: Result<OpOutcome, OpFailure> },
    /// "Copy text" read this; its `OpFinished` follows. `written`: the
    /// worker put it on the clipboard (otherwise the window does).
    CopyText { text: String, written: bool },
    Undone(Result<usize, String>),
    /// Answers every undo, before its `Undone`: the operation just undone,
    /// whole, so redo can run it again; `None` when there is none to redo
    /// (nothing undone, an entry from another session, a partial undo).
    Redoable(Option<OpRequest>),
    Clipboard { viewport: egui::ViewportId, tab_id: u64, dest_dir: PathBuf, paths: Vec<PathBuf>, cut: bool },
    ClipboardWritten,
    Notice(String),
    Tagged,
    /// A file's BLAKE3 in hex, or why it could not be read; `mtime` is the
    /// version of the file it was asked for.
    Hashed { path: PathBuf, mtime: Option<std::time::SystemTime>, result: Result<(String, String), String> },
    /// Cached bytes under a requested folder, possibly still counting.
    DirSized { path: PathBuf, size: qk_core::DirSize },
    /// The trash's items and the stamp they were read at.
    TrashListed(Vec<qk_core::trash::TrashEntry>, u64),
    /// `device` was mounted at the path, or why not.
    Mounted { device: PathBuf, result: Result<PathBuf, String> },
    /// The disk mounted at `path` (the device `lsblk` saw there) was unmounted, or why not.
    Unmounted { path: PathBuf, device: Option<PathBuf>, result: Result<(), String> },
    /// A disk action finished; `path` is the sidebar's place for it, `left`
    /// the mount points it unmounted (gone, even when it then failed).
    DiskDone { device: PathBuf, path: PathBuf, verb: DiskVerb, left: Vec<PathBuf>, result: Result<DiskOutcome, String> },
    /// The running check's progress on `device`, when udisks knows it.
    DiskProgress { device: PathBuf, fraction: Option<f32> },
    /// The encrypted disk on the sidebar row `path` is open and mounted, or why not.
    Unlocked { device: PathBuf, path: PathBuf, result: Result<PathBuf, String> },
    /// The image opened as a disk: where it was mounted.
    ImageOpened { image: PathBuf, result: Result<PathBuf, String> },
    /// Disks the image fits on, for Write to USB drive.
    WriteTargets { image: PathBuf, targets: Vec<qk_core::disks::Drive> },
    /// `None` when the worker skipped a stale request.
    Preview { path: PathBuf, page: u32, generation: u64, preview: Option<Box<qk_ui::Preview>> },
    /// Something was added, removed, renamed or changed in these folders on screen.
    FoldersChanged(Vec<PathBuf>),
    /// The clipboard's text for the text field of `viewport` that pasted;
    /// `system: false` when this session has no Wayland clipboard.
    ClipboardText { viewport: egui::ViewportId, text: Option<String>, system: bool },
    /// The desktop's dark preference (`None`: it states none).
    SystemTheme(Option<bool>),
    /// The version out there, when it is newer than this one.
    Release(Option<String>),
    /// A file is ready for a phone, for as long as the offer lives.
    PhoneReady { id: u64, offer: Box<(qk_core::phone::Offer, qk_core::Entry)> },
    PhoneSent(u64),
    /// How many operations currently sit in the undo journal.
    UndoCount(usize),
}

pub struct PreviewRequest {
    pub path: PathBuf,
    pub kind: qk_core::EntryKind,
    pub page: u32,
    pub generation: u64,
}

/// Maximum distinct current paths retained in a coalesced preview burst.
const PREVIEW_BURST: usize = 3;

/// Clear superseded paths first, deduplicate keys, then publish every current
/// path's cheap page before any wave. A stale None cannot erase a fresh answer.
fn preview_batch(batch: Vec<PreviewRequest>) -> impl Iterator<Item = (PreviewRequest, bool)> {
    let mut current = std::collections::HashSet::new();
    for request in batch.iter().rev() {
        current.insert(request.path.clone());
        if current.len() == PREVIEW_BURST { break; }
    }
    let mut seen = std::collections::HashSet::new();
    let unique = batch.into_iter().rev()
        .filter(|r| seen.insert((r.path.clone(), r.page)));
    let (mut live, mut stale): (Vec<_>, Vec<_>) = unique.partition(|r| current.contains(&r.path));
    stale.reverse();
    live.sort_by_key(|r| r.page != 0);
    stale.into_iter().map(|r| (r, false)).chain(live.into_iter().map(|r| (r, true)))
}

pub enum Shutdown {
    Indexer(qk_index::IndexerHandle),
    Operations(thread::JoinHandle<()>),
    FolderSizes(SizeShutdown),
    Thumbnailer(qk_media::thumb::Thumbnailer),
}

/// The final cache snapshot must follow receipts from every writing worker.
pub struct SizeShutdown {
    stop: Sender<sizes::Request>,
    worker: thread::JoinHandle<()>,
}

impl SizeShutdown {
    pub fn finish(self) {
        let _ = self.stop.send(sizes::Request::Stop);
        let _ = self.worker.join();
    }
}

enum PersistMsg {
    Config(Box<qk_core::Config>),
    Session(qk_core::session::Session),
}

pub struct Service {
    ctx: egui::Context,
    event_tx: Sender<ServiceEvent>,
    listing_trace: Option<Sender<(u64, PathBuf, u128)>>,
    list_tx: Sender<ListRequest>,
    pick_show: std::cell::RefCell<Option<Arc<PickShow>>>,
    live_listings: ListingTickets,
    path_tx: Sender<(u64, PathBuf)>,
    next_path: Cell<u64>,
    task_tx: Sender<TaskRequest>,
    app_tx: Sender<crate::apps::AppRequest>,
    network_tx: Sender<crate::network::Request>,
    network_worker: Option<thread::JoinHandle<()>>,
    status_tx: Sender<StatusTargets>,
    preview_tx: Sender<PreviewRequest>,
    /// Archives read through and other programs: their own queue, so a big
    /// one never holds up the previews of everything else.
    slow_preview_tx: Sender<PreviewRequest>,
    /// Videos, songs and folders: GStreamer reading tracks, a folder summing
    /// its videos. Never in the way of a picture, nor of an archive.
    media_preview_tx: Sender<PreviewRequest>,
    events: Receiver<ServiceEvent>,
    /// Files to hash, one at a time on their own thread: a big file must not
    /// hold up the operations or the previews, nor read beside another.
    hash_tx: Sender<(PathBuf, Option<std::time::SystemTime>)>,
    size_tx: Sender<sizes::Request>,
    size_worker: Option<thread::JoinHandle<()>>,
    /// Mounting waits on udisks and maybe on a password: never on the
    /// operations' thread.
    disk_tx: Sender<DiskRequest>,
    disk_worker: Option<thread::JoinHandle<()>>,
    /// `config.toml` and `session.json` are written here: a slow disk must not
    /// stall a frame. Taken on drop, so the writer sees the end and saves what it holds.
    persist_tx: Option<Sender<PersistMsg>>,
    config_worker: Option<thread::JoinHandle<()>>,
    /// Numbers the queued operations, so their events find their card.
    next_op: std::cell::Cell<u64>,
    /// The folders on screen, watched for changes made by other programs.
    watch_tx: Sender<crate::folder_watch::WatchMsg>,
    watching: RefCell<Vec<PathBuf>>,
    /// Copy and paste, files and text: one thread, so two copies land in the
    /// order made, and never behind a long file operation.
    clip_tx: Sender<ClipJob>,
    /// The desktop theme listener, started the first time "System" is chosen.
    theme_listening: Cell<bool>,
    task_worker: Option<thread::JoinHandle<()>>,
    /// Quick actions, queued apart from the operations.
    action_tx: Sender<TaskRequest>,
    action_worker: Option<thread::JoinHandle<()>>,
    archive_cancels: RefCell<Vec<std::sync::Weak<AtomicBool>>>,
    custom_workers: RefCell<Vec<thread::JoinHandle<()>>>,
    shutdown: Sender<Shutdown>,
    _workers: Vec<thread::JoinHandle<()>>,
}

/// A queued operation as the UI holds it: its number and its two switches.
pub struct OpHandle {
    pub id: u64,
    pub cancel: Arc<AtomicBool>,
    pub verify: Arc<AtomicBool>,
}

impl Service {
    /// `picker`: the file picker's window, which leaves the config and the
    /// undo journal on disk to a Quack window that may run beside it.
    pub fn new(ctx: egui::Context, targets: StatusTargets, shutdown: Sender<Shutdown>, picker: bool) -> Self {
        let (list_tx, list_rx) = mpsc::channel::<ListRequest>();
        let (task_tx, task_rx) = mpsc::channel::<TaskRequest>();
        let (event_tx, event_rx) = mpsc::channel::<ServiceEvent>();
        let mut workers = Vec::new();
        let (app_tx, app_rx) = mpsc::channel();
        {
            let events = event_tx.clone(); let ctx = ctx.clone();
            workers.push(thread::spawn(move || crate::apps::run(app_rx, events, ctx)));
        }

        let (network_tx, network_rx) = mpsc::channel();
        let network_worker = {
            let events = event_tx.clone(); let ctx = ctx.clone();
            thread::spawn(move || crate::network::run(network_rx, events, ctx))
        };

        // Benchmark receipts also use a writer: even stderr may block a frame.
        #[cfg(feature = "test-hooks")]
        let listing_trace = std::env::var_os("QUACK_DEBUG_LISTING").map(|_| {
            let (tx, rx) = mpsc::channel::<(u64, PathBuf, u128)>();
            workers.push(thread::spawn(move || {
                for (gen, dir, at_us) in rx {
                    qk_core::to_stderr!("listing state=applied gen={gen} at_us={at_us} dir={}", dir.display());
                }
            }));
            tx
        });
        #[cfg(not(feature = "test-hooks"))]
        let listing_trace: Option<mpsc::Sender<(u64, PathBuf, u128)>> = None;

        let (size_tx, size_rx) = mpsc::channel();
        let (watch_tx, watcher) = {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            let sizes = SizeInvalidator(size_tx.clone());
            crate::folder_watch::spawn(move |changes| {
                sizes.changed(changes.paths);
                sizes.rescan(changes.replaced);
                sizes.rescan(changes.rescan);
                let sent = events.send(ServiceEvent::FoldersChanged(changes.dirs)).is_ok();
                ctx.request_repaint();
                sent
            })
        };
        workers.push(watcher);

        // Directory listing: pipelined reads and sorting, never on the UI thread.
        let list_rx = Arc::new(Mutex::new(list_rx));
        for _ in 0..4 {
            let requests = Arc::clone(&list_rx);
            let events = event_tx.clone();
            let ctx = ctx.clone();
            let watch = Some(watch_tx.clone());
            workers.push(thread::spawn(move || {
                run_listings(requests, events, ctx, watch, read_directory_with, add_media_facts);
            }));
        }

        // One thread for file operations: serialized on purpose, so the journal
        // and cancel handling stay simple and predictable.
        let task_worker = {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            let invalidator = SizeInvalidator(size_tx.clone());
            thread::spawn(move || {
                run_tasks(task_rx, events, ctx, if picker { Journal::memory() } else { Journal::load() }, TrashDirs::user(), invalidator)
            })
        };

        // Quick actions: their own queue, so converting a long video never
        // holds up the operations above.
        let (action_tx, action_rx) = mpsc::channel::<TaskRequest>();
        let action_worker = {
            let (events, tasks, ctx) = (event_tx.clone(), task_tx.clone(), ctx.clone());
            let invalidator = SizeInvalidator(size_tx.clone());
            thread::Builder::new()
                .name("quack-actions".into())
                .spawn(move || crate::actions::run(action_rx, tasks, events, ctx, qk_core::actions::Tools::system, |text: &str| {
                    crate::clipboard::copy_text(text.to_owned()).is_ok()
                }, TrashDirs::user(), invalidator))
                .expect("spawn quack-actions")
        };

        // Free space, the disks and the trash count change slowly: measured when
        // the focus moves or an operation ends, as soon as a disk comes or goes,
        // and every 30 s otherwise; never per frame.
        let (status_tx, status_rx) = mpsc::channel::<StatusTargets>();
        {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            workers.push(thread::spawn(move || {
                let mut targets = targets;
                let mut disk_cache = Stamped::default();
                let mut trash_cache = Stamped::default();
                type StatusSnapshot = (Option<SpaceInfo>, Vec<qk_ui::DiskView>, usize, u64, qk_core::date_labels::DateClock);
                let mut last_snapshot: Option<StatusSnapshot> = None;
                let mut force_send = true;
                // Frames counted at the last look, and when memory was last given back.
                let (mut drawn, mut returned) = (0, (0, std::time::Instant::now()));
                loop {
                    let space = free_space(&targets.focus);
                    let seen = disks_stamp();
                    let disks = disk_cache.get(seen, read_disks);
                    // Free space still changes when mount topology does not.
                    for disk in disks.iter_mut().filter(|d| d.mounted) {
                        disk.space = free_space(&disk.path);
                    }
                    let disks = disks.clone();
                    let trash_stamp = qk_core::trash::trash_stamp();
                    let trash_items = *trash_cache.get(trash_stamp, qk_core::trash::trash_count);
                    let date_clock = qk_core::date_labels::DateClock::capture();
                    let changed = force_send
                        || last_snapshot.as_ref().is_none_or(|prev| {
                            prev.0 != space
                                || prev.1 != disks
                                || prev.2 != trash_items
                                || prev.3 != trash_stamp
                                || prev.4 != date_clock
                        });
                    if changed {
                        last_snapshot = Some((space, disks.clone(), trash_items, trash_stamp, date_clock));
                        force_send = false;
                        if events.send(ServiceEvent::Status { space, disks, trash_items, trash_stamp, date_clock }).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                    }
                    // Between full reads, only a cheap look for a disk plugged,
                    // pulled, mounted or unmounted.
                    let since = std::time::Instant::now();
                    loop {
                        match status_rx.recv_timeout(DISKS_EVERY) {
                            Ok(next) => {
                                targets = next;
                                // Coalesce a burst of requests into one measurement.
                                while let Ok(next) = status_rx.try_recv() {
                                    targets = next;
                                }
                                force_send = true;
                                break;
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                // What a big folder or a preview left behind goes
                                // back, but not while something moves on screen: an
                                // allocation there would wait for it. Ten frames a
                                // second is a video, a scroll or an animation.
                                let frames = ctx.cumulative_pass_nr();
                                let calm = frames - std::mem::replace(&mut drawn, frames) < 10 * DISKS_EVERY.as_secs();
                                if calm && returned.0 != frames && returned.1.elapsed() >= STATUS_EVERY {
                                    returned = (frames, std::time::Instant::now());
                                    qk_core::procutil::return_free_memory();
                                }
                                if since.elapsed() >= STATUS_EVERY || disks_stamp() != seen {
                                    break;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
            }));
        }

        // Previews: decoding pictures, PDFs and text for the pane and Quick Look.
        let (preview_tx, preview_rx) = mpsc::channel::<PreviewRequest>();
        let (slow_preview_tx, slow_preview_rx) = mpsc::channel::<PreviewRequest>();
        let (media_preview_tx, media_preview_rx) = mpsc::channel::<PreviewRequest>();
        for (name, preview_rx) in [
            ("quack-preview", preview_rx),
            ("quack-preview-slow", slow_preview_rx),
            ("quack-preview-media", media_preview_rx),
        ] {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            let worker = thread::Builder::new().name(name.into()).spawn(move || {
                let mut openers = crate::preview_load::Openers::default();
                while let Ok(first) = preview_rx.recv() {
                    let mut pending = vec![first];
                    pending.extend(preview_rx.try_iter());
                    while !pending.is_empty() {
                        let mut iter = preview_batch(std::mem::take(&mut pending));
                        while let Some((request, keep)) = iter.next() {
                            let preview = keep.then(|| {
                                Box::new(crate::preview_load::load(&request.path, request.kind, request.page, &mut openers))
                            });
                            let event = ServiceEvent::Preview {
                                path: request.path,
                                page: request.page,
                                generation: request.generation,
                                preview,
                            };
                            if events.send(event).is_err() {
                                return;
                            }
                            ctx.request_repaint();
                            // Re-drain after each decode so a rapid scroll cancels queued stale work.
                            let arrived: Vec<_> = preview_rx.try_iter().collect();
                            if !arrived.is_empty() {
                                pending.extend(iter.filter_map(|(req, keep)| keep.then_some(req)));
                                pending.extend(arrived);
                                break;
                            }
                        }
                    }
                }
            });
            workers.extend(worker.ok());
        }

        let size_worker = {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            let persist = !picker;
            thread::spawn(move || sizes::run(size_rx, |path, size| {
                let sent = events.send(ServiceEvent::DirSized { path, size }).is_ok();
                if sent { ctx.request_repaint(); }
                sent
            }, persist))
        };

        let (hash_tx, hash_rx) = mpsc::channel::<(PathBuf, Option<std::time::SystemTime>)>();
        {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            workers.push(thread::spawn(move || {
                for (path, mtime) in hash_rx {
                    let result = hash_regular_file(&path);
                    if events.send(ServiceEvent::Hashed { path, mtime, result }).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            }));
        }

        let (path_tx, path_rx) = mpsc::channel::<(u64, PathBuf)>();
        {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            workers.push(thread::spawn(move || {
                while let Ok((mut id, mut path)) = path_rx.recv() {
                    while let Ok((new_id, new_path)) = path_rx.try_recv() { id = new_id; path = new_path; }
                    let is_dir = path.is_dir();
                    if events.send(ServiceEvent::PathChecked { id, path, is_dir }).is_err() { break; }
                    ctx.request_repaint();
                }
            }));
        }

        // Settings and session change in bursts: only the latest of each is written.
        let (persist_tx, persist_rx) = mpsc::channel::<PersistMsg>();
        let config_worker = thread::spawn(move || {
            let flush = |pending_config: &mut Option<Box<qk_core::Config>>, pending_session: &mut Option<qk_core::session::Session>| {
                if let Some(config) = pending_config.take() {
                    if let Err(err) = config.save() {
                        qk_core::log::warn("config", format_args!("failed to save config: {err}"));
                    }
                }
                if let Some(session) = pending_session.take() {
                    if let Err(err) = session.save() {
                        qk_core::log::warn("session", format_args!("failed to save session: {err}"));
                    }
                }
            };
            while let Ok(first) = persist_rx.recv() {
                let mut pending_config = None;
                let mut pending_session = None;
                match first {
                    PersistMsg::Config(c) => pending_config = Some(c),
                    PersistMsg::Session(s) => pending_session = Some(s),
                }
                while let Ok(newer) = persist_rx.recv_timeout(Duration::from_millis(150)) {
                    match newer {
                        PersistMsg::Config(c) => pending_config = Some(c),
                        PersistMsg::Session(s) => pending_session = Some(s),
                    }
                }
                flush(&mut pending_config, &mut pending_session);
            }
        });

        let (disk_tx, disk_rx) = mpsc::channel::<DiskRequest>();
        let disk_worker = {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            let sizes = SizeInvalidator(size_tx.clone());
            thread::spawn(move || {
                for request in disk_rx {
                    let event = match request {
                        DiskRequest::Mount(device) => {
                            let result = crate::udisks::sandbox_allows(&device)
                                .and_then(|()| qk_core::disks::mount(&device));
                            ServiceEvent::Mounted { device, result }
                        }
                        DiskRequest::Unmount(path) => {
                            let device = device_mounted_at(&path);
                            let result = match &device {
                                Some(device) => crate::udisks::sandbox_allows(device)
                                    .and_then(|()| qk_core::disks::unmount(device))
                                    .inspect(|()| {
                                        // The disk is unmounted either way; a lock that fails is only logged.
                                        if let Err(error) = crate::udisks::lock_after_unmount(device) {
                                            qk_core::log::warn("udisks", format_args!("lock after unmount: {error}"));
                                        }
                                    }),
                                None => Err(tr!("Disk not found", "Disco não encontrado").to_string()),
                            };
                            ServiceEvent::Unmounted { path, device, result }
                        }
                        DiskRequest::SetLabel { device, path, label } => {
                            let result = crate::udisks::set_label(&device, &label).map(|()| DiskOutcome::Done);
                            ServiceEvent::DiskDone { device, path, verb: DiskVerb::Rename, left: Vec::new(), result }
                        }
                        DiskRequest::PowerOff { device, path } => {
                            let mut left = Vec::new();
                            let result = crate::udisks::power_off(&device, &block_devices(), &mut left);
                            let result = result.map(|()| DiskOutcome::Done);
                            ServiceEvent::DiskDone { device, path, verb: DiskVerb::PowerOff, left, result }
                        }
                        DiskRequest::Format { device, path, fstype, label } => {
                            let mut left = Vec::new();
                            let result = crate::udisks::format(&device, &fstype, &label, &block_devices(), &mut left);
                            let result = result.map(|()| DiskOutcome::Done);
                            ServiceEvent::DiskDone { device, path, verb: DiskVerb::Format, left, result }
                        }
                        DiskRequest::Check { device, path, cancel } => {
                            let mut left = Vec::new();
                            let progress = |fraction| {
                                let _ = events.send(ServiceEvent::DiskProgress { device: device.clone(), fraction });
                                ctx.request_repaint();
                            };
                            let result = crate::udisks::check(&device, &block_devices(), &mut left, &cancel, &progress)
                                .map(|checked| match checked {
                                    crate::udisks::Checked::Clean => DiskOutcome::Clean,
                                    crate::udisks::Checked::Repaired => DiskOutcome::Repaired,
                                });
                            ServiceEvent::DiskDone { device, path, verb: DiskVerb::Check, left, result }
                        }
                        DiskRequest::Unlock { device, path, passphrase } => {
                            let result = crate::udisks::unlock(&device, &passphrase);
                            drop(passphrase);
                            ServiceEvent::Unlocked { device, path, result }
                        }
                        DiskRequest::OpenImage(image) => {
                            let result = crate::udisks::open_image(&image);
                            ServiceEvent::ImageOpened { image, result }
                        }
                        DiskRequest::WriteTargets(image) => {
                            let size = std::fs::metadata(&image).map_or(0, |m| m.len());
                            let mut targets = qk_core::disks::write_targets(&block_devices(), &image, size);
                            targets.retain(|t| crate::udisks::sandbox_allows(&t.device).is_ok());
                            ServiceEvent::WriteTargets { image, targets }
                        }
                        DiskRequest::OpenInDisks(device) => {
                            let mut arg = std::ffi::OsString::from("--block-device=");
                            arg.push(&device);
                            match std::process::Command::new("gnome-disks")
                                .arg(arg)
                                .stdin(std::process::Stdio::null())
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .spawn()
                            {
                                // Reaped on the shared reaper thread: the disk worker keeps going.
                                Ok(child) => {
                                    crate::apps::reap(child);
                                    continue;
                                }
                                Err(_) => ServiceEvent::Notice(tr!("Install gnome-disk-utility to open it in Disks", "Instale o gnome-disk-utility para abrir no Discos").into()),
                            }
                        }
                    };
                    sizes.disk_event(&event);
                    if events.send(event).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            })
        };

        let (clip_tx, clip_rx) = mpsc::channel::<ClipJob>();
        {
            let events = event_tx.clone();
            let ctx = ctx.clone();
            workers.push(thread::spawn(move || run_clipboard(clip_rx, events, ctx)));
        }

        Self {
            clip_tx,
            ctx,
            event_tx,
            listing_trace,
            list_tx,
            pick_show: Default::default(),
            live_listings: ListingTickets::default(),
            path_tx,
            next_path: Cell::new(1),
            task_tx,
            app_tx,
            network_tx,
            network_worker: Some(network_worker),
            status_tx,
            preview_tx,
            slow_preview_tx,
            media_preview_tx,
            events: event_rx,
            hash_tx,
            size_tx,
            size_worker: Some(size_worker),
            disk_tx,
            disk_worker: Some(disk_worker),
            persist_tx: (!picker).then_some(persist_tx),
            config_worker: Some(config_worker),
            next_op: std::cell::Cell::new(1),
            watch_tx,
            watching: RefCell::new(Vec::new()),
            theme_listening: Cell::new(false),
            task_worker: Some(task_worker),
            action_tx,
            action_worker: Some(action_worker),
            archive_cancels: RefCell::new(Vec::new()),
            custom_workers: RefCell::new(Vec::new()),
            shutdown,
            _workers: workers,
        }
    }

    pub fn network(&self, request: crate::network::Request) { let _ = self.network_tx.send(request); }

    pub fn apps(&self, request: crate::apps::AppRequest) {
        let _ = self.app_tx.send(request);
    }

    pub fn attach_bus(&self, attachment: crate::bus::Attachment) {
        attachment.attach(self.event_tx.clone(), self.ctx.clone());
    }

    pub fn attach_wayland(&self, cc: &eframe::CreationContext<'_>) -> Option<crate::wl::WlLink> {
        let link = crate::wl::WlLink::from_context(cc, self.event_tx.clone());
        if let Some(link) = &link {
            let _ = self.clip_tx.send(ClipJob::Link(link.requester()));
        }
        link
    }

    pub fn save_config(&self, config: qk_core::Config) {
        if let Some(tx) = &self.persist_tx {
            let _ = tx.send(PersistMsg::Config(Box::new(config)));
        }
    }

    pub fn save_session(&self, session: qk_core::session::Session) {
        if let Some(tx) = &self.persist_tx {
            let _ = tx.send(PersistMsg::Session(session));
        }
    }

    pub fn listing_applied(&self, dir: &std::path::Path, gen: u64) {
        if let Some(trace) = &self.listing_trace {
            let at_us = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros();
            let _ = trace.send((gen, dir.to_path_buf(), at_us));
        }
    }

    pub fn recent(&self, id: u64, file: PathBuf, hidden: PathBuf) {
        let _ = self.list_tx.send(ListRequest::Recent { id, file, hidden });
    }

    /// Adds `paths` to the hidden list, then answers like `recent`. Its own
    /// thread: a hide never waits behind slow folder listings.
    pub fn hide_recent(&self, id: u64, file: PathBuf, hidden: PathBuf, paths: Vec<PathBuf>) {
        let events = self.event_tx.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            if hide_recent(&hidden, &paths, std::time::SystemTime::now()).is_err() {
                let _ = events.send(ServiceEvent::Notice(tr!("Could not hide it from Recents", "Não foi possível ocultar dos recentes").into()));
            }
            let entries = read_recent(&file, &hidden);
            let _ = events.send(ServiceEvent::RecentListed { id, entries });
            ctx.request_repaint();
        });
    }

    /// Folders listed from now on show only what the picker accepts.
    pub fn set_pick_show(&self, show: PickShow) {
        *self.pick_show.borrow_mut() = Some(Arc::new(show));
    }

    pub fn list(&self, dir: PathBuf, gen: u64, options: ReadOptions) {
        let live = self.live_listings.issue(gen);
        let show = self.pick_show.borrow().clone();
        let _ = self.list_tx.send(ListRequest::List { dir, gen, options, live, show });
    }

    /// Watches exactly these folders; sends only when the set changed, so it
    /// can be called every frame.
    pub fn watch_folders<'a>(&self, dirs: impl Iterator<Item = &'a std::path::Path> + Clone) {
        if self.watching.borrow().iter().map(PathBuf::as_path).eq(dirs.clone()) {
            return;
        }
        let dirs: Vec<PathBuf> = dirs.map(PathBuf::from).collect();
        let _ = self.watch_tx.send(crate::folder_watch::WatchMsg::Show(dirs.clone()));
        *self.watching.borrow_mut() = dirs;
    }

    /// Starts following the desktop theme (once; later calls do nothing).
    pub fn follow_system_theme(&self) {
        if self.theme_listening.replace(true) {
            return;
        }
        let events = self.event_tx.clone();
        let ctx = self.ctx.clone();
        crate::system_theme::spawn(move |dark| {
            let sent = events.send(ServiceEvent::SystemTheme(dark)).is_ok();
            ctx.request_repaint();
            sent
        });
    }

    /// Only UI-owned bookkeeping is borrowed here; workers see atomic tickets.
    pub fn retain_listings(&self, generations: impl Iterator<Item = u64>) {
        self.live_listings.retain(generations);
    }

    pub fn ask_release(&self) {
        let (events, ctx) = (self.event_tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let kept = qk_core::places::data_dir().join("release");
            let newer = qk_core::release::newer(&kept, env!("CARGO_PKG_VERSION"), qk_core::release::ask);
            if events.send(ServiceEvent::Release(newer)).is_ok() { ctx.request_repaint(); }
        });
    }

    /// Opens an address in the browser.
    pub fn open_page(&self, address: &'static str) {
        let (events, ctx) = (self.event_tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let asked = std::time::Instant::now();
            let opened = std::process::Command::new("xdg-open")
                .arg(address)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            // `xdg-open` may stay as the browser itself: how that ends later is not an answer.
            let answered = asked.elapsed() < Duration::from_secs(10);
            if answered && !opened.is_ok_and(|status| status.success()) {
                let _ = events.send(ServiceEvent::Notice(trf!("Could not open {address}", "Não foi possível abrir {address}")));
                ctx.request_repaint();
            }
        });
    }

    /// Offers a file to a phone; the answer is `PhoneReady`, or a notice.
    pub fn send_to_phone(&self, id: u64, path: PathBuf) {
        let (events, ctx) = (self.event_tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let picture = qk_media::thumb::source_for(&path).map(|_| {
                let path = path.clone();
                move || {
                    let mut png = std::io::Cursor::new(vec![]);
                    qk_media::thumb::picture(&path, 512)?.write_to(&mut png, image::ImageFormat::Png).ok()?;
                    Some(png.into_inner())
                }
            });
            let sent = {
                let (events, ctx) = (events.clone(), ctx.clone());
                move || if events.send(ServiceEvent::PhoneSent(id)).is_ok() { ctx.request_repaint(); }
            };
            let ready = std::fs::metadata(&path).and_then(|about| {
                let name = path.file_name().unwrap_or_default().to_os_string();
                let entry = qk_core::Entry::new(name, path.clone(), qk_core::EntryKind::File).with_metadata(&about);
                Ok(Box::new((qk_core::phone::Offer::start(&path, picture, sent)?, entry)))
            });
            let _ = events.send(match ready {
                Ok(offer) => ServiceEvent::PhoneReady { id, offer },
                Err(error) => ServiceEvent::Notice(trf!("Could not send to phone: {error}", "Não foi possível enviar para o celular: {error}")),
            });
            ctx.request_repaint();
        });
    }

    pub fn open_terminal(&self, dir: PathBuf) {
        let events = self.event_tx.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let candidates: &[(&str, &[&str])] = &[
                ("ghostty", &[]),
                ("kitty", &[]),
                ("xdg-terminal-exec", &[]),
            ];
            for (program, args) in candidates {
                let spawned = std::process::Command::new(program)
                    .args(*args)
                    .current_dir(&dir)
                    .spawn();
                if let Ok(mut child) = spawned {
                    // Reap child on this detached thread so terminals never become zombies.
                    let _ = child.wait();
                    return;
                }
            }
            let _ = events.send(ServiceEvent::Notice(tr!("No terminal found", "Nenhum terminal encontrado").into()));
            ctx.request_repaint();
        });
    }

    pub fn check_path(&self, path: PathBuf) -> u64 {
        let id = self.next_path.get();
        self.next_path.set(id + 1);
        let _ = self.path_tx.send((id, path));
        id
    }

    /// Queues an operation; it runs after the ones before it.
    pub fn run_op(&self, request: OpRequest, policy: qk_core::ConflictPolicy, verify: bool) -> OpHandle {
        let id = self.next_op.get();
        self.next_op.set(id + 1);
        let handle = OpHandle {
            id,
            cancel: Arc::new(AtomicBool::new(false)),
            verify: Arc::new(AtomicBool::new(verify)),
        };
        if matches!(
            &request,
            OpRequest::Compress { .. }
                | OpRequest::Extract { .. }
                | OpRequest::ExtractSelected { .. }
                | OpRequest::Action { .. }
                | OpRequest::Copy { .. }
                | OpRequest::Move { .. }
                | OpRequest::Duplicate { .. }
                | OpRequest::WriteImage { .. }
        ) {
            let mut pending = self.archive_cancels.borrow_mut();
            pending.retain(|cancel| cancel.strong_count() > 0);
            pending.push(Arc::downgrade(&handle.cancel));
        }
        let queue = if matches!(&request, OpRequest::Action { .. }) { &self.action_tx } else { &self.task_tx };
        let _ = queue.send(TaskRequest::Op {
            id,
            request,
            policy,
            verify: Arc::clone(&handle.verify),
            cancel: Arc::clone(&handle.cancel),
        });
        handle
    }

    pub fn undo(&self) {
        let _ = self.task_tx.send(TaskRequest::Undo);
    }

    pub fn clipboard_write(&self, paths: Vec<PathBuf>, cut: bool) {
        let _ = self.clip_tx.send(ClipJob::WritePaths { paths, cut });
    }

    pub fn tag(&self, paths: Vec<PathBuf>, id: String) {
        let _ = self.task_tx.send(TaskRequest::Tag { paths, id, add: false });
    }

    /// Takes a deleted tag off the files the index found with it.
    pub fn drop_tag(&self, id: String, paths: Vec<PathBuf>) {
        let _ = self.task_tx.send(TaskRequest::DropTag { id, paths });
    }

    pub fn list_trash(&self) {
        let _ = self.task_tx.send(TaskRequest::ListTrash);
    }

    /// Puts the tag `id` on every path that does not have it yet.
    pub fn add_tag(&self, paths: Vec<PathBuf>, id: String) {
        let _ = self.task_tx.send(TaskRequest::Tag { paths, id, add: true });
    }

    /// A text field's copy, onto the system clipboard.
    pub fn clipboard_write_text(&self, text: String) {
        let _ = self.clip_tx.send(ClipJob::WriteText(text));
    }

    /// The system clipboard's text for a field in `viewport`, answered with
    /// `ServiceEvent::ClipboardText`.
    pub fn clipboard_read_text(&self, viewport: egui::ViewportId) {
        let _ = self.clip_tx.send(ClipJob::ReadText(viewport));
    }

    pub fn clipboard_read(&self, viewport: egui::ViewportId, tab_id: u64, dest_dir: PathBuf) {
        let _ = self.clip_tx.send(ClipJob::ReadPaths { viewport, tab_id, dest_dir });
    }

    /// Re-measures free space and the trash now, for these targets.
    pub fn refresh_status(&self, targets: StatusTargets) {
        let _ = self.status_tx.send(targets);
    }

    pub fn mount(&self, device: PathBuf) {
        let _ = self.disk_tx.send(DiskRequest::Mount(device));
    }

    pub fn disk(&self, request: DiskRequest) {
        if let DiskRequest::Check { cancel, .. } = &request {
            let mut cancels = self.archive_cancels.borrow_mut();
            cancels.retain(|w| w.strong_count() > 0);
            cancels.push(Arc::downgrade(cancel));
        }
        let _ = self.disk_tx.send(request);
    }

    /// Unmounts whatever is mounted at `path` now (asked again, not taken
    /// from the sidebar, which may be seconds old).
    pub fn unmount(&self, path: PathBuf) {
        let _ = self.disk_tx.send(DiskRequest::Unmount(path));
    }

    /// The folders whose size in bytes is wanted now; replaces the last list.
    pub fn dir_sizes(&self, wanted: Vec<PathBuf>) {
        let _ = self.size_tx.send(sizes::Request::Wanted(wanted));
    }

    pub fn sizes_changed(&self, paths: Vec<PathBuf>) {
        SizeInvalidator(self.size_tx.clone()).changed(paths);
    }

    pub fn sizes_rescan(&self, roots: Vec<PathBuf>) {
        SizeInvalidator(self.size_tx.clone()).rescan(roots);
    }

    /// Owns custom commands until shutdown: cancel, reap, then persist sizes.
    pub fn custom_action(&self, name: String, runs: Vec<Vec<std::ffi::OsString>>, dir: PathBuf) {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut pending = self.archive_cancels.borrow_mut();
        pending.retain(|cancel| cancel.strong_count() > 0);
        pending.push(Arc::downgrade(&cancel));
        let (events, ctx, sizes) = (self.event_tx.clone(), self.ctx.clone(), SizeInvalidator(self.size_tx.clone()));
        let worker = thread::spawn(move || {
            let result = crate::actions::run_custom(&runs, &dir, &|| cancel.load(Ordering::Acquire), &sizes);
            let line = match result {
                Ok(()) => trf!("{name}: done", "{name}: pronto"),
                Err(error) => format!("{name}: {error}"),
            };
            if events.send(ServiceEvent::Notice(line)).is_ok() { ctx.request_repaint(); }
        });
        let mut workers = self.custom_workers.borrow_mut();
        workers.retain(|handle| !handle.is_finished());
        workers.push(worker);
    }

    pub fn sizes_forget(&self, dirs: Vec<PathBuf>) {
        let _ = self.size_tx.send(sizes::Request::Forget(dirs));
    }

    /// BLAKE3 of one file, for the version modified at `mtime`.
    pub fn hash(&self, path: PathBuf, mtime: Option<std::time::SystemTime>) {
        let _ = self.hash_tx.send((path, mtime));
    }

    pub fn preview(&self, path: PathBuf, kind: qk_core::EntryKind, page: u32, generation: u64) {
        let queue = match crate::preview_load::queue(&path, kind) {
            crate::preview_load::Queue::Fast => &self.preview_tx,
            crate::preview_load::Queue::Slow => &self.slow_preview_tx,
            crate::preview_load::Queue::Media => &self.media_preview_tx,
        };
        let _ = queue.send(PreviewRequest { path, kind, page, generation });
    }

    pub fn drain(&self) -> Vec<ServiceEvent> {
        self.events.try_iter().collect()
    }
}


impl Drop for Service {
    /// Quitting right after a change still writes it: the writer drains and stops.
    fn drop(&mut self) {
        // Cancel queued and active archives before the event loop exits. Main
        // joins this worker afterward, allowing staging cleanup and child reaping
        // without doing disk IO or waiting for the decoder in a UI callback.
        if let Some(worker) = self.size_worker.take() {
            let _ = self.shutdown.send(Shutdown::FolderSizes(SizeShutdown {
                stop: self.size_tx.clone(), worker,
            }));
        }
        let _ = self.network_tx.send(crate::network::Request::Stop);
        if let Some(worker) = self.network_worker.take() { let _ = self.shutdown.send(Shutdown::Operations(worker)); }
        for cancel in self.archive_cancels.get_mut().iter().filter_map(std::sync::Weak::upgrade) {
            cancel.store(true, Ordering::Release);
        }
        for worker in self.custom_workers.get_mut().drain(..) {
            let _ = self.shutdown.send(Shutdown::Operations(worker));
        }
        // Shut down actions before tasks so any final TaskRequest::Journal
        // emitted by an action is persisted before the task worker joins.
        if let Some(worker) = self.action_worker.take() {
            let _ = self.shutdown.send(Shutdown::Operations(worker));
        }
        if let Some(worker) = self.disk_worker.take() {
            let _ = self.shutdown.send(Shutdown::Operations(worker));
        }
        if let Some(worker) = self.task_worker.take() {
            let _ = self.shutdown.send(Shutdown::Operations(worker));
        }
        for live in self.live_listings.0.get_mut().values() { live.store(false, Ordering::Release); }
        let _ = self.watch_tx.send(crate::folder_watch::WatchMsg::Stop);
        drop(self.persist_tx.take());
        if let Some(worker) = self.config_worker.take() {
            let _ = worker.join();
        }
    }
}

/// Picture sizes and lengths for the list, from the thumbnail cache or the
/// image header; only files a thumbnail could be made of are looked at.
pub(super) fn add_media_facts(listing: &mut Listing) {
    let root = qk_media::thumb::default_cache_root();
    let known = |entry: &qk_core::Entry| entry.mtime.filter(|_| entry.kind == qk_core::EntryKind::File);
    let files: Vec<_> = listing.entries.iter().filter_map(|entry| Some((entry.path.as_path(), known(entry)?))).collect();
    let mut facts = qk_media::listing_facts::read_all(&root, &files).into_iter();
    for entry in listing.entries.iter_mut().filter(|entry| known(entry).is_some()) {
        let facts = facts.next().flatten();
        entry.media = facts.map(|facts| Box::new(qk_core::MediaInfo { size: facts.size, length_ms: facts.length_ms }));
    }
}

/// Opt-in benchmark receipt; runs on listing workers only.
pub(super) fn trace_listing(state: &str, gen: u64, dir: &std::path::Path, started: std::time::Instant) {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("QUACK_DEBUG_LISTING").is_some() {
        qk_core::to_stderr!("listing state={state} gen={gen} elapsed_ms={:.3} at_us={} dir={}",
            started.elapsed().as_secs_f64() * 1000.0,
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros(), dir.display());
    }
    #[cfg(not(feature = "test-hooks"))]
    let _ = (state, gen, dir, started);
}

/// Every expensive stage has its own cancellation boundary. An in-flight
/// read may finish, but its media pass and publication are no longer wanted.
pub(super) fn current_listing(
    live: &AtomicBool,
    read: impl FnOnce() -> Listing,
    media: impl FnOnce(&mut Listing),
) -> Result<Listing, &'static str> {
    if !live.load(Ordering::Acquire) { return Err("discarded-before-read"); }
    let mut listing = read();
    if !live.load(Ordering::Acquire) { return Err("discarded-before-media"); }
    media(&mut listing);
    if !live.load(Ordering::Acquire) { return Err("discarded-before-publish"); }
    Ok(listing)
}

#[derive(Default)]
pub(super) struct Stamped<T> {
    stamp: Option<u64>,
    value: T,
}

impl<T> Stamped<T> {
    fn get(&mut self, stamp: u64, read: impl FnOnce() -> T) -> &mut T {
        if self.stamp != Some(stamp) {
            self.value = read();
            self.stamp = Some(stamp);
        }
        &mut self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tasks::drop_tag;

    fn path_is_dir_calls(source: &str) -> Vec<String> {
        let mut forbidden = Vec::new();
        for (offset, _) in source.match_indices("is_dir") {
            if !source[offset + "is_dir".len()..].trim_start().starts_with('(') { continue; }
            let prefix = source[..offset].trim_end();
            if let Some(before_dot) = prefix.strip_suffix('.') {
                let receiver = before_dot.trim_end().rsplit(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
                    .next().unwrap_or_default();
                // These receivers are Entry/EntryKind in app.rs, never Path.
                if !matches!(receiver, "e" | "entry" | "hit.kind") { forbidden.push(receiver.to_owned()); }
            } else if prefix.ends_with("::") {
                forbidden.push("associated path predicate".into());
            }
        }
        forbidden
    }

    #[test]
    fn ui_navigation_has_no_filesystem_queries_or_journal_io() {
        for (file, source) in [
            ("app/mod.rs", include_str!("app/mod.rs")),
            ("app/state.rs", include_str!("app/state.rs")),
            ("app/events.rs", include_str!("app/events.rs")),
            ("app/navigation.rs", include_str!("app/navigation.rs")),
            ("app/search.rs", include_str!("app/search.rs")),
            ("app/ops.rs", include_str!("app/ops.rs")),
            ("app/disks.rs", include_str!("app/disks.rs")),
            ("app/input.rs", include_str!("app/input.rs")),
            ("app/ui.rs", include_str!("app/ui.rs")),
            ("app/dialogs.rs", include_str!("app/dialogs.rs")),
            ("app/tests.rs", include_str!("app/tests.rs")),
        ] {
            let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect();
            for query in ["metadata(", "fs::", ".exists(", ".try_exists(", ".is_file(", ".canonicalize(", ".read_dir(", "Journal::load", "self.journal.", "to_stderr!", "eprintln!", "println!"] {
                assert!(!compact.contains(query), "UI filesystem query in {file}: {query}");
            }
            assert!(path_is_dir_calls(source).is_empty(), "UI path predicates in {file}: {:?}", path_is_dir_calls(source));
        }
    }

    fn strip_cfg_test_blocks(source: &str) -> String {
        let mut out = String::with_capacity(source.len());
        let mut lines = source.lines();
        while let Some(line) = lines.next() {
            if line.trim() == "#[cfg(test)]" {
                // Skip attributes/signature until opening brace or semicolon.
                let mut depth = 0i32;
                let mut saw_brace = false;
                for next in lines.by_ref() {
                    if next.trim().starts_with("//") {
                        continue;
                    }
                    for ch in next.chars() {
                        if ch == '{' {
                            saw_brace = true;
                            depth += 1;
                        } else if ch == '}' && saw_brace {
                            depth -= 1;
                        } else if ch == ';' && !saw_brace {
                            depth = -1;
                            break;
                        }
                    }
                    if (saw_brace && depth <= 0) || depth < 0 {
                        break;
                    }
                }
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn ui_production_code_performs_no_blocking_fs_or_subprocess_io() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        collect_rs_files(&root.join("crates/qk-ui/src"), &mut files);
        collect_rs_files(&root.join("crates/qk-app/src/app"), &mut files);
        files.push(root.join("crates/qk-app/src/selection.rs"));
        files.push(root.join("crates/qk-app/src/trash_place.rs"));
        files.sort();
        let forbidden = [
            "std::fs::",
            "std::process::",
            "Command::new",
            "File::open",
            "File::create",
            "OpenOptions::",
            "zbus::blocking",
            "Journal::load",
            "Config::load",
            "Session::load",
            "places::mounts",
            "tags::read",
            ".exists(",
            ".try_exists(",
            ".is_file(",
            ".metadata(",
            ".symlink_metadata(",
            ".read_dir(",
            ".canonicalize(",
        ];
        let mut violations = Vec::new();
        for path in files {
            if path.file_name().is_some_and(|n| n == "tests.rs") {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap();
            let stripped = strip_cfg_test_blocks(&content);
            for (idx, line) in stripped.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("//") {
                    continue;
                }
                // `std::process::id()` is a non-blocking PID lookup used for `/proc/{pid}/exe`.
                let check_line = line.replace("std::process::id()", "");
                for pat in forbidden {
                    if check_line.contains(pat) {
                        violations.push(format!("{}:{}: contains `{pat}`", path.display(), idx + 1));
                    }
                }
            }
        }
        assert!(violations.is_empty(), "Blocking IO found in UI code:\n{}", violations.join("\n"));
    }

    #[test]
    fn io_guard_cannot_be_bypassed_by_receiver_suffixes_or_whitespace() {
        for source in ["file.is_dir()", "some.is_dir()", "path.is_dir ()", "Path::is_dir(&path)"] {
            assert!(!path_is_dir_calls(source).is_empty(), "missed filesystem query: {source}");
        }
        assert!(path_is_dir_calls("entry.is_dir() || e.is_dir() || hit.kind.is_dir()").is_empty());
    }

    fn empty_listing() -> Listing {
        Listing { dir: "/unused".into(), entries: Vec::new(), error: None, denied: None }
    }

    #[test]
    fn canceled_queue_does_not_touch_the_filesystem() {
        let live = AtomicBool::new(false);
        let got = current_listing(&live, || panic!("stale queued read"), |_| panic!("stale media read"));
        assert!(matches!(got, Err("discarded-before-read")));
    }

    #[test]
    fn cancellation_during_read_skips_media() {
        let live = AtomicBool::new(true);
        let got = current_listing(&live, || {
            live.store(false, Ordering::Release);
            empty_listing()
        }, |_| panic!("media for a removed column"));
        assert!(matches!(got, Err("discarded-before-media")));
    }

    #[test]
    fn cancellation_during_media_drops_the_answer() {
        let live = AtomicBool::new(true);
        let got = current_listing(&live, empty_listing, |_| live.store(false, Ordering::Release));
        assert!(matches!(got, Err("discarded-before-publish")));
    }

    #[test]
    fn unchanged_stamps_do_not_repeat_io_and_zero_is_a_valid_stamp() {
        let count = Cell::new(0);
        let mut cache = Stamped::default();
        for stamp in [0, 0, 1, 1, 1, 2] {
            assert_eq!(*cache.get(stamp, || { count.set(count.get() + 1); stamp + 10 }), stamp + 10);
        }
        assert_eq!(count.get(), 3);
    }

    #[test]
    fn queued_undo_observes_the_operation_before_its_ui_response() {
        let root = std::env::temp_dir().join(format!("quack-worker-journal-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("journal.jsonl");
        let worker_path = path.clone();
        let (tx, rx) = mpsc::channel();
        let (events, responses) = mpsc::channel();
        let trash = TrashDirs::at(root.join("Trash"));
        let worker = thread::spawn(move || run_tasks(rx, events, egui::Context::default(), Journal::at(worker_path), trash, SizeInvalidator(mpsc::channel().0)));
        tx.send(TaskRequest::Op {
            id: 1, request: OpRequest::CreateDir { parent: root.clone(), name: "created".into() },
            policy: qk_core::ConflictPolicy::KeepBoth,
            verify: Arc::new(AtomicBool::new(false)), cancel: Arc::new(AtomicBool::new(false)),
        }).unwrap();
        tx.send(TaskRequest::Undo).unwrap();
        drop(tx);
        worker.join().unwrap();
        let responses: Vec<_> = responses.try_iter().collect();
        assert!(responses.iter().any(|e| matches!(e, ServiceEvent::OpFinished { result: Ok(_), .. })));
        assert!(responses.iter().any(|e| matches!(e, ServiceEvent::Undone(Ok(0)))));
        assert!(!root.join("created").exists());
        assert_eq!(Journal::at(path).len(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_undone_operation_comes_back_as_redoable_and_runs_again() {
        let root = std::env::temp_dir().join(format!("quack-worker-redo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        let (tx, rx) = mpsc::channel();
        let (events, responses) = mpsc::channel();
        let journal = Journal::at(root.join("journal.jsonl"));
        let worker = thread::spawn(move || run_tasks(rx, events, egui::Context::default(), journal, TrashDirs::user(), SizeInvalidator::disconnected()));
        let op = |id, request| TaskRequest::Op {
            id, request, policy: qk_core::ConflictPolicy::Ask,
            verify: Arc::new(AtomicBool::new(false)), cancel: Arc::new(AtomicBool::new(false)),
        };
        let renamed = root.join("b.txt");
        // The undo's result and what it offers to redo.
        let undo = || {
            tx.send(TaskRequest::Undo).unwrap();
            let mut redo = None;
            loop {
                match responses.recv_timeout(Duration::from_secs(5)).unwrap() {
                    ServiceEvent::Redoable(request) => redo = request,
                    ServiceEvent::Undone(result) => break (result, redo),
                    _ => {}
                }
            }
        };
        tx.send(op(1, OpRequest::Rename { from: root.join("a.txt"), to: renamed.clone() })).unwrap();
        let (result, redo) = undo();
        assert_eq!(result, Ok(0));
        assert!(root.join("a.txt").exists() && !renamed.exists());
        // The redo is a plain operation again, and its own undo offers it once more.
        tx.send(op(2, redo.expect("redoable"))).unwrap();
        let (result, again) = undo();
        assert_eq!(result, Ok(0));
        assert!(again.is_some() && root.join("a.txt").exists());
        tx.send(op(3, again.unwrap())).unwrap();
        drop(tx);
        worker.join().unwrap();
        assert!(renamed.exists());

        // A new session undoes the rename, but has nothing to redo from the last one.
        let (tx, rx) = mpsc::channel();
        let (events, responses) = mpsc::channel();
        let journal = Journal::at(root.join("journal.jsonl"));
        let worker = thread::spawn(move || run_tasks(rx, events, egui::Context::default(), journal, TrashDirs::user(), SizeInvalidator::disconnected()));
        tx.send(TaskRequest::Undo).unwrap();
        drop(tx);
        worker.join().unwrap();
        let events: Vec<_> = responses.try_iter().collect();
        assert!(events.iter().any(|e| matches!(e, ServiceEvent::Undone(Ok(0)))));
        assert!(events.iter().any(|e| matches!(e, ServiceEvent::Redoable(None))));
        assert!(!events.iter().any(|e| matches!(e, ServiceEvent::Redoable(Some(_)))));
        assert!(root.join("a.txt").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn four_busy_workers_skip_fifty_removed_columns_before_reading() {
        use std::sync::{Barrier, atomic::AtomicUsize};
        let (tx, rx) = mpsc::channel();
        let requests = Arc::new(Mutex::new(rx));
        let (events, responses) = mpsc::channel();
        let entered = Arc::new(Barrier::new(5));
        let release = Arc::new(Barrier::new(5));
        let reads = Arc::new(AtomicUsize::new(0));
        let enriched = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        for _ in 0..4 {
            let (requests, events) = (requests.clone(), events.clone());
            let (entered, release, reads, enriched) = (entered.clone(), release.clone(), reads.clone(), enriched.clone());
            workers.push(thread::spawn(move || run_listings(requests, events, egui::Context::default(), None, |_, _| {
                if reads.fetch_add(1, Ordering::Relaxed) < 4 { entered.wait(); release.wait(); }
                empty_listing()
            }, |_| { enriched.fetch_add(1, Ordering::Relaxed); })));
        }
        drop(events);
        let tickets = ListingTickets::default();
        for gen in 0..4 {
            tx.send(ListRequest::List { dir: format!("/column-{gen}").into(), gen, options: ReadOptions { media: true, ..Default::default() }, live: tickets.issue(gen), show: None }).unwrap();
        }
        entered.wait();
        for gen in 4..54 {
            tx.send(ListRequest::List { dir: format!("/column-{gen}").into(), gen, options: ReadOptions { media: true, ..Default::default() }, live: tickets.issue(gen), show: None }).unwrap();
        }
        tickets.retain(std::iter::once(53));
        drop(tx);
        release.wait();
        for worker in workers { worker.join().unwrap(); }
        let applied: Vec<_> = responses.try_iter().filter_map(|event| match event { ServiceEvent::Listed { gen, .. } => Some(gen), _ => None }).collect();
        println!("queue requested=54 reads={} enriched={} answers={applied:?}", reads.load(Ordering::Relaxed), enriched.load(Ordering::Relaxed));
        assert_eq!(reads.load(Ordering::Relaxed), 5);
        assert_eq!(enriched.load(Ordering::Relaxed), 1);
        assert_eq!(applied, [53]);
    }

    #[test]
    fn stale_previews_clear_before_current_audio_tags_and_wave() {
        let requests = [("old.flac", 0), ("older.flac", 0), ("other.flac", 0), ("song.flac", 0), ("song.flac", 0), ("song.flac", 1)]
            .map(|(path, page)| PreviewRequest { path: path.into(), kind: qk_core::EntryKind::File, page, generation: 0 });
        let got: Vec<_> = preview_batch(requests.into()).map(|(r, keep)| (r.path, r.page, keep)).collect();
        assert_eq!(got, vec![("old.flac".into(), 0, false), ("song.flac".into(), 0, true), ("other.flac".into(), 0, true), ("older.flac".into(), 0, true), ("song.flac".into(), 1, true)]);
    }

    #[test]
    fn replaced_previews_are_cleared_before_loading_the_current_file() {
        let requests = [0, 1, 2, 3, 4, 2].map(|i| PreviewRequest {
            path: PathBuf::from(format!("/file{i}")), kind: qk_core::EntryKind::File, page: 0, generation: 0,
        });
        let got: Vec<_> = preview_batch(requests.into()).map(|(r, keep)| (r.path, keep)).collect();
        let expected: Vec<_> = [(0, false), (1, false), (2, true), (4, true), (3, true)]
            .map(|(i, keep)| (PathBuf::from(format!("/file{i}")), keep)).into();
        assert_eq!(got, expected);
    }

    #[test]
    fn conflict_source_and_destination_both_receive_previews_in_one_burst() {
        let root = std::env::temp_dir().join(format!("quack-conflict-preview-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("source.txt");
        let destination = root.join("destination.txt");
        std::fs::write(&source, "source content").unwrap();
        std::fs::write(&destination, "destination content").unwrap();
        let requests = [&source, &destination].map(|path| PreviewRequest {
            path: path.clone(), kind: qk_core::EntryKind::File, page: 0, generation: 0,
        });
        let mut openers = crate::preview_load::Openers::default();
        let previews: Vec<_> = preview_batch(requests.into()).map(|(request, keep)| {
            let body = keep.then(|| crate::preview_load::load(&request.path, request.kind, request.page, &mut openers).body);
            (request.path, body)
        }).collect();
        std::fs::remove_dir_all(root).unwrap();
        for (path, expected) in [(source, "source content"), (destination, "destination content")] {
            assert!(previews.iter().any(|(p, body)| p == &path && matches!(body, Some(qk_ui::PreviewBody::Text { body, .. }) if body.as_ref() == expected)), "missing preview for {path:?}");
        }
    }

    #[test]
    fn all_current_page_zero_previews_precede_any_wave() {
        let requests = [("source.flac", 0), ("destination.flac", 0), ("selection.flac", 0), ("source.flac", 1), ("destination.flac", 1)]
            .map(|(path, page)| PreviewRequest { path: path.into(), kind: qk_core::EntryKind::File, page, generation: 0 });
        let got: Vec<_> = preview_batch(requests.into()).collect();
        assert!(got.iter().all(|(_, keep)| *keep));
        assert_eq!(got.iter().map(|(r, _)| r.page).collect::<Vec<_>>(), [0, 0, 0, 1, 1]);
    }

    /// Deleting a tag takes only that id off; another tag and an id this app
    /// does not know stay. `/tmp` has no xattrs: the fixture lives in qk-core's target.
    #[test]
    fn dropping_a_tag_keeps_the_other_ids() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../qk-core/target/tag-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let both = dir.join(format!("drop-both-{}.txt", std::process::id()));
        let other = dir.join(format!("drop-other-{}.txt", std::process::id()));
        std::fs::write(&both, b"x").unwrap();
        std::fs::write(&other, b"x").unwrap();
        let ids = |list: &[&str]| list.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        if qk_core::tags::write(&both, &ids(&["t1", "red", "tforeign"])).is_ok() {
            qk_core::tags::write(&other, &ids(&["blue"])).unwrap();
            assert_eq!(drop_tag("t1", &[both.clone(), other.clone()]), 0);
            assert_eq!(qk_core::tags::read(&both), ids(&["red", "tforeign"]));
            assert_eq!(qk_core::tags::read(&other), ids(&["blue"]));
        }
        let _ = std::fs::remove_file(&both);
        let _ = std::fs::remove_file(&other);
    }
}
