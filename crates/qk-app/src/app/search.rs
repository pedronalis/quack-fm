use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self};
use std::time::{Duration, Instant};


use qk_core::{
    Config, Entry,
    OpRequest, UndoAction,
};
use qk_ui::{
    IndexState, ViewMode,
};

use crate::selection::Selection;
use crate::service::SearchQuery;

use super::QuackApp;
use super::state::*;
use super::navigation::*;

impl QuackApp {
    pub(super) fn update_search(&mut self, ctx: &egui::Context) {
        if self.w.recent_home.as_ref().is_some_and(|(tab, dir)| *tab != self.w.active || dir != self.focus_path()) {
            self.clear_results();
        }
        if self.w.recent_home.is_some() {
            if self.w.chrome.search.trim().is_empty() { return; }
            let text = self.w.chrome.search.clone();
            self.clear_results();
            self.w.chrome.search = text;
        }
        if self.w.tag_filter.is_some() && (self.w.tag_home.0 != self.w.active || self.w.tag_home.1 != self.focus_path()) {
            self.leave_tag_filter();
        }
        if self.w.chrome.search != self.w.search_input_seen {
            let was_empty = self.w.search_input_seen.trim().is_empty();
            self.w.search_input_seen = self.w.chrome.search.clone();
            self.w.search_changed_at = Instant::now();
            self.w.search_now = std::time::SystemTime::now();
            if !self.w.chrome.search.trim().is_empty() && was_empty && !self.focus_indexed() && self.w.tag_filter.is_none() {
                self.w.search_here = true;
            }
        }

        let Some(query) = self.results_query() else {
            self.w.search_hits.clear();
            self.w.search_query_done = None;
            self.w.search_selected = None;
            self.searcher.stop_walk();
            self.stop_content();
            return;
        };
        if Some(&query) == self.w.search_query_done.as_ref() {
            return;
        }
        let elapsed = self.w.search_changed_at.elapsed();
        let debounce = Duration::from_millis(150);
        if elapsed < debounce {
            ctx.request_repaint_after(debounce.saturating_sub(elapsed));
            return;
        }

        match &query {
            SearchQuery::Content(content) => {
                self.searcher.stop_walk();
                self.w.content.search(content.clone());
                self.w.content_live = true;
                self.w.search_running = true;
            }
            other => {
                self.stop_content();
                self.w.search_running = matches!(other, SearchQuery::Name { walk_disk: true, .. });
                self.searcher.search(other.clone());
            }
        }
        self.w.search_query_done = Some(query);
    }

    /// Results come from inside the files: a typed search in Content (a tag
    /// listing stays a listing).
    pub(super) fn content_mode(&self) -> bool {
        self.w.search_content && !self.w.chrome.search.trim().is_empty()
    }

    /// Two panes side by side (F3), or back to one.
    pub(super) fn toggle_split(&mut self) {
        self.w.rename = None;
        let hidden = self.config.show_hidden;
        let tab = &mut self.w.tabs[self.w.active];
        let opening = tab.split.is_none();
        if opening {
            tab.pane_view = Some(match self.w.chrome.view {
                ViewMode::Columns => ViewMode::List,
                other => other,
            });
            tab.pane_columns = Some(self.config.list_columns.clone());
            tab.pane_widths = self.config.list_widths.clone();
        }
        tab.toggle_split(hidden);
        self.save_session();
    }

    /// Compare panes: the left pane's folder against the right one's.
    pub(super) fn open_compare(&mut self, ctx: &egui::Context) {
        let tab = &mut self.w.tabs[self.w.active];
        let Some(left_active) = tab.split.as_ref().map(|s| s.left_active) else { return };
        let mine = tab.columns.focus_dir();
        let Some(other) = tab.with_other(|t| t.columns.focus_dir()) else { return };
        let (left, right) = if left_active { (mine, other) } else { (other, mine) };
        // A folder copied into itself would nest without end.
        if left.starts_with(&right) || right.starts_with(&left) {
            self.notify(tr!("One folder is inside the other", "Uma pasta está dentro da outra"));
            return;
        }
        self.w.compare = Some(CompareState::start(tab.id, left, right, false, ctx));
        self.w.dupes = None;
    }

