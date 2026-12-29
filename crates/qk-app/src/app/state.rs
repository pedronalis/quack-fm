use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Instant;


use qk_core::{
    Entry, History, ListColumn,
    OpRequest, SpaceInfo,
};
use qk_ui::fav_editor::FavEditor;
use qk_ui::tag_editor::TagEditor;
use qk_ui::{
    ChromeState, ColumnsState, ConflictDialogView, InlineEdit, PaneTab,
    ProgressView, QuickLookState, Section, SidebarState, ViewMode, search_results,
};

use crate::selection::Selection;
use crate::service::{
    OpHandle, SearchQuery,
};

use super::ops::progress_view;

pub(super) struct Tab {
    pub(super) id: u64,
    pub(super) columns: ColumnsState,
    pub(super) history: History,
    pub(super) selection: Selection,
    /// Bound to navigation, not a reload generation: stale replies cannot reveal
    /// files in another folder, and background tabs keep their pending names.
    pub(super) reveal: Option<(u64, Vec<std::ffi::OsString>)>,
    /// `opened_id` that is currently navigated in Columns mode, so switching
    /// tabs does not snap a walked-into subfolder back to its own saved view.
    pub(super) columns_opened: Option<u64>,
    /// The Settings tab, open at this section; its columns stay where it
    /// was opened from and are never shown.
    pub(super) settings: Option<Section>,
    /// Pinned tabs stay grouped on the left and resist accidental close.
    pub(super) pinned: bool,
    /// Per-pane view mode, columns and widths when split (`F3`) is active.
    pub(super) pane_view: Option<ViewMode>,
    pub(super) pane_columns: Option<Vec<ListColumn>>,
    pub(super) pane_widths: std::collections::BTreeMap<ListColumn, u16>,
    /// Two panes side by side (F3): the fields above are the active one's.
    pub(super) split: Option<Box<Split>>,
}

/// Snapshot of a recently closed tab for `Ctrl+Shift+T`.
#[derive(Clone, Debug)]
pub(super) struct ClosedTab {
    pub(super) dir: PathBuf,
    pub(super) pinned: bool,
    pub(super) split: Option<qk_core::session::SplitSession>,
    pub(super) index: usize,
}

/// Compare panes: the two folders, read off the UI thread, and the copies
/// that were asked (the folders are read again once they are done).
pub(super) struct CompareState {
    pub(super) tab: u64,
    pub(super) left: PathBuf,
    pub(super) right: PathBuf,
    pub(super) rows: Option<Vec<qk_core::compare::DiffRow>>,
    pub(super) all: bool,
    pub(super) answer: Receiver<Vec<qk_core::compare::DiffRow>>,
    pub(super) cancel: Arc<AtomicBool>,
    /// Copies were started: compare again when no operation is left.
    pub(super) again: bool,
}

impl CompareState {
    pub(super) fn start(tab: u64, left: PathBuf, right: PathBuf, all: bool, ctx: &egui::Context) -> Self {
        let (tx, answer) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (l, r, stop, ctx) = (left.clone(), right.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let rows = qk_core::compare::compare_dirs(&l, &r, &|| stop.load(Ordering::Relaxed));
            if !stop.load(Ordering::Relaxed) && tx.send(rows).is_ok() {
                ctx.request_repaint();
            }
        });
        Self { tab, left, right, rows: None, all, answer, cancel, again: false }
    }
}

impl Drop for CompareState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What fills the space right of the sidebar, first match wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MainArea {
    Unmounted,
    Trash,
    Welcome,
    Recent,
    Search,
    Dupes,
    Compare,
    Split,
    Folder,
}

