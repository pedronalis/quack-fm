//! Background global/index/tag search worker.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// What the searcher looks for: a name, or every file with a tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchQuery {
    /// A name, everywhere or only below a folder (`walk_disk` searches an
    /// unindexed folder on demand).
    Name {
        text: String,
        under: Option<PathBuf>,
        filter: qk_index::SearchFilter,
        tag_id: Option<String>,
        parsed: Option<qk_core::search_query::ParsedQuery>,
        walk_disk: bool,
        exclude: Vec<String>,
    },
    /// Text inside files: answered by `content::ContentSearcher`, not here.
    Content(crate::content::ContentQuery),
    /// Every file with the tag on this index bit.
    Tag(u8),
}

/// What the index is asked about tags, off the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TagQuery {
    /// How many files carry each bit.
    Counts,
    /// Every file with the bit, unlimited: a deleted tag comes off them all.
    Paths(u8),
}

pub enum TagAnswer {
    /// Files per bit, and the files with any tag.
    Counts(Vec<(u8, i64)>, i64),
    Paths(u8, Vec<PathBuf>),
}

/// One answered search.
pub struct SearchDone {
    pub query: SearchQuery,
    pub hits: Vec<qk_index::IndexHit>,
    pub elapsed_ms: u64,
}

/// Name search over the global index (or on-demand disk walk for unindexed
/// folders), off the UI thread. Only the latest query of a burst is answered.
pub struct Searcher {
    tx: Sender<SearchQuery>,
    walk_tx: Sender<(u64, SearchQuery)>,
    walk_gen: Arc<std::sync::atomic::AtomicU64>,
    rx: Receiver<SearchDone>,
    count_tx: Sender<Vec<PathBuf>>,
    count_rx: Receiver<Vec<(PathBuf, i64)>>,
    tag_tx: Sender<TagQuery>,
    tag_rx: Receiver<TagAnswer>,
}