    /// Runs one of Custom actions on the selected items it is offered for,
    /// in a thread of its own; the status bar says when it ends.
    pub(super) fn run_action(&mut self, index: usize, path: Option<PathBuf>) {
        let Some(action) = self.config.actions.get(index).cloned() else { return };
        // The kind of each target, from the listing on screen (no disk read here).
        let listed: HashMap<PathBuf, bool> = self.w.tabs[self.w.active]
            .columns
            .stack
            .iter()
            .filter_map(|c| c.entries())
            .flat_map(|entries| entries.iter())
            .map(|e| (e.path.clone(), e.is_dir()))
            .collect();
        let targets = match &path {
            Some(path) => self.targets(Some(path)),
            None => self.selected_paths(),
        };
        let files: Vec<PathBuf> = targets
            .into_iter()
            .filter(|p| listed.get(p).is_some_and(|&dir| qk_ui::menu::offered(action.kinds, p, dir)))
            .collect();
        let runs = match qk_core::exec::expand(&action.command, &files) {
            Ok(runs) if !runs.is_empty() => runs,
            Ok(_) => return,
            Err(error) => return self.notify(format!("{}: {error}", action.name)),
        };
        let dir = self.focus_dir();
        self.notify(format!("{}…", action.name));
        self.service.custom_action(action.name, runs, dir);
    }

    /// Find duplicates under `root` (a folder in the menu, or the open one).
    pub(super) fn open_dupes(&mut self, root: Option<PathBuf>, ctx: &egui::Context) {
        let over = self.focus_dir();
        let root = root.unwrap_or_else(|| over.clone());
        self.w.compare = None;
        self.w.dupes = Some(DupesState::start(self.w.tabs[self.w.active].id, over, root, ctx));
    }

    /// The search's answer, and a new one once files went to the trash or
    /// came back; it closes when its tab, its folder or the front changes.
    pub(super) fn update_dupes(&mut self, ctx: &egui::Context) {
        let (id, over) = (self.w.tabs[self.w.active].id, self.focus_dir());
        let elsewhere = self.in_results() || self.in_recent() || self.settings_open();
        if self.w.dupes.as_ref().is_some_and(|d| d.tab != id || d.over != over || elsewhere) {
            self.w.dupes = None;
        }
        let Some(dupes) = self.w.dupes.as_mut() else { return };
        if let Ok(groups) = dupes.answer.try_recv() {
            // A file already on screen keeps its mark; a new one is marked
            // unless it is the oldest.
            let known: HashSet<&PathBuf> = dupes.groups.iter().flatten().flat_map(|g| g.files.iter().map(|f| &f.0)).collect();
            let mut marked = HashSet::new();
            for group in &groups {
                for (index, (path, _)) in group.files.iter().enumerate() {
                    if if known.contains(path) { dupes.marked.contains(path) } else { index > 0 } {
                        marked.insert(path.clone());
                    }
                }
                // One copy always stays.
                if group.files.iter().all(|f| marked.contains(&f.0)) {
                    marked.remove(&group.files[0].0);
                }
            }
            dupes.marked = marked;
            dupes.groups = Some(groups);
        }
        if dupes.again && self.ops.running.is_empty() && self.ops.dialog.is_none() {
            dupes.search(ctx);
        }
    }

    /// The marked copies go to the trash (Ctrl+Z brings them back); the list
    /// drops them at once, and searches again only if the trash fails.
    pub(super) fn dupes_trash(&mut self) {
        let Some(dupes) = self.w.dupes.as_mut() else { return };
        let paths: Vec<PathBuf> = std::mem::take(&mut dupes.marked).into_iter().collect();
        if paths.is_empty() {
            return;
        }
        // A search already running read the files before they went: drop it.
        dupes.cancel.store(true, Ordering::Relaxed);
        dupes.answer = std::sync::mpsc::channel().1;
        if let Some(groups) = dupes.groups.as_mut() {
            let gone: HashSet<&PathBuf> = paths.iter().collect();
            for group in groups.iter_mut() {
                group.files.retain(|f| !gone.contains(&f.0));
            }
            groups.retain(|g| g.files.len() > 1);
        }
        self.start_op(OpRequest::Trash { paths }, false);
    }