/// A search's answer; for a search inside files, also the line found in
/// each file, whether it finished and whether it was cut.
pub(super) type SearchAnswer = (crate::service::SearchDone, Option<(Vec<(PathBuf, search_results::Snippet)>, bool, bool, bool)>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexPathTarget {
    Root,
    Exclude,
}

/// One window's own state: `QuackApp::w` is the window being drawn, and
/// `windows` holds the others (the first one's too, while another draws).
/// The index, the config, the journal and the operations are the app's.
pub(super) type PdfTextJob = (PathBuf, std::sync::Arc<std::sync::atomic::AtomicBool>, Receiver<Result<Arc<str>, String>>);

pub(super) struct Window {
    /// Its size when opened.
    pub(super) size: egui::Vec2,
    pub(super) viewport: egui::ViewportId,
    pub(super) closing: bool,
    pub(super) fav_editor: Option<(FavEditor, PathBuf)>,
    pub(super) network_dialog: Option<NetworkDialog>,
    pub(super) sidebar: SidebarState,
    pub(super) tabs: Vec<Tab>,
    pub(super) closed_tabs: VecDeque<ClosedTab>,
    pub(super) active: usize,
    pub(super) chrome: ChromeState,
    pub(super) space: Option<SpaceInfo>,
    pub(super) message: Option<(String, Instant)>,
    pub(super) toast: Option<Toast>,
    pub(super) rename: Option<InlineEdit>,
    pub(super) new_folder: Option<PathBuf>,
    pub(super) new_folder_named: bool,
    pub(super) group: Option<GroupDialog>,
    pub(super) pages: Option<PagesDialog>,
    pub(super) compress_dialog: Option<CompressDialog>,
    pub(super) archive_password: Option<ArchivePasswordDialog>,
    pub(super) phone: Option<PhoneDialog>,
    pub(super) visible_sizes: Vec<PathBuf>,
    pub(super) new_tag: Option<(TagEditor, Vec<PathBuf>)>,
    pub(super) app_picker: Option<(u64, qk_ui::app_picker::AppPicker, Vec<PathBuf>)>,
    pub(super) pending_path: Option<PendingPath>,
    pub(super) confirm_tag: Option<String>,
    pub(super) adding_index_path: Option<IndexPathTarget>,
    pub(super) recent_home: Option<(usize, PathBuf)>,
    pub(super) recent_entries: Vec<Entry>,
    pub(super) recent_cursor: Option<usize>,
    pub(super) recent_sel: Selection,
    pub(super) search_ms: Option<u64>,
    pub(super) search_hits: Vec<qk_index::IndexHit>,
    pub(super) search_ranked: Vec<qk_index::IndexHit>,
    pub(super) search_by_date: bool,
    pub(super) search_selected: Option<usize>,
    pub(super) search_selected_set: BTreeSet<usize>,
    pub(super) search_anchor: Option<usize>,
    pub(super) search_query_done: Option<SearchQuery>,
    pub(super) search_here: bool,
    pub(super) search_content: bool,
    pub(super) search_regex: bool,
    pub(super) search_case: bool,
    pub(super) search_missing_rg: bool,
    pub(super) content: crate::content::ContentSearcher,
    pub(super) content_live: bool,
    pub(super) search_running: bool,
    pub(super) search_snippets: HashMap<PathBuf, search_results::Snippet>,
    pub(super) search_chips: search_results::SearchChips,
    pub(super) search_filter: qk_index::SearchFilter,
    pub(super) tag_filter: Option<String>,
    pub(super) tag_home: (usize, PathBuf),
    pub(super) search_answered: Option<SearchQuery>,
    pub(super) search_capped: bool,
    pub(super) search_input_seen: String,
    pub(super) search_changed_at: Instant,
    /// Fixed when `search_input_seen` changes so relative dates (`data:hoje`) never loop.
    pub(super) search_now: std::time::SystemTime,
    pub(super) quicklook: QuickLookState,
    pub(super) pane_tab: PaneTab,
    pub(super) pane_folder: bool,
    pub(super) pane_hidden: bool,
    pub(super) pdf_text_job: Option<PdfTextJob>,
    pub(super) unmounted: Option<UnmountedPlace>,
    pub(super) welcome: Option<(usize, PathBuf)>,
    pub(super) type_ahead: Option<(String, Instant)>,
    pub(super) select_pattern: Option<(qk_ui::select_pattern::SelectPattern, Vec<PathBuf>, Option<PathBuf>)>,
    pub(super) batch_rename: Option<qk_ui::batch_rename::BatchRename>,
    pub(super) batch_parked: Option<qk_ui::batch_rename::BatchRename>,
    pub(super) disk_dialog: Option<DiskDialog>,
    pub(super) confirm_reset: bool,
    pub(super) had_focus: bool,
    pub(super) window_focused: bool,
    pub(super) pane_shown: bool,
    pub(super) pane_switches: usize,
    /// This window's egui holds a text, so Ctrl+V always reaches it.
    pub(super) clip_primed: bool,
    /// A text field (its id) asked for the clipboard: what egui had, pasted
    /// only when the session has no Wayland clipboard ("" for nothing), and
    /// how many Ctrl+V are waiting.
    pub(super) paste_wait: Option<(egui::Id, String, usize)>,
    /// The clipboard's text, pasted next frame if that field still has the focus.
    pub(super) paste_ready: Option<(egui::Id, String)>,
    pub(super) compare: Option<CompareState>,
    pub(super) dupes: Option<DupesState>,
    pub(super) band_pane: Option<bool>,
    pub(super) save_on_release: bool,
    pub(super) zoom_wheel: f32,
    pub(super) marquee_base: BTreeSet<usize>,
    pub(super) window_title: String,
    pub(super) title_dir: PathBuf,
    pub(super) confirm_delete: Option<Vec<PathBuf>>,
    pub(super) confirm_dupes_trash: bool,
    pub(super) confirm_perms_recursive: Option<(PathBuf, u32)>,
    pub(super) symlink_edit: Option<(PathBuf, String, bool)>,
    pub(super) palette_modal: Option<qk_ui::palette_modal::PaletteState>,
    pub(super) trash_place: crate::trash_place::TrashPlace,
    pub(super) git_job: Option<super::GitJob>,
    pub(super) git_repo_loaded: Option<PathBuf>,
    pub(super) git_dirty: bool,
    pub(super) focus_region: usize,
    /// The folder whose view was last applied: tab, right pane active,
    /// `opened_id` and focus. A new one shows in the folder's own view.
    pub(super) view_key: Option<(u64, bool, u64, PathBuf)>,
}

/// What egui's own clipboard holds until a text field copies: never pasted.
pub(super) const CLIP_PRIME: &str = "\u{2063}";

impl Window {
    /// True when any window-local modal, popover, or inline editor owns keyboard input.
    pub(super) fn has_modal(&self) -> bool {
        self.chrome.path.is_some()
            || self.quicklook.is_open()
            || self.rename.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_dupes_trash
            || self.confirm_perms_recursive.is_some()
            || self.symlink_edit.is_some()
            || self.palette_modal.is_some()
            || self.group.is_some()
            || self.new_tag.is_some()
            || self.network_dialog.is_some()
            || self.app_picker.is_some()
            || self.fav_editor.is_some()
            || self.confirm_tag.is_some()
            || self.confirm_reset
            || self.sidebar.disk_rename.is_some()
            || self.disk_dialog.is_some()
            || self.trash_place.confirm.is_some()
            || self.select_pattern.is_some()
            || self.batch_rename.is_some()
            || self.compress_dialog.is_some()
            || self.archive_password.is_some()
            || self.pages.is_some()
            || self.phone.as_ref().is_some_and(|phone| phone.offer.is_some())
    }

    pub(super) fn new(viewport: egui::ViewportId, size: egui::Vec2, tabs: Vec<Tab>, chrome: ChromeState, ctx: &egui::Context) -> Self {
        Self {
            size,
            viewport,
            tabs,
            closed_tabs: VecDeque::new(),
            chrome,
            // /proc/PID/exe still runs after the binary is replaced by an install.
            content: crate::content::ContentSearcher::new(
                ctx.clone(),
                PathBuf::from(format!("/proc/{}/exe", std::process::id())),
            ),
            closing: false,
            fav_editor: None,
            network_dialog: None,
            sidebar: SidebarState::default(),
            active: 0,
            space: None,
            message: None,
            toast: None,
            rename: None,
            new_folder: None,
            new_folder_named: false,
            group: None,
            pages: None,
            compress_dialog: None,
            archive_password: None,
            phone: None,
            visible_sizes: Vec::new(),
            new_tag: None,
            app_picker: None,
            pending_path: None,
            confirm_tag: None,
            adding_index_path: None,
            recent_home: None,
            recent_entries: Vec::new(),
            recent_cursor: None,
            recent_sel: Selection::default(),
            search_ms: None,
            search_hits: Vec::new(),
            search_ranked: Vec::new(),
            search_by_date: false,
            search_selected: None,
            search_selected_set: BTreeSet::new(),
            search_anchor: None,
            search_query_done: None,
            search_here: false,
            search_content: false,
            search_regex: false,
            search_case: false,
            search_missing_rg: false,
            content_live: false,
            search_running: false,
            search_snippets: HashMap::new(),
            search_chips: Default::default(),
            search_filter: Default::default(),
            tag_filter: None,
            tag_home: (0, PathBuf::new()),
            search_answered: None,
            search_capped: false,
            search_input_seen: String::new(),
            search_changed_at: Instant::now(),
            search_now: std::time::SystemTime::now(),
            quicklook: QuickLookState::default(),
            pane_tab: PaneTab::default(),
            pane_folder: false,
            pane_hidden: false,
            pdf_text_job: None,
            unmounted: None,
            welcome: None,
            type_ahead: None,
            select_pattern: None,
            batch_rename: None,
            batch_parked: None,
            disk_dialog: None,
            confirm_reset: false,
            had_focus: false,
            window_focused: true,
            pane_shown: false,
            pane_switches: 0,
            clip_primed: false,
            paste_wait: None,
            paste_ready: None,
            compare: None,
            dupes: None,
            band_pane: None,
            save_on_release: false,
            zoom_wheel: 0.0,
            marquee_base: BTreeSet::new(),
            window_title: String::new(),
            title_dir: PathBuf::new(),
            confirm_delete: None,
            confirm_dupes_trash: false,
            confirm_perms_recursive: None,
            symlink_edit: None,
            palette_modal: None,
            trash_place: crate::trash_place::TrashPlace::default(),
            git_job: None,
            git_repo_loaded: None,
            git_dirty: true,
            focus_region: 1,
            view_key: None,
        }
    }
}

/// Find duplicates, over one tab's folder.
pub(super) struct DupesState {
    pub(super) tab: u64,
    /// The folder open when it began: leaving it closes the search.
    pub(super) over: PathBuf,
    pub(super) root: PathBuf,
    /// The last answer, kept on screen while a new search runs.
    pub(super) groups: Option<Vec<qk_core::dupes::DupeGroup>>,
    /// Bound for the trash: all but the oldest of each group, to begin with.
    pub(super) marked: HashSet<PathBuf>,
    pub(super) seen: Arc<AtomicU64>,
    /// Bytes read while comparing contents.
    pub(super) read: Arc<AtomicU64>,
    pub(super) answer: Receiver<Vec<qk_core::dupes::DupeGroup>>,
    pub(super) cancel: Arc<AtomicBool>,
    /// Files went to the trash or came back: search again when no operation is left.
    pub(super) again: bool,
}

impl DupesState {
    pub(super) fn start(tab: u64, over: PathBuf, root: PathBuf, ctx: &egui::Context) -> Self {
        let (_, answer) = std::sync::mpsc::channel();
        let mut state = Self {
            tab,
            over,
            root,
            groups: None,
            marked: HashSet::new(),
            seen: Arc::default(),
            read: Arc::default(),
            answer,
            cancel: Arc::default(),
            again: false,
        };
        state.search(ctx);
        state
    }

    /// A new search; the one running stops.
    pub(super) fn search(&mut self, ctx: &egui::Context) {
        self.cancel.store(true, Ordering::Relaxed);
        let (tx, answer) = std::sync::mpsc::channel();
        (self.answer, self.cancel, self.seen, self.read, self.again) =
            (answer, Arc::default(), Arc::default(), Arc::default(), false);
        let (root, stop, ctx) = (self.root.clone(), self.cancel.clone(), ctx.clone());
        let (seen, read) = (self.seen.clone(), self.read.clone());
        std::thread::spawn(move || {
            let progress = |files, bytes| {
                seen.store(files, Ordering::Relaxed);
                read.store(bytes, Ordering::Relaxed);
                ctx.request_repaint();
            };
            let groups = qk_core::dupes::find(&root, &|| stop.load(Ordering::Relaxed), &progress);
            if !stop.load(Ordering::Relaxed) && tx.send(groups).is_ok() {
                ctx.request_repaint();
            }
        });
    }
}

impl Drop for DupesState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The pane of a split tab that is not active, kept whole.
pub(super) struct Pane {
    pub(super) columns: ColumnsState,
    pub(super) history: History,
    pub(super) selection: Selection,
    pub(super) reveal: Option<(u64, Vec<std::ffi::OsString>)>,
    pub(super) columns_opened: Option<u64>,
    pub(super) pane_view: Option<ViewMode>,
    pub(super) pane_columns: Option<Vec<ListColumn>>,
    pub(super) pane_widths: std::collections::BTreeMap<ListColumn, u16>,
}

pub(super) struct Split {
    pub(super) other: Pane,
    /// The active pane is the left one.
    pub(super) left_active: bool,
    /// Width fraction for the left pane (`0.25..=0.75`).
    pub(super) ratio: f32,
}

impl Tab {
    pub(super) fn new(dir: PathBuf, show_hidden: bool) -> Self {
        Self {
            id: qk_ui::columns::allocate_gen(),
            columns: ColumnsState::new(dir.clone(), show_hidden),
            history: History::new(dir),
            selection: Selection::default(),
            reveal: None,
            columns_opened: None,
            settings: None,
            pinned: false,
            pane_view: None,
            pane_columns: None,
            pane_widths: std::collections::BTreeMap::new(),
            split: None,
        }
    }

    /// Opens a second pane on the same folder, or closes it (the active one stays).
    pub(super) fn toggle_split(&mut self, show_hidden: bool) {
        if self.split.take().is_some() {
            return;
        }
        let dir = self.columns.focus_dir();
        let other = Pane {
            columns: ColumnsState::new(dir.clone(), show_hidden),
            history: History::new(dir),
            selection: Selection::default(),
            reveal: None,
            columns_opened: None,
            pane_view: self.pane_view,
            pane_columns: self.pane_columns.clone(),
            pane_widths: self.pane_widths.clone(),
        };
        self.split = Some(Box::new(Split { other, left_active: true, ratio: 0.5 }));
    }

    /// The other pane becomes the active one.
    pub(super) fn swap_panes(&mut self) {
        let Some(split) = self.split.as_mut() else { return };
        std::mem::swap(&mut self.columns, &mut split.other.columns);
        std::mem::swap(&mut self.history, &mut split.other.history);
        std::mem::swap(&mut self.selection, &mut split.other.selection);
        std::mem::swap(&mut self.reveal, &mut split.other.reveal);
        std::mem::swap(&mut self.columns_opened, &mut split.other.columns_opened);
        std::mem::swap(&mut self.pane_view, &mut split.other.pane_view);
        std::mem::swap(&mut self.pane_columns, &mut split.other.pane_columns);
        std::mem::swap(&mut self.pane_widths, &mut split.other.pane_widths);
        split.left_active = !split.left_active;
    }

    /// Runs `f` with the other pane as the active one, then puts it back.
    pub(super) fn with_other<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> Option<T> {
        self.split.as_ref()?;
        self.swap_panes();
        let out = f(self);
        self.swap_panes();
        Some(out)
    }

    /// Both panes' columns: listings, watching and reloads reach the hidden one too.
    pub(super) fn all_columns(&self) -> impl Iterator<Item = &ColumnsState> + Clone {
        std::iter::once(&self.columns).chain(self.split.as_ref().map(|s| &s.other.columns))
    }

    pub(super) fn all_columns_mut(&mut self) -> impl Iterator<Item = &mut ColumnsState> {
        std::iter::once(&mut self.columns).chain(self.split.as_mut().map(|s| &mut s.other.columns))
    }

    pub(super) fn launched(
        start: crate::service::StartupTab,
        root: Option<&Path>,
        other_root: Option<&Path>,
        show_hidden: bool,
    ) -> Self {
        let hidden = start.reveal.iter().any(|name| name.as_encoded_bytes().starts_with(b"."));
        let mut tab = Self::new(start.dir.clone(), show_hidden || hidden);
        tab.pinned = start.pinned;
        tab.columns.navigate_from(root, start.dir);
        if let Some(name) = start.reveal.first() {
            tab.columns.stack.last_mut().unwrap().want = Some(name.clone());
            tab.reveal = Some((tab.columns.navigation_id(), start.reveal));
        }
        if let Some(split) = start.split {
            let mut other = Pane {
                columns: ColumnsState::new(split.other_dir.clone(), show_hidden),
                history: History::new(split.other_dir.clone()),
                selection: Selection::default(),
                reveal: None,
                columns_opened: None,
                pane_view: None,
                pane_columns: None,
                pane_widths: std::collections::BTreeMap::new(),
            };
            other.columns.navigate_from(other_root, split.other_dir);
            let ratio = if split.ratio.is_finite() { split.ratio.clamp(0.25, 0.75) } else { 0.5 };
            tab.split = Some(Box::new(Split {
                other,
                left_active: !split.right_active,
                ratio,
            }));
        }
        tab
    }

    /// Resolves all requested names only in the final column's successful listing.
    pub(super) fn apply_reveal(&mut self, index: usize) {
        let Some((navigation, _)) = &self.reveal else { return };
        if *navigation != self.columns.navigation_id() {
            self.reveal = None;
            return;
        }
        if index + 1 != self.columns.stack.len() { return; }
        let column = &mut self.columns.stack[index];
        let Some(entries) = column.entries() else { return };
        let (_, names) = self.reveal.take().unwrap();
        let items = entries.iter().enumerate().filter_map(|(i, entry)| names.iter().any(|name| *name == *entry.name).then_some(i)).collect();
        column.selected = self.selection.set(&column.dir, items, column.selected);
        if let Some(entries) = column.entries() {
            self.selection.remember(entries, column.selected);
        }
    }

    pub(super) fn reload(&mut self, show_hidden: bool) {
        for columns in self.all_columns_mut() {
            columns.show_hidden = show_hidden;
            columns.reload_all();
        }
    }

    pub(super) fn pending_directory<'a>(&self, pending: Option<&'a PendingPath>) -> Option<&'a PendingPath> {
        pending.filter(|p| p.applies(p.id, self) && matches!(p.intent, PathIntent::Navigate))
    }

    pub(super) fn parent_target(&self, pending: Option<&PendingPath>) -> Option<PathBuf> {
        let focus = self.columns.focus_dir();
        self.pending_directory(pending)
            .map(|p| p.path.as_path()).unwrap_or(&focus).parent().map(PathBuf::from)
    }

    /// The focused column's cursor and listing.
    pub(super) fn focus(&self) -> (&Path, Option<usize>, Option<&Arc<Vec<Entry>>>) {
        let column = self.columns.stack.last();
        (
            self.columns.focus_path(),
            column.and_then(|c| c.selected),
            column.and_then(|c| c.entries()),
        )
    }

    /// The marked rows, with the set brought back to the cursor if something
    /// else moved it.
    pub(super) fn sync_selection(&mut self) {
        let dir = self.columns.focus_path();
        let cursor = self.columns.stack.last().and_then(|c| c.selected);
        self.selection.follow(dir, cursor);
    }

    /// Indices of every selected item in the focused folder.
    pub(super) fn marked(&self) -> Cow<'_, BTreeSet<usize>> {
        let (dir, cursor, _) = self.focus();
        if self.selection.holds(dir, cursor) {
            Cow::Borrowed(&self.selection.items)
        } else {
            Cow::Owned(cursor.into_iter().collect())
        }
    }

    pub(super) fn marked_entries(&self) -> Vec<&Entry> {
        let (_, _, entries) = self.focus();
        let Some(entries) = entries else { return Vec::new() };
        self.marked().iter().filter_map(|&i| entries.get(i)).collect()
    }

    /// Notes the selected paths after this frame's changes, so a new listing
    /// of the folder can find them again.
    pub(super) fn remember_selection(&mut self) {
        let column = self.columns.stack.last();
        let cursor = column.and_then(|c| c.selected);
        if let Some(entries) = column.and_then(|c| c.entries()) {
            self.selection.remember(entries, cursor);
        }
    }

    /// Moves the cursor as the selection asks.
    pub(super) fn set_cursor(&mut self, cursor: Option<usize>) {
        if let Some(column) = self.columns.stack.last_mut() {
            column.selected = cursor;
        }
    }
}