impl Searcher {
    pub fn new(ctx: egui::Context, index_path: PathBuf) -> Self {
        let (tx, queries) = mpsc::channel::<SearchQuery>();
        let (walk_tx, walk_queries) = mpsc::channel::<(u64, SearchQuery)>();
        let walk_gen = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (done_tx, rx) = mpsc::channel::<SearchDone>();
        let walk_done_tx = done_tx.clone();
        let walk_ctx = ctx.clone();
        let walk_gen_worker = Arc::clone(&walk_gen);
        let count_ctx = ctx.clone();
        let count_path = index_path.clone();
        let tag_ctx = ctx.clone();
        let tag_path = index_path.clone();
        thread::spawn(move || {
            // Opened on the first query, and again if that failed.
            let mut reader: Option<qk_index::IndexReader> = None;
            while let Ok(mut query) = queries.recv() {
                while let Ok(next) = queries.try_recv() {
                    query = next;
                }
                if reader.is_none() {
                    reader = qk_index::IndexReader::open(&index_path).ok();
                }
                let started = std::time::Instant::now();
                let hits = match (&query, reader.as_ref()) {
                    (SearchQuery::Name { text, under, filter, parsed, walk_disk: false, .. }, Some(reader)) => {
                        let limit = if parsed.as_ref().is_some_and(|p| p.has_filters()) { 800 } else { 200 };
                        let exts: Vec<String> = match parsed {
                            Some(p) if !p.exts.is_empty() => p.exts.clone(),
                            Some(p) if matches!(p.kind, Some(qk_core::search_query::QueryKind::Code | qk_core::search_query::QueryKind::Pdf)) => {
                                p.kind.unwrap().extensions().iter().map(|e| (*e).to_string()).collect()
                            }
                            _ => Vec::new(),
                        };
                        let mut hits = reader.search_filtered_exts(text, &exts, limit, under.as_deref(), filter);
                        // A folder reached through a link is indexed under
                        // its real path.
                        if hits.is_empty() {
                            if let Some(real) = under.as_deref().and_then(|u| u.canonicalize().ok()) {
                                if Some(real.as_path()) != under.as_deref() {
                                    hits = reader.search_filtered_exts(text, &exts, limit, Some(&real), filter);
                                }
                            }
                        }
                        if let Some(p) = parsed {
                            hits.retain(|h| p.matches(&h.name, &h.path, h.kind == qk_core::EntryKind::Dir, h.size, h.mtime));
                        }
                        hits.truncate(200);
                        hits
                    }
                    // One past the limit, so the app can tell the listing was cut.
                    (SearchQuery::Tag(bit), Some(reader)) => {
                        reader.tagged(*bit, crate::app::SEARCH_LIMIT + 1)
                    }
                    _ => Vec::new(),
                };
                let elapsed_ms = started.elapsed().as_millis() as u64;
                if done_tx.send(SearchDone { query, hits, elapsed_ms }).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        thread::spawn(move || {
            while let Ok((mut gen, mut query)) = walk_queries.recv() {
                while let Ok((next_gen, next_query)) = walk_queries.try_recv() {
                    gen = next_gen;
                    query = next_query;
                }
                if walk_gen_worker.load(Ordering::SeqCst) != gen {
                    continue;
                }
                let started = std::time::Instant::now();
                let SearchQuery::Name { ref text, under: Some(ref dir), filter, ref tag_id, ref parsed, walk_disk: true, ref exclude } = query else {
                    continue;
                };
                let Some(hits) = walk_name_search(dir, text, &filter, tag_id.as_deref(), parsed.as_ref(), exclude, || walk_gen_worker.load(Ordering::SeqCst) == gen) else {
                    continue;
                };
                let elapsed_ms = started.elapsed().as_millis() as u64;
                if walk_done_tx.send(SearchDone { query, hits, elapsed_ms }).is_err() {
                    break;
                }
                walk_ctx.request_repaint();
            }
        });
        // How much of each indexed folder the index holds, for Settings.
        let (count_tx, count_queries) = mpsc::channel::<Vec<PathBuf>>();
        let (counted_tx, count_rx) = mpsc::channel::<Vec<(PathBuf, i64)>>();
        thread::spawn(move || {
            let mut reader: Option<qk_index::IndexReader> = None;
            while let Ok(mut roots) = count_queries.recv() {
                if let Some(latest) = count_queries.try_iter().last() {
                    roots = latest;
                }
                if reader.is_none() {
                    reader = qk_index::IndexReader::open(&count_path).ok();
                }
                let Some(reader) = reader.as_ref() else { continue };
                let counts = roots.into_iter().map(|root| (root.clone(), reader.count_under(&root))).collect();
                if counted_tx.send(counts).is_err() {
                    break;
                }
                count_ctx.request_repaint();
            }
        });
        let (tag_tx, tag_queries) = mpsc::channel::<TagQuery>();
        let (tag_answer_tx, tag_rx) = mpsc::channel::<TagAnswer>();
        thread::spawn(move || {
            let mut reader: Option<qk_index::IndexReader> = None;
            while let Ok(query) = tag_queries.recv() {
                if reader.is_none() {
                    reader = qk_index::IndexReader::open(&tag_path).ok();
                }
                let answer = match (query, reader.as_ref()) {
                    (TagQuery::Counts, Some(reader)) => TagAnswer::Counts(reader.count_by_tag(), reader.count_tagged()),
                    (TagQuery::Counts, None) => TagAnswer::Counts(Vec::new(), 0),
                    (TagQuery::Paths(bit), Some(reader)) => TagAnswer::Paths(
                        bit,
                        reader.tagged(bit, i64::MAX as usize).into_iter().map(|hit| hit.path).collect(),
                    ),
                    (TagQuery::Paths(bit), None) => TagAnswer::Paths(bit, Vec::new()),
                };
                if tag_answer_tx.send(answer).is_err() {
                    break;
                }
                tag_ctx.request_repaint();
            }
        });
        Self { tx, walk_tx, walk_gen, rx, count_tx, count_rx, tag_tx, tag_rx }
    }

    pub fn ask_tags(&self, query: TagQuery) {
        let _ = self.tag_tx.send(query);
    }

    pub fn drain_tags(&self) -> Vec<TagAnswer> {
        self.tag_rx.try_iter().collect()
    }

    /// Asks how many entries the index holds below each folder.
    pub fn count(&self, roots: Vec<PathBuf>) {
        let _ = self.count_tx.send(roots);
    }

    pub fn drain_counts(&self) -> Option<Vec<(PathBuf, i64)>> {
        self.count_rx.try_iter().last()
    }

    pub fn search(&self, query: SearchQuery) {
        let gen = self.walk_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if matches!(&query, SearchQuery::Name { walk_disk: true, .. }) {
            let _ = self.walk_tx.send((gen, query));
        } else {
            let _ = self.tx.send(query);
        }
    }

    /// Cancels any running unindexed disk search.
    pub fn stop_walk(&self) {
        self.walk_gen.fetch_add(1, Ordering::SeqCst);
    }

    pub fn drain(&self) -> Vec<SearchDone> {
        self.rx.try_iter().collect()
    }
}

impl Drop for Searcher {
    fn drop(&mut self) {
        self.stop_walk();
    }
}

/// On-demand name search for a folder outside the index: skips excluded caches
/// and network mounts, checks `active()` periodically, and caps at 200 hits.
pub(super) fn walk_name_search(
    dir: &std::path::Path,
    text: &str,
    filter: &qk_index::SearchFilter,
    tag_id: Option<&str>,
    parsed: Option<&qk_core::search_query::ParsedQuery>,
    exclude: &[String],
    active: impl Fn() -> bool,
) -> Option<Vec<qk_index::IndexHit>> {
    let tokens: Vec<String> = text.split_whitespace().map(|t| t.to_lowercase()).collect();
    if tokens.is_empty() && filter.is_empty() && parsed.is_none_or(|p| !p.has_filters()) {
        return Some(Vec::new());
    }
    let remote = qk_core::disks::read_remote_mounts(std::slice::from_ref(&dir.to_path_buf()));
    let mut hits = Vec::new();
    let mut seen = 0usize;
    let walker = walkdir::WalkDir::new(dir).follow_links(false).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let path = entry.path();
        !qk_index::is_excluded_with(path, exclude)
            && !remote.iter().any(|point| path.starts_with(point))
    });
    for entry in walker.flatten() {
        seen += 1;
        if seen & 63 == 0 && !active() {
            return None;
        }
        if entry.depth() == 0 {
            continue;
        }
        let lower = entry.file_name().to_string_lossy().to_lowercase();
        if !tokens.is_empty() && !tokens.iter().all(|token| lower.contains(token)) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let kind = if meta.is_dir() {
            qk_core::EntryKind::Dir
        } else if entry.file_type().is_symlink() {
            qk_core::EntryKind::Symlink
        } else {
            qk_core::EntryKind::File
        };
        let size = if kind == qk_core::EntryKind::Dir { 0 } else { meta.len() };
        let mtime = meta.modified().ok();
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.into_path();
        let tag_mask = filter.tag_bit.zip(tag_id).map(|(bit, id)| {
            if bit < 63 && qk_core::tags::read(&path).iter().any(|t| t == id) {
                1u64 << bit
            } else {
                0
            }
        });
        if !filter.accepts_with_tags(&path, kind, size, mtime, tag_mask) {
            continue;
        }
        if let Some(p) = parsed {
            if !p.matches(&name, &path, kind == qk_core::EntryKind::Dir, size, mtime) {
                continue;
            }
        }
        hits.push(qk_index::IndexHit {
            path,
            name,
            kind,
            size,
            mtime,
        });
        if hits.len() >= 200 {
            break;
        }
    }
    if !active() {
        return None;
    }
    if let Some(first) = tokens.first() {
        hits.sort_by(|a, b| {
            let ap = a.name.to_lowercase().starts_with(first);
            let bp = b.name.to_lowercase().starts_with(first);
            bp.cmp(&ap).then_with(|| a.name.len().cmp(&b.name.len())).then_with(|| a.name.cmp(&b.name))
        });
    } else {
        hits.sort_by_key(|h| std::cmp::Reverse(h.mtime));
    }
    Some(hits)
}

/// How often free space, the disks and the trash are measured when nothing asks.
pub(super) const STATUS_EVERY: Duration = Duration::from_secs(30);

/// How often the cheap disk check runs between measurements.
pub(super) const DISKS_EVERY: Duration = Duration::from_secs(3);