    /// The comparison's answer, and a new one once its copies are done; it
    /// closes when its tab loses the second pane or the front.
    pub(super) fn update_compare(&mut self, ctx: &egui::Context) {
        // It answers for these two folders only: another tab, one pane, a
        // pane gone elsewhere or a search on screen close it.
        let tab = &mut self.w.tabs[self.w.active];
        let dirs = tab.split.as_ref().map(|s| s.left_active).and_then(|left_active| {
            let mine = tab.columns.focus_dir();
            let other = tab.with_other(|t| t.columns.focus_dir())?;
            Some(if left_active { (mine, other) } else { (other, mine) })
        });
        let (id, searching) = (tab.id, self.in_results());
        if self.w.compare.as_ref().is_some_and(|c| c.tab != id || searching || dirs.as_ref() != Some(&(c.left.clone(), c.right.clone()))) {
            self.w.compare = None;
        }
        let Some(compare) = self.w.compare.as_mut() else { return };
        if let Ok(rows) = compare.answer.try_recv() {
            compare.rows = Some(rows);
        }
        if compare.again && self.ops.running.is_empty() && self.ops.dialog.is_none() {
            let (tab, left, right, all) = (compare.tab, compare.left.clone(), compare.right.clone(), compare.all);
            self.w.compare = Some(CompareState::start(tab, left, right, all, ctx));
        }
    }

    /// Copies what is newer on one side to the other: the older copies there
    /// go to the trash first, then the copies, one operation per destination
    /// folder (each its own Ctrl+Z; the trash one restores the old copies).
    pub(super) fn compare_copy(&mut self, to_right: bool) {
        let Some(compare) = self.w.compare.as_mut() else { return };
        let Some(rows) = compare.rows.as_deref() else { return };
        let (trash, groups) = qk_core::compare::copy_plan(rows, &compare.left, &compare.right, to_right);
        compare.again = true;
        compare.rows = None;
        if !trash.is_empty() {
            self.start_op(OpRequest::Trash { paths: trash }, false);
        }
        for (dest_dir, sources) in groups {
            self.start_op(OpRequest::Copy { sources, dest_dir }, false);
        }
    }

    /// The other pane becomes the active one (Tab, or a click in it).
    pub(super) fn switch_pane(&mut self) {
        if self.w.tabs[self.w.active].split.is_some() {
            self.w.rename = None;
            self.w.tabs[self.w.active].swap_panes();
            self.sync_sidebar_selection();
        }
    }

    /// Ends a search inside files: its `rg` is killed.
    pub(super) fn stop_content(&mut self) {
        if self.w.content_live {
            self.w.content.stop();
            self.w.content_live = false;
        }
        self.w.search_running = false;
    }

    /// The folder in focus lies under a folder the index covers, so a search
    /// can be kept to it.
    pub(super) fn focus_indexed(&self) -> bool {
        let focus = self.focus_path();
        self.config.index_roots.iter().any(|root| focus.starts_with(root))
    }