/// What was cut here and not pasted yet, drawn faded.
pub(super) struct PendingCut {
    pub paths: std::sync::Arc<std::collections::HashSet<PathBuf>>,
    /// Selection events counted when it was cut.
    pub events: u64,
    /// The clipboard showed it once: when it no longer does, something else
    /// was copied.
    pub seen: bool,
}

impl PendingCut {
    /// Whether the clipboard still holds it, `is_cut` being what the last of
    /// `events` selection events said. The first one after the cut may still
    /// be about what was there before.
    pub fn holds(&mut self, is_cut: bool, events: u64) -> bool {
        self.seen |= is_cut;
        is_cut || !(self.seen || events.wrapping_sub(self.events) > 1)
    }
}

#[derive(Default)]
pub(super) struct OpsState {
    /// Queued and running operations, in the order they run.
    pub(super) running: Vec<RunningOp>,
    pub(super) dialog: Option<ConflictDialogView>,
    /// The operation the dialog is about, and whether it verifies copies.
    pub(super) pending: Option<(OpRequest, bool)>,
    /// Operations that hit conflicts while the dialog was busy with another.
    pub(super) waiting: std::collections::VecDeque<(OpRequest, bool, Vec<qk_core::Conflict>)>,
}

/// One operation in the panel, from queued to finished.
pub(super) struct RunningOp {
    pub(super) handle: OpHandle,
    pub(super) view: ProgressView,
    /// Copies are checked with BLAKE3: the panel shows a row for it.
    pub(super) verifying: bool,
    /// A quick action: the panel names the file in its batch ("5 de 12 · capa.png").
    pub(super) action: bool,
    /// Asked to stop; hidden while the worker winds it down.
    pub(super) cancelled: bool,
    /// Bytes of the items already done, and the current item's.
    pub(super) bytes_before: u64,
    pub(super) item: usize,
    pub(super) item_bytes: (u64, u64),
}