    /// The name typed (two letters or more, or structured filters), optionally combined with the active tag.
    pub(super) fn results_query(&self) -> Option<SearchQuery> {
        let raw = self.w.chrome.search.trim();
        let active_tag_bit = self
            .w
            .tag_filter
            .as_ref()
            .and_then(|id| self.config.tags.iter().find(|t| t.id == *id))
            .map(|t| t.bit);
        if !raw.is_empty() {
            let parsed = qk_core::search_query::parse(raw, self.w.search_now);
            let mut filter = self.w.search_filter;
            if filter.kind.is_none() {
                use qk_core::search_query::QueryKind;
                use qk_index::KindFilter;
                filter.kind = parsed.kind.and_then(|k| match k {
                    QueryKind::Folders => Some(KindFilter::Folders),
                    QueryKind::Images => Some(KindFilter::Images),
                    QueryKind::Videos => Some(KindFilter::Videos),
                    QueryKind::Audio => Some(KindFilter::Audio),
                    QueryKind::Documents => Some(KindFilter::Documents),
                    QueryKind::Archives => Some(KindFilter::Archives),
                    QueryKind::Code | QueryKind::Pdf => None,
                });
            }
            if filter.since.is_none() {
                filter.since = parsed.since;
            }
            if filter.size.is_none() {
                filter.size = parsed.size.map(|s| (s.min.unwrap_or(0), s.max.unwrap_or(u64::MAX)));
            }
            filter.tag_bit = active_tag_bit.or_else(|| {
                parsed.tags.first().and_then(|want| {
                    self.config
                        .tags
                        .iter()
                        .find(|t| t.name.to_lowercase() == *want)
                        .map(|t| t.bit)
                })
            });
            let tag_id = filter.tag_bit.and_then(|bit| {
                self.config.tags.iter().find(|t| t.bit == bit).map(|t| t.id.clone())
            });
            let under = self.w.search_here.then(|| self.focus_dir());
            if !parsed.has_filters() && parsed.text.chars().count() < 2 {
                return None;
            }
            let walk_disk = under.is_some() && !self.focus_indexed();
            return Some(match self.w.search_content {
                true => {
                    let needle = if parsed.text.is_empty() { raw } else { parsed.text.as_str() };
                    SearchQuery::Content(crate::content::ContentQuery {
                        text: needle.to_string(),
                        roots: under.map_or_else(|| self.config.index_roots.clone(), |dir| vec![dir]),
                        filter,
                        tag_id,
                        exclude: self.config.index_exclude.clone(),
                        regex: self.w.search_regex,
                        case_sensitive: self.w.search_case,
                        max_matches: Some(3),
                    })
                }
                false => SearchQuery::Name {
                    text: parsed.text.clone(),
                    under,
                    filter,
                    tag_id,
                    parsed: parsed.has_filters().then_some(parsed),
                    walk_disk,
                    exclude: self.config.index_exclude.clone(),
                },
            });
        }
        active_tag_bit.map(SearchQuery::Tag)
    }

    /// Whether the content shows results (a search or a tag) instead of a folder.
    pub(super) fn in_results(&self) -> bool {
        // Settings hides the results as it hides the folder.
        !self.settings_open() && (!self.w.chrome.search.trim().is_empty() || self.w.tag_filter.is_some() || self.w.recent_home.is_some())
    }

    /// Recents, scoped to the current tab and folder: shown in the folder
    /// views, but nothing is renamed, pasted or dropped into it.
    pub(super) fn show_recent(&mut self) {
        self.w.pending_path = None;
        self.leave_tag_filter();
        self.clear_results();
        self.w.recent_home = Some((self.w.active, self.focus_dir()));
        self.w.sidebar.recent = true;
        self.refresh_recent();
    }

    /// Whether the content shows Recents.
    pub(super) fn in_recent(&self) -> bool {
        self.w.recent_home.is_some() && !self.settings_open()
    }

    pub(super) fn refresh_recent(&mut self) {
        // The hide's own answer is read after its write; a list read now might not be.
        if self.recent_hiding.is_some() {
            self.recent_stale = true;
            return;
        }
        self.recent_request = self.recent_request.wrapping_add(1);
        self.service.recent(self.recent_request, self.recent_file.clone(), self.recent_hidden.clone());
    }

    /// "Hide from Recents": gone at once; the list read after the write
    /// confirms it. One write at a time, so none is lost.
    pub(super) fn hide_recent(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let kept = self.w.recent_entries.iter().filter(|e| !paths.contains(&e.path)).cloned().collect();
        self.take_recent(kept);
        if self.recent_hiding.is_some() {
            self.recent_hide_queue.extend(paths);
        } else {
            self.send_hide(paths);
        }
    }

    pub(super) fn send_hide(&mut self, paths: Vec<PathBuf>) {
        self.recent_request = self.recent_request.wrapping_add(1);
        self.recent_hiding = Some(self.recent_request);
        self.service.hide_recent(self.recent_request, self.recent_file.clone(), self.recent_hidden.clone(), paths);
    }

    /// A new list for Recents. The marked items and the cursor follow their
    /// files; a cursor whose file left stays at its place.
    pub(super) fn take_recent(&mut self, entries: Vec<Entry>) {
        let old = std::mem::replace(&mut self.w.recent_entries, entries);
        let path = |index: usize| old.get(index).map(|e| e.path.clone());
        let marked: Vec<PathBuf> = self.recent_marked().iter().filter_map(|&i| path(i)).collect();
        let anchor = self.w.recent_sel.anchor.filter(|_| self.w.recent_sel.is_multiple()).and_then(path);
        let cursor = self.w.recent_cursor.and_then(path);
        let entries = &self.w.recent_entries;
        let find = |path: &PathBuf| entries.iter().position(|e| e.path == *path);
        let mut items: BTreeSet<usize> = marked.iter().filter_map(find).collect();
        let cursor = cursor.as_ref().and_then(find).or_else(|| items.first().copied()).or_else(|| {
            self.w.recent_cursor.filter(|_| !entries.is_empty()).map(|i| i.min(entries.len() - 1))
        });
        items.extend(cursor);
        let anchor = anchor.as_ref().and_then(find);
        self.w.recent_cursor = self.w.recent_sel.set(&self.recent_file, items, cursor);
        if anchor.is_some() {
            self.w.recent_sel.anchor = anchor;
        }
    }

    /// The item under Recents' cursor.
    pub(super) fn recent_entry(&self) -> Option<&Entry> {
        self.w.recent_cursor.and_then(|i| self.w.recent_entries.get(i))
    }