impl RunningOp {
    pub(super) fn new(handle: OpHandle, request: &OpRequest, verify: bool) -> Self {
        Self {
            handle,
            view: progress_view(request),
            verifying: verify && matches!(request, OpRequest::Copy { .. } | OpRequest::Move { .. } | OpRequest::Duplicate { .. }),
            action: matches!(request, OpRequest::Action { .. }),
            cancelled: false,
            bytes_before: 0,
            item: 0,
            item_bytes: (0, 0),
        }
    }

    pub(super) fn progress(&mut self, progress: &qk_core::OpProgress) {
        if progress.item != self.item {
            self.bytes_before += self.item_bytes.1;
            self.item = progress.item;
        }
        self.item_bytes = (progress.bytes_done, progress.bytes_total);
        let within =
            if progress.bytes_total == 0 { 0.0 } else { progress.bytes_done as f32 / progress.bytes_total as f32 };
        self.view.fraction = if progress.items == 0 {
            0.0
        } else {
            ((progress.item as f32 + within) / progress.items as f32).clamp(0.0, 1.0)
        };
        let name = progress
            .current
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| progress.current.display().to_string());
        // A big file reads as bytes and speed; small ones by name.
        let elapsed = self.view.started.elapsed().as_secs_f64();
        self.view.current = if self.action {
            if progress.items > 1 { trf!("{} of {} · {name}", "{} de {} · {name}", progress.item + 1, progress.items) } else { name }
        } else if progress.bytes_total >= 1_000_000 && elapsed > 0.5 {
            let rate = (self.bytes_before + progress.bytes_done) as f64 / elapsed;
            trf!(
                "{} of {} · {}/s", "{} de {} · {}/s",
                qk_core::format_size(progress.bytes_done),
                qk_core::format_size(progress.bytes_total),
                qk_core::format_size(rate as u64)
            )
        } else {
            name
        };
    }

    /// The panel's rows for this operation: itself, and its check after it.
    pub(super) fn rows(&self) -> impl Iterator<Item = (ProgressView, OpRow)> + '_ {
        let verify = self.verifying.then(|| {
            let mut view = ProgressView::new(
                tr!("Verifying the copy with BLAKE3", "Verificando cópia com BLAKE3").into(),
                tr!("Verifying", "Verificando").into(),
                qk_ui::icons::Icon::Check,
            );
            view.current = tr!("After the copy", "Depois da cópia").into();
            (view, OpRow::Verify(self.handle.id))
        });
        std::iter::once((self.view.clone(), OpRow::Op(self.handle.id))).chain(verify).filter(|_| !self.cancelled)
    }
}