    /// Recents' selected items, by index, with the set brought back to the
    /// cursor if something else moved it.
    pub(super) fn recent_marked(&self) -> Cow<'_, BTreeSet<usize>> {
        marked_in(&self.w.recent_sel, &self.recent_file, self.w.recent_cursor)
    }

    pub(super) fn recent_marked_entries(&self) -> Vec<&Entry> {
        self.recent_marked().iter().filter_map(|&i| self.w.recent_entries.get(i)).collect()
    }

    pub(super) fn click_recent(&mut self, index: usize, modifiers: egui::Modifiers) {
        self.w.recent_sel.follow(&self.recent_file, self.w.recent_cursor);
        self.w.recent_cursor = click(&mut self.w.recent_sel, &self.recent_file, index, self.w.recent_cursor, modifiers);
    }

    /// Moves Recents' cursor; from none it lands on the first item. False at
    /// either end.
    pub(super) fn step_recent(&mut self, delta: i64) -> bool {
        let Some(last) = self.w.recent_entries.len().checked_sub(1) else { return false };
        let next = self.w.recent_cursor.map_or(0, |at| (at as i64 + delta).clamp(0, last as i64) as usize);
        if self.w.recent_cursor == Some(next) {
            return false;
        }
        self.w.recent_cursor = Some(next);
        true
    }

    /// Selects what a quick action made, once the open folder lists it.
    pub(super) fn reveal_results(&mut self, undo: &[UndoAction]) {
        let focus = self.focus_dir();
        let names: Vec<std::ffi::OsString> = undo
            .iter()
            .filter_map(|done| match done {
                UndoAction::TrashCreated(path) if path.parent() == Some(focus.as_path()) => path.file_name(),
                _ => None,
            })
            .map(|name| name.to_os_string())
            .collect();
        if names.is_empty() || self.in_recent() {
            return;
        }
        let tab = &mut self.w.tabs[self.w.active];
        if let Some(column) = tab.columns.stack.last_mut() {
            column.want = names.first().cloned();
        }
        tab.reveal = Some((tab.columns.navigation_id(), names));
    }

    /// The item's folder in this tab, with the item selected once it is listed.
    pub(super) fn reveal_here(&mut self, path: PathBuf) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return };
        let (dir, name) = (dir.to_path_buf(), name.to_os_string());
        self.clear_results();
        self.leave_tag_filter();
        self.w.pane_folder = false;
        self.w.unmounted = None;
        self.open_columns(dir.clone());
        let tab = &mut self.w.tabs[self.w.active];
        tab.history.push(dir);
        // A hidden file shows in this tab, as when it is revealed from outside.
        if name.as_encoded_bytes().starts_with(b".") {
            tab.columns.show_hidden = true;
        }
        if let Some(column) = tab.columns.stack.last_mut() {
            column.want = Some(name.clone());
        }
        tab.reveal = Some((tab.columns.navigation_id(), vec![name]));
    }

    /// A file opens in its app and Recents stays; a folder is opened in place of it.
    pub(super) fn open_recent(&mut self, index: usize, ctx: &egui::Context) {
        let Some(entry) = self.w.recent_entries.get(index).cloned() else { return };
        if entry.is_dir() {
            self.clear_results();
            self.navigate_to(entry.path, ctx);
        } else {
            self.open_with_default(&entry.path);
        }
    }

    /// Lists the tag files from the index, scoped to the current tab and folder.
    pub(super) fn show_tag(&mut self, id: String) {
        self.w.pending_path = None;
        self.clear_results();
        self.w.search_changed_at = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
        self.w.tag_filter = Some(id.clone());
        self.w.tag_home = (self.w.active, self.focus_dir());
        self.w.sidebar.tag = Some(id);
    }

    /// Every place that draws or indexes tags takes the new list: the widgets,
    /// the running indexer (no restart), and a listing of a tag now gone.
    pub(super) fn tags_changed(&mut self, ctx: &egui::Context) {
        qk_ui::tag_set::set(ctx, &self.config.tags);
        if let Some(indexer) = &self.indexer {
            indexer.set_tag_bits(std::sync::Arc::new(qk_core::tags::bits(&self.config.tags)));
        }
        if self.tag_name().is_none() {
            self.leave_tag_filter();
        }
    }

    /// The name of the tag being listed, while it is still defined.
    pub(super) fn tag_name(&self) -> Option<String> {
        let id = self.w.tag_filter.as_ref()?;
        self.config.tags.iter().find(|tag| tag.id == *id).map(|tag| tag.name.clone())
    }

    pub(super) fn leave_tag_filter(&mut self) {
        if self.w.tag_filter.take().is_some() {
            self.w.sidebar.tag = None;
            self.clear_results();
        }
    }

    /// Drops the search text and whatever results are shown.
    pub(super) fn clear_results(&mut self) {
        self.w.recent_home = None;
        self.w.sidebar.recent = false;
        self.w.recent_entries.clear();
        self.w.recent_cursor = None;
        self.w.recent_sel = Selection::default();
        self.w.chrome.search.clear();
        self.w.search_input_seen.clear();
        self.w.search_hits.clear();
        self.w.search_ranked.clear();
        self.w.search_query_done = None;
        self.w.search_answered = None;
        self.w.search_selected = None;
        self.w.search_selected_set.clear();
        self.w.search_anchor = None;
        self.w.search_missing_rg = false;
        self.w.search_capped = false;
        self.w.search_snippets.clear();
        self.w.search_here = false;
        self.searcher.stop_walk();
        self.stop_content();
    }

    /// The file selected among the results.
    pub(super) fn selected_hit_path(&self) -> Option<PathBuf> {
        self.w.search_selected.and_then(|i| self.w.search_hits.get(i)).map(|h| h.path.clone())
    }

    /// Relevance as the index ranked it, or newest first; the selection
    /// follows its file.
    pub(super) fn order_search_hits(&mut self) {
        let selected = self.w.search_selected.and_then(|i| self.w.search_hits.get(i)).map(|h| h.path.clone());
        let selected_paths: std::collections::HashSet<PathBuf> = self
            .w
            .search_selected_set
            .iter()
            .filter_map(|&i| self.w.search_hits.get(i))
            .map(|h| h.path.clone())
            .collect();
        self.w.search_hits = self.w.search_ranked.clone();
        if self.w.search_by_date {
            self.w.search_hits.sort_by_key(|h| std::cmp::Reverse(h.mtime));
        } else if self.content_mode() {
            // rg finds in no useful order, and its batches would reshuffle it.
            self.w.search_hits.sort_by(|a, b| qk_core::natural_cmp(&a.name, &b.name));
        }
        if let Some(path) = selected {
            self.w.search_selected = self.w.search_hits.iter().position(|h| h.path == path).or(Some(0));
        }
        self.w.search_selected_set = self
            .w
            .search_hits
            .iter()
            .enumerate()
            .filter(|(_, h)| selected_paths.contains(&h.path))
            .map(|(i, _)| i)
            .collect();
    }

    pub(super) fn open_search_hit(&mut self, index: usize, ctx: &egui::Context) {
        let Some(hit) = self.w.search_hits.get(index).cloned() else { return };
        self.clear_results();
        self.leave_tag_filter();

        if hit.kind.is_dir() {
            self.navigate_to(hit.path, ctx);
        } else {
            let parent = hit.path.parent().map(PathBuf::from).unwrap_or_else(|| hit.path.clone());
            self.navigate_to(parent, ctx);
            self.open_with_default(&hit.path);
        }
    }

    pub(super) fn start_indexer(
        path: &Path,
        config: &Config,
        previous: Option<qk_index::IndexerHandle>,
        events: mpsc::Sender<qk_index::IndexEvent>,
        ctx: &egui::Context,
        rebuild: bool,
    ) -> qk_index::IndexerHandle {
        let repaint = ctx.clone();
        let options = qk_index::IndexerOptions {
            roots: config.index_roots.clone(),
            hidden: config.index_hidden,
            tag_bits: std::sync::Arc::new(qk_core::tags::bits(&config.tags)),
            exclude: config.index_exclude.clone(),
        };
        if rebuild {
            qk_index::spawn_rebuild(path.to_path_buf(), options, previous, events, move || repaint.request_repaint())
        } else {
            qk_index::spawn_indexer(path.to_path_buf(), options, previous, events, move || repaint.request_repaint())
        }
    }

    /// Restarts the worker off the UI thread; only the explicit button discards
    /// the saved index. Configuration changes reconcile their affected roots.
    pub(super) fn restart_index(&mut self, ctx: &egui::Context, rebuild: bool) {
        if self.picker.is_some() {
            return;
        }
        let previous = self.indexer.take();
        let handle =
            Self::start_indexer(&self.index_path, &self.config, previous, self.index_tx.clone(), ctx, rebuild);
        *handle.watched_size_roots.lock().unwrap_or_else(|e| e.into_inner()) = self.sizes_asked.clone();
        self.indexer = Some(handle);
        if rebuild {
            self.index_state = IndexState::Building { scanned: 0 };
        }
        self.root_counts.clear();
        self.counts_stale = true;
        self.tag_counts_stale = true;
    }

    /// `dir` was checked to be a folder by the suggestion worker.
    pub(super) fn add_index_root(&mut self, dir: PathBuf, ctx: &egui::Context) {
        // One spelling per folder: "~/Fotos/.." is home, and "Fotos" is no place.
        let Some(dir) = lexical_absolute(&dir) else {
            self.notify(trf!("Can't index {}", "Não é possível indexar {}", dir.display()));
            return;
        };
        // Already covered, by itself or by a folder above it.
        if self.config.index_roots.iter().any(|root| dir.starts_with(root)) {
            self.notify(tr!("This folder is already in the index", "Essa pasta já está no índice"));
            return;
        }
        let mut config = self.config.clone();
        // Folders inside the new one are covered by it now.
        config.index_roots.retain(|root| !root.starts_with(&dir));
        config.index_roots.push(dir);
        self.apply_config(config, ctx);
    }

    pub(super) fn add_index_exclude(&mut self, value: String, ctx: &egui::Context) {
        let rule = {
            let trimmed = value.trim().trim_end_matches('/');
            if trimmed.starts_with('/') {
                qk_ui::preview::home_relative(Path::new(trimmed))
            } else {
                trimmed.to_string()
            }
        };
        if rule.is_empty() {
            return;
        }
        if self.config.index_exclude.contains(&rule) {
            self.notify(tr!("This rule is already on the list", "Essa regra já está na lista"));
            return;
        }
        let mut config = self.config.clone();
        config.index_exclude.push(rule);
        self.apply_config(config, ctx);
    }

}

/// A search hit as an entry, for the pane and the status bar.
pub(super) fn hit_entry(hit: &qk_index::IndexHit) -> Entry {
    let mut entry = Entry::new(hit.path.file_name().unwrap_or_default().to_os_string(), hit.path.clone(), hit.kind);
    if hit.kind != qk_core::EntryKind::Dir {
        entry.size = Some(hit.size);
    }
    entry.mtime = hit.mtime;
    entry
}