/// What a row of the operations panel stands for.
#[derive(Clone, Copy)]
pub(super) enum OpRow {
    Op(u64),
    /// The BLAKE3 check of an operation's copies; closing it skips the check.
    Verify(u64),
}

pub(super) enum DiskDialog {
    Format(qk_ui::disk_dialogs::FormatDialog),
    Unlock(qk_ui::disk_dialogs::UnlockDialog),
    Write(qk_ui::disk_dialogs::WriteDialog),
    /// `cancel` reaches the worker running this very check.
    Checking { device: PathBuf, name: String, progress: Option<f32>, cancel: Arc<AtomicBool> },
}

/// "2 items moved to Trash": said once an operation is done.
#[derive(Clone)]
pub(super) struct Toast {
    pub(super) icon: Option<qk_ui::icons::Icon>,
    pub(super) text: String,
    pub(super) undo: bool,
    pub(super) at: Instant,
}

pub(super) enum HashState {
    Computing,
    Done { blake3: String, sha256: String },
    Failed(String),
}

/// The "is not mounted" place: which disk, over which tab and folder (any
/// move away leaves it).
pub(super) struct UnmountedPlace {
    pub(super) device: PathBuf,
    pub(super) tab: usize,
    pub(super) over: PathBuf,
}

/// "Extract pages…", while the pages are asked for ("1-3, 7").
pub(super) struct PagesDialog {
    pub(super) pdf: PathBuf,
    pub(super) text: String,
    pub(super) fresh: bool,
}

/// "Compress as…" dialog state; wipes password bytes on drop.
/// A file on its way to a phone. Dropping it ends the offer.
pub(super) struct PhoneDialog {
    pub(super) id: u64,
    /// `None` until the service has it ready, and nothing shows before that.
    pub(super) offer: Option<Box<(qk_core::phone::Offer, Entry)>>,
    pub(super) sent: bool,
}

pub(super) struct CompressDialog {
    pub(super) sources: Vec<PathBuf>,
    pub(super) dest_dir: PathBuf,
    pub(super) name: String,
    pub(super) format: qk_core::ops::ArchiveFormat,
    pub(super) level: u8,
    pub(super) password: String,
    pub(super) fresh: bool,
}

impl Drop for CompressDialog {
    fn drop(&mut self) {
        // SAFETY: zero owned UTF-8 buffer before release.
        unsafe {
            for b in self.password.as_bytes_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Masked password prompt when extracting an encrypted archive.
pub(super) struct ArchivePasswordDialog {
    pub(super) archive: PathBuf,
    pub(super) dest_dir: PathBuf,
    pub(super) selected: Option<Vec<PathBuf>>,
    pub(super) password: String,
    pub(super) error: Option<String>,
    pub(super) fresh: bool,
}

impl Drop for ArchivePasswordDialog {
    fn drop(&mut self) {
        // SAFETY: zero owned UTF-8 buffer before release.
        unsafe {
            for b in self.password.as_bytes_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// New folder with the selection, while its name is asked for.
pub(super) struct GroupDialog {
    pub(super) parent: PathBuf,
    pub(super) sources: Vec<PathBuf>,
    pub(super) text: String,
    pub(super) fresh: bool,
}

#[derive(Clone, Copy)]
pub(super) enum PathIntent { Navigate, Open, Terminal }

pub(super) struct PendingPath {
    pub(super) id: u64,
    pub(super) tab: u64,
    pub(super) path: PathBuf,
    pub(super) intent: PathIntent,
    pub(super) navigation_id: u64,
}

impl PendingPath {
    pub(super) fn take_response(pending: &mut Option<Self>, id: u64, tab: &Tab) -> Option<Self> {
        // A listing reload never replaces the user's request. The service's
        // monotonic path-check ID and navigation counter reject older actions.
        if pending.as_ref()?.id != id { return None; }
        let response = pending.take()?;
        response.applies(id, tab).then_some(response)
    }

    pub(super) fn applies(&self, id: u64, tab: &Tab) -> bool {
        self.id == id && self.tab == tab.id && self.navigation_id == tab.columns.navigation_id()
    }
}

pub(super) struct NetworkDialog {
    pub(super) id: Option<u64>,
    pub(super) prompt: u64,
    pub(super) field: qk_ui::network_prompt::NetworkPrompt,
}

