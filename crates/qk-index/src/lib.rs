//! Global file index: SQLite + FTS5 for names, inotify to keep it fresh.
//!
//! The index is always disposable: if it is corrupt or stale, delete the file and
//! it gets rebuilt. It is never the source of truth for file operations.

#[macro_use]
extern crate qk_core;

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::mpsc::Receiver;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use qk_core::{EntryKind, TagBits};
use rusqlite::{params, Connection, OptionalExtension};
use walkdir::WalkDir;

mod query;
mod schema;
mod watcher;

pub use query::{IndexHit, IndexReader, KindFilter, SearchFilter};
pub(crate) use query::path_range;
#[cfg(test)]
pub(crate) use query::fts_sanitize;
pub use schema::SCHEMA_VERSION;
use schema::{
    bytes_path, cleanup_generations, corrupt, discard_corrupt, epoch_secs, healthy, kind_to_int,
    maybe_incremental_vacuum, migrate_incremental_vacuum, open_index, open_raw, path_bytes,
    rebuild_schema, sidecar, sql_io, BATCH_SIZE, DAY,
};
#[cfg(test)]
use schema::{from_epoch, int_to_kind, open_writer};
use watcher::FolderWatcher;

pub enum IndexEvent {
    /// A full rebuild began. Reconciliation never emits Started or Progress.
    Started {
        /// First-ever index only; upgrades, corruption and rebuilds are false.
        fresh: bool,
    },
    Progress {
        scanned: usize,
    },
    Ready {
        total: usize,
    },
    /// The watcher applied a batch of changes (new names, sizes or tags).
    Updated(Vec<PathBuf>),
    /// Events were lost or a directory identity/access changed; forget these subtrees.
    Rescan(Vec<PathBuf>),
    Error(String),
}


/// Path, kind, size, mtime and the tag mask of one file to (re)index.
type Upsert = (PathBuf, EntryKind, u64, Option<SystemTime>, u64);

struct Pending {
    upserts: Vec<Upsert>,
    removals: Vec<PathBuf>,
    /// Turns the tag ids read from each file into its mask.
    tag_bits: Arc<TagBits>,
}

impl Pending {
    fn new(tag_bits: &Arc<TagBits>) -> Self {
        Self {
            upserts: Vec::new(),
            removals: Vec::new(),
            tag_bits: Arc::clone(tag_bits),
        }
    }

    fn is_empty(&self) -> bool {
        self.upserts.is_empty() && self.removals.is_empty()
    }

    fn absorb_metadata(&mut self, path: &Path) {
        self.absorb_entry(path, false);
    }

    fn absorb_entry(&mut self, path: &Path, follow_root_link: bool) {
        let Ok(metadata) = std::fs::symlink_metadata(path).and_then(|metadata| {
            if follow_root_link && metadata.file_type().is_symlink() {
                std::fs::metadata(path)
            } else {
                Ok(metadata)
            }
        }) else {
            self.removals.push(path.to_path_buf());
            return;
        };
        let kind = if metadata.is_dir() {
            EntryKind::Dir
        } else if metadata.file_type().is_symlink() {
            EntryKind::Symlink
        } else if metadata.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        // Tags live in an xattr; reading one never opens the file. A link's
        // are not its target's, and following it could hang on a dead mount.
        let tags = if kind == EntryKind::Symlink {
            0
        } else {
            qk_core::tags::mask(&qk_core::tags::read(path), &self.tag_bits)
        };
        self.upserts.push((
            path.to_path_buf(),
            kind,
            metadata.len(),
            metadata.modified().ok(),
            tags,
        ));
    }
}

#[derive(Default, Debug)]
struct Changes {
    inserted: i64,
    removed: i64,
    updated: usize,
}

impl Changes {
    fn any(&self) -> bool {
        self.inserted != 0 || self.removed != 0 || self.updated != 0
    }
}

/// Metadata updates preserve rowids and FTS terms. TEMP writes are counted
/// separately from persistent changes so a no-op reconciliation is measurable.
fn write_batch(
    connection: &mut Connection,
    pending: &Pending,
    fresh: bool,
    seen: bool,
) -> rusqlite::Result<Changes> {
    let transaction = connection.transaction()?;
    let mut changes = Changes::default();
    let mut replaced_directories = Vec::new();
    {
        let mut existing = transaction
            .prepare_cached("SELECT id, kind, size, mtime, tags FROM entries WHERE path=?1")?;
        let mut update = transaction
            .prepare_cached("UPDATE entries SET kind=?2,size=?3,mtime=?4,tags=?5 WHERE id=?1")?;
        let mut insert = transaction.prepare_cached(
            "INSERT INTO entries(path,name,ext,kind,size,mtime,tags) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        )?;
        let mut insert_fts = transaction
            .prepare_cached("INSERT INTO entries_fts(rowid,name,ext) VALUES(?1,?2,?3)")?;
        let mut mark = if seen {
            Some(transaction.prepare_cached("INSERT OR IGNORE INTO seen VALUES(?1)")?)
        } else {
            None
        };
        for (path, kind, size, mtime, tags) in &pending.upserts {
            let bytes = path_bytes(path);
            let values = (
                kind_to_int(*kind),
                *size as i64,
                epoch_secs(*mtime),
                *tags as i64,
            );
            let old = if fresh {
                None
            } else {
                existing
                    .query_row([&bytes], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    })
                    .optional()?
            };
            let id = if let Some((id, kind, size, mtime, tags)) = old {
                if kind == kind_to_int(EntryKind::Dir) && values.0 != kind {
                    replaced_directories.push(path.clone());
                }
                if (kind, size, mtime, tags) != values {
                    update.execute(params![id, values.0, values.1, values.2, values.3])?;
                    changes.updated += 1;
                }
                id
            } else {
                let name = path
                    .file_name()
                    .unwrap_or_else(|| OsStr::new(""))
                    .to_string_lossy()
                    .into_owned();
                let ext = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                insert.execute(params![
                    bytes, name, ext, values.0, values.1, values.2, values.3
                ])?;
                let id = transaction.last_insert_rowid();
                insert_fts.execute(params![id, name, ext])?;
                changes.inserted += 1;
                id
            };
            if let Some(mark) = &mut mark {
                mark.execute([id])?;
            }
        }
    }
    if changes.inserted != 0 {
        transaction.execute(
            "UPDATE index_state SET total=total+?1 WHERE id=1",
            [changes.inserted],
        )?;
    }
    transaction.commit()?;
    for path in replaced_directories {
        changes.removed += remove_tree(connection, &path, false, &[], false)?;
    }
    // Removed directories include descendants, even if only the parent event
    // survived notify's debounce or a directory was moved outside the roots.
    if !fresh {
        for path in &pending.removals {
            changes.removed += remove_under(connection, path, false, &[])?;
        }
    }
    Ok(changes)
}

type StoredRow = (i64, Vec<u8>, String, String);

fn delete_rows(connection: &mut Connection, rows: &[StoredRow]) -> rusqlite::Result<i64> {
    if rows.is_empty() {
        return Ok(0);
    }
    let tx = connection.transaction()?;
    let mut removed = 0;
    {
        let mut delete = tx.prepare_cached("DELETE FROM entries WHERE id=?1")?;
        let mut fts = tx.prepare_cached(
            "INSERT INTO entries_fts(entries_fts,rowid,name,ext) VALUES('delete',?1,?2,?3)",
        )?;
        for (id, _, name, ext) in rows {
            fts.execute(params![id, name, ext])?;
            removed += delete.execute([id])? as i64;
        }
    }
    tx.execute(
        "UPDATE index_state SET total=total-?1 WHERE id=1",
        [removed],
    )?;
    tx.commit()?;
    Ok(removed)
}

fn stored_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredRow> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn remove_under(
    connection: &mut Connection,
    root: &Path,
    unseen: bool,
    keep: &[PathBuf],
) -> rusqlite::Result<i64> {
    remove_tree(connection, root, unseen, keep, true)
}

fn remove_tree(
    connection: &mut Connection,
    root: &Path,
    unseen: bool,
    keep: &[PathBuf],
    include_root: bool,
) -> rusqlite::Result<i64> {
    if keep.iter().any(|retained| root.starts_with(retained)) {
        return Ok(0);
    }
    let exact_sql = if unseen {
        "SELECT id,path,name,ext FROM entries WHERE path=?1 AND id NOT IN (SELECT id FROM seen)"
    } else {
        "SELECT id,path,name,ext FROM entries WHERE path=?1"
    };
    let exact = if include_root {
        connection
            .prepare_cached(exact_sql)?
            .query_row([path_bytes(root)], stored_row)
            .optional()?
    } else {
        None
    };
    let mut removed = if let Some(exact) = exact {
        delete_rows(connection, &[exact])?
    } else {
        0
    };
    let (low, high) = path_range(Some(root));
    // Page by path, not rowid: ORDER BY id makes SQLite scan the entire table
    // for each configured root instead of using its unique path range.
    let sql = if unseen {
        "SELECT id,path,name,ext FROM entries WHERE path>=?1 AND path<?2 AND path>=?3
         AND id NOT IN (SELECT id FROM seen) ORDER BY path LIMIT 10000"
    } else {
        "SELECT id,path,name,ext FROM entries WHERE path>=?1 AND path<?2 AND path>=?3 ORDER BY path LIMIT 10000"
    };
    let keep: HashSet<&Path> = keep.iter().map(PathBuf::as_path).collect();
    let mut cursor = low.clone();
    loop {
        let rows = connection
            .prepare_cached(sql)?
            .query_map(params![low, high, cursor], stored_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        let mut deleting = Vec::new();
        for row in rows {
            if row.1 < cursor {
                continue;
            }
            // NUL cannot occur in a Unix path, so appending it gives an
            // inclusive lower bound strictly after this row, without skipping siblings.
            cursor = row.1.clone();
            cursor.push(0);
            let path = Path::new(OsStr::from_bytes(&row.1));
            if let Some(retained) = path.ancestors().find(|p| keep.contains(p)) {
                if path != retained {
                    cursor = path_range(Some(retained)).1;
                }
                continue;
            }
            deleting.push(row);
        }
        removed += delete_rows(connection, &deleting)?;
    }
    let (low, high) = path_range(Some(root));
    connection.execute(
        "DELETE FROM directories WHERE (path=?1 OR (path>=?2 AND path<?3))
            AND NOT EXISTS(SELECT 1 FROM entries WHERE entries.path=directories.path AND kind=0)",
        params![path_bytes(root), low, high],
    )?;
    Ok(removed)
}

fn apply_batch(connection: &mut Connection, pending: &Pending) -> rusqlite::Result<bool> {
    Ok(write_batch(connection, pending, false, false)?.any())
}

enum WatcherMsg {
    /// One read of the watch queue, for `FolderWatcher::events`.
    Queue(Box<[u8]>),
    Fs(notify::Result<notify::Event>),
    TagBits(Arc<TagBits>),
    Stop,
}

/// The running indexer. The UI only sets atomics; joining happens off its thread.
pub struct IndexerHandle {
    stop: Arc<AtomicBool>,
    /// Enable watcher repaints only while their results are visible in the UI.
    pub repaint_on_update: Arc<AtomicBool>,
    /// Directories whose live size cache is currently on screen; changes under
    /// or above these paths wake the UI even when `repaint_on_update` is false.
    pub watched_size_roots: Arc<Mutex<Vec<PathBuf>>>,
    thread: std::thread::JoinHandle<()>,
    control: Arc<Mutex<Option<Sender<WatcherMsg>>>>,
    pending_tags: Arc<Mutex<Option<Arc<TagBits>>>>,
}

impl IndexerHandle {
    /// Files read from now on get their mask from this map. Nothing is
    /// rescanned: a new tag is on no file yet, and a deleted one comes off its
    /// files through their xattrs, which the watcher sees.
    pub fn set_tag_bits(&self, bits: Arc<TagBits>) {
        *self.pending_tags.lock().unwrap_or_else(|e| e.into_inner()) = Some(bits.clone());
        if let Some(tx) = self.control.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(WatcherMsg::TagBits(bits));
        }
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(tx) = self.control.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(WatcherMsg::Stop);
        }
        let _ = self.thread.join();
    }
}

#[derive(Clone, Debug, Default)]
pub struct IndexerOptions {
    pub roots: Vec<PathBuf>,
    /// Include dot names below the roots.
    pub hidden: bool,
    /// Which index bit each tag id sets; ids missing from it set none.
    pub tag_bits: Arc<TagBits>,
    /// Additional user exclusions (names, relative suffixes or `/` / `~` paths).
    pub exclude: Vec<String>,
}

pub fn spawn_indexer(
    db_path: PathBuf,
    options: IndexerOptions,
    previous: Option<IndexerHandle>,
    events: Sender<IndexEvent>,
    repaint: impl Fn() + Send + 'static,
) -> IndexerHandle {
    spawn(db_path, options, previous, events, repaint, false)
}

/// Explicit full rebuild, including when the current schema is healthy.
pub fn spawn_rebuild(
    db_path: PathBuf,
    options: IndexerOptions,
    previous: Option<IndexerHandle>,
    events: Sender<IndexEvent>,
    repaint: impl Fn() + Send + 'static,
) -> IndexerHandle {
    spawn(db_path, options, previous, events, repaint, true)
}

fn spawn(
    db_path: PathBuf,
    options: IndexerOptions,
    previous: Option<IndexerHandle>,
    events: Sender<IndexEvent>,
    repaint: impl Fn() + Send + 'static,
    force: bool,
) -> IndexerHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    let repaint_on_update = previous
        .as_ref()
        .map(|p| p.repaint_on_update.clone())
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let interested = repaint_on_update.clone();
    let watched_size_roots = previous
        .as_ref()
        .map(|p| p.watched_size_roots.clone())
        .unwrap_or_else(|| Arc::new(Mutex::new(Vec::new())));
    let size_roots = watched_size_roots.clone();
    let control = Arc::new(Mutex::new(None));
    let worker_control = control.clone();
    let pending_tags = Arc::new(Mutex::new(None));
    let worker_tags = pending_tags.clone();
    let thread = std::thread::spawn(move || {
        let startup = previous.is_none();
        let watches = if !startup {
            match Watches::overlap(&db_path, &options) {
                Ok(watches) => Some(watches),
                Err(error) => {
                    report_index_error(&events, &repaint, &Cell::new(false), error);
                    None
                }
            }
        } else {
            None
        };
        if let Some(previous) = previous {
            previous.stop();
        }
        if let Err(error) = run_indexer(
            &db_path,
            &options,
            &stopping,
            &events,
            &repaint,
            &interested,
            &size_roots,
            RunMode {
                force,
                startup,
                watches,
                control: worker_control,
                pending_tags: worker_tags,
            },
        ) {
            report_index_error(&events, &repaint, &Cell::new(false), error);
        }
    });
    IndexerHandle {
        stop,
        repaint_on_update,
        watched_size_roots,
        thread,
        control,
        pending_tags,
    }
}

fn normalized_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots: Vec<_> = roots
        .iter()
        .map(|p| p.components().collect::<PathBuf>())
        .collect();
    roots.sort();
    roots.dedup();
    let all = roots.clone();
    roots.retain(|root| {
        !all.iter()
            .any(|other| root != other && root.starts_with(other))
    });
    roots
}

fn replace_roots(
    connection: &mut Connection,
    old: &[PathBuf],
    roots: &[PathBuf],
) -> rusqlite::Result<()> {
    // Path ordering compares components; SQLite BLOB ordering compares bytes.
    let mut sorted = old.to_vec();
    sorted.sort();
    if sorted == roots {
        return Ok(());
    }
    for root in old.iter().filter(|root| !roots.contains(root)) {
        remove_under(connection, root, false, roots)?;
    }
    let tx = connection.transaction()?;
    tx.execute("DELETE FROM roots", [])?;
    for root in roots {
        tx.execute("INSERT INTO roots VALUES(?1)", [path_bytes(root)])?;
    }
    tx.commit()
}

/// Full reconciliation for first use, crashes, hidden-policy changes and the
/// daily sweep. Healthy settings changes use the directory-only quick path.
fn reconcile(
    connection: &mut Connection,
    options: &IndexerOptions,
    stop: &AtomicBool,
    fresh: bool,
    mut directory: impl FnMut(&Path),
    mut progress: impl FnMut(usize),
) -> rusqlite::Result<Option<usize>> {
    let roots = normalized_roots(&options.roots);
    let old = connection
        .prepare_cached("SELECT path FROM roots ORDER BY path")?
        .query_map([], |row| Ok(bytes_path(&row.get::<_, Vec<u8>>(0)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let remote = RemoteMounts::read(&roots);
    let active_db = main_db_path(connection);
    let skip = |path: &Path| {
        is_excluded_with(path, &options.exclude)
            || is_db_or_sidecar(path, active_db.as_deref())
            || remote.skips(path)
            || (!options.hidden && hidden_below(path, &roots))
    };
    if !fresh {
        connection.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS seen(id INTEGER PRIMARY KEY); DELETE FROM seen;",
        )?;
    }
    let changes_before = connection.total_changes();
    let mut changed = Vec::new();
    // The last folder entered. One that cannot be read says so right after it.
    let mut entered: Option<(PathBuf, DirSignature)> = None;
    let mut directories = 0usize;
    let mut pending = Pending::new(&options.tag_bits);
    let mut scanned = 0usize;
    for root in &roots {
        if !skip(root) {
            directory(root);
            if let Ok(metadata) = std::fs::metadata(root) {
                directories += 1;
                let last = entered.replace((root.clone(), DirSignature::from(&metadata)));
                keep_changed(connection, fresh, &mut changed, last)?;
            }
        }
        let mut failures = Vec::new();
        let mut it = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !skip(e.path()));
        while let Some(entry) = it.next() {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if error
                        .io_error()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    {
                        continue;
                    }
                    if let Some(path) = error.path() {
                        let inaccessible = error.io_error().is_some_and(permission_denied)
                            && entered.as_mut().is_some_and(|(entered, signature)| {
                                signature.inaccessible |= entered == path;
                                entered == path
                            });
                        if !inaccessible {
                            failures.push(path.to_path_buf());
                        }
                    }
                    qk_core::to_stderr!("Quack index scan: {error}");
                    continue;
                }
            };
            let is_mount_point = remote.is_mount_point(entry.path());
            if entry.file_type().is_dir() && !is_mount_point {
                directory(entry.path());
                let known = entered.as_ref().is_some_and(|(path, _)| path == entry.path());
                if let (false, Ok(metadata)) = (known, std::fs::symlink_metadata(entry.path())) {
                    directories += 1;
                    let signature = DirSignature::from(&metadata);
                    let last = entered.replace((entry.path().to_path_buf(), signature));
                    keep_changed(connection, fresh, &mut changed, last)?;
                }
            }
            if is_mount_point {
                pending.upserts.push((
                    entry.path().to_path_buf(),
                    EntryKind::Dir,
                    0,
                    None,
                    0,
                ));
                it.skip_current_dir();
            } else {
                pending.absorb_entry(entry.path(), entry.path() == root);
            }
            scanned += 1;
            if pending.upserts.len() + pending.removals.len() >= BATCH_SIZE {
                write_batch(connection, &pending, fresh, !fresh)?;
                pending = Pending::new(&options.tag_bits);
                if fresh {
                    // Nothing trusts a first build before it is complete.
                    let tx = connection.transaction()?;
                    for (path, signature) in changed.drain(..) {
                        save_directory(&tx, &path, signature)?;
                    }
                    tx.commit()?;
                    progress(scanned);
                }
            }
        }
        // Permission/IO failures are not evidence that indexed children vanished.
        for failed in failures.into_iter().filter(|_| !fresh) {
            let (low, high) = path_range(Some(&failed));
            connection.execute("INSERT OR IGNORE INTO seen SELECT id FROM entries WHERE path=?1 OR (path>=?2 AND path<?3)",
                params![path_bytes(&failed),low,high])?;
        }
    }
    if stop.load(Ordering::Relaxed) {
        return Ok(None);
    }
    write_batch(connection, &pending, fresh, !fresh)?;
    keep_changed(connection, fresh, &mut changed, entered)?;
    if !fresh {
        for root in &roots {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            remove_under(connection, root, true, &[])?;
        }
    }
    if fresh {
        // Large path sorts must spill instead of retaining hundreds of MB in
        // the long-lived writer. Only reconciliation's seen table needs RAM.
        connection.execute_batch(
            "PRAGMA temp_store=FILE; \
             DELETE FROM entries WHERE id NOT IN (SELECT MAX(id) FROM entries GROUP BY path); \
             CREATE UNIQUE INDEX IF NOT EXISTS idx_path ON entries(path); \
             PRAGMA temp_store=MEMORY;",
        )?;
    }
    replace_roots(connection, &old, &roots)?;
    let total: usize = connection.query_row("SELECT count(*) FROM entries", [], |r| r.get(0))?;
    let tx = connection.transaction()?;
    for (path, signature) in changed {
        save_directory(&tx, &path, signature)?;
    }
    let now = epoch_secs(Some(SystemTime::now()));
    tx.execute(
        "UPDATE scan_state SET last_full_scan_at=?1 WHERE last_full_scan_at<=?2",
        params![now, now - DAY],
    )?;
    tx.execute("UPDATE index_state SET total=?1,hidden=?2,complete=1 WHERE id=1 AND (total!=?1 OR hidden!=?2 OR complete!=1)",
        params![total, options.hidden])?;
    tx.commit()?;
    let temporary_changes: u64 = if fresh {
        0
    } else {
        connection.query_row("SELECT count(*) FROM seen", [], |r| r.get(0))?
    };
    qk_core::to_stderr!("Quack index full: directories={directories} reread={directories} files={} database_changes={}",
        scanned.saturating_sub(directories), connection.total_changes() - changes_before - temporary_changes);
    if !fresh {
        connection.execute_batch("DROP TABLE seen;")?;
    }
    connection.execute_batch("PRAGMA shrink_memory;")?;
    Ok(Some(total))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirSignature {
    dev: i64,
    ino: i64,
    mtime: i64,
    mtime_ns: i64,
    inaccessible: bool,
}

impl From<&std::fs::Metadata> for DirSignature {
    fn from(metadata: &std::fs::Metadata) -> Self {
        Self {
            dev: metadata.dev() as i64,
            ino: metadata.ino() as i64,
            mtime: metadata.mtime(),
            mtime_ns: metadata.mtime_nsec(),
            inaccessible: false,
        }
    }
}

fn read_signature(row: &rusqlite::Row<'_>) -> rusqlite::Result<DirSignature> {
    Ok(DirSignature {
        dev: row.get(0)?,
        ino: row.get(1)?,
        mtime: row.get(2)?,
        mtime_ns: row.get(3)?,
        inaccessible: row.get(4)?,
    })
}

fn saved_directory(connection: &Connection, path: &Path) -> rusqlite::Result<Option<DirSignature>> {
    connection
        .prepare_cached(
            "SELECT dev,ino,mtime,mtime_ns,i.path IS NOT NULL FROM directories d
            LEFT JOIN inaccessible_directories i ON i.path=d.path WHERE d.path=?1",
        )?
        .query_row([path_bytes(path)], read_signature)
        .optional()
}

/// A folder scanned with the signature it already had needs no writing.
/// shortcut: a disk that comes back with another number changes every signature
/// and all of them wait in memory; save them as they come if that gets common.
fn keep_changed(
    connection: &Connection,
    fresh: bool,
    changed: &mut Vec<(PathBuf, DirSignature)>,
    scanned: Option<(PathBuf, DirSignature)>,
) -> rusqlite::Result<()> {
    if let Some((path, signature)) = scanned {
        if fresh || saved_directory(connection, &path)? != Some(signature) {
            changed.push((path, signature));
        }
    }
    Ok(())
}

/// The saved folders in pages, half a million paths being too many to hold.
/// Ordered by bytes, so a folder comes before everything inside it.
#[derive(Default)]
struct SavedDirectories {
    page: std::vec::IntoIter<(PathBuf, DirSignature)>,
    last: Vec<u8>,
    done: bool,
}

impl SavedDirectories {
    fn next(&mut self, connection: &Connection) -> rusqlite::Result<Option<(PathBuf, DirSignature)>> {
        const PAGE: i64 = if cfg!(test) { 2 } else { 1024 };
        if self.page.len() == 0 && !self.done {
            self.page = connection
                .prepare_cached(
                    "SELECT dev,ino,mtime,mtime_ns,i.path IS NOT NULL,d.path FROM directories d
                    LEFT JOIN inaccessible_directories i ON i.path=d.path
                    WHERE d.path>?1 ORDER BY d.path LIMIT ?2",
                )?
                .query_map(params![self.last, PAGE], |r| {
                    Ok((bytes_path(&r.get::<_, Vec<u8>>(5)?), read_signature(r)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter();
            // Folders saved from here on are the caller's own.
            self.done = self.page.len() == 0;
            if let Some((path, _)) = self.page.as_slice().last() {
                self.last = path_bytes(path).to_vec();
            }
        }
        Ok(self.page.next())
    }
}

fn save_directory(connection: &Connection, path: &Path, sig: DirSignature) -> rusqlite::Result<()> {
    connection.prepare_cached("INSERT INTO directories VALUES(?1,?2,?3,?4,?5)
        ON CONFLICT(path) DO UPDATE SET dev=excluded.dev,ino=excluded.ino,mtime=excluded.mtime,mtime_ns=excluded.mtime_ns
        WHERE dev!=excluded.dev OR ino!=excluded.ino OR mtime!=excluded.mtime OR mtime_ns!=excluded.mtime_ns")?
        .execute(params![path_bytes(path), sig.dev, sig.ino, sig.mtime, sig.mtime_ns])?;
    if sig.inaccessible {
        connection
            .prepare_cached("INSERT OR IGNORE INTO inaccessible_directories VALUES(?1)")?
            .execute([path_bytes(path)])?;
    } else {
        connection
            .prepare_cached("DELETE FROM inaccessible_directories WHERE path=?1")?
            .execute([path_bytes(path)])?;
    }
    Ok(())
}

fn permission_denied(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM))
}

/// Jump past subtrees using idx_path instead of visiting all descendants when
/// only a parent's immediate names need reconciliation. Unix paths cannot use NUL.
fn direct_children(connection: &Connection, dir: &Path) -> rusqlite::Result<Vec<PathBuf>> {
    let (low, high) = if dir == Path::new("/") {
        (b"/".to_vec(), b"0".to_vec())
    } else {
        path_range(Some(dir))
    };
    let mut cursor = low.clone();
    let mut children = Vec::new();
    loop {
        let rows = connection
            .prepare_cached(
                "SELECT path FROM entries WHERE path>=?1 AND path<?2 ORDER BY path LIMIT 256",
            )?
            .query_map(params![cursor, high], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.is_empty() {
            break;
        }
        for bytes in rows {
            if bytes < cursor {
                continue;
            }
            let path = bytes_path(&bytes);
            if path.parent() == Some(dir) {
                children.push(path);
                cursor = bytes;
                cursor.push(0);
            } else {
                let rest = &bytes[low.len()..];
                if let Some(slash) = rest.iter().position(|b| *b == b'/') {
                    cursor = bytes[..low.len() + slash].to_vec();
                    cursor.push(b'0');
                } else {
                    cursor = bytes;
                    cursor.push(0);
                }
            }
        }
    }
    Ok(children)
}

#[derive(Default, Debug)]
struct QuickStats {
    directories: usize,
    reread: usize,
    files: usize,
    database_changes: u64,
    setup_time: Duration,
    walk_time: Duration,
}

/// Only stat saved directories. An equal nanosecond mtime/device/inode means
/// equal child names; file metadata is deliberately left for the daily full pass.
fn reconcile_quick(
    connection: &mut Connection,
    options: &IndexerOptions,
    stop: &AtomicBool,
    mut directory: impl FnMut(&Path) -> bool,
) -> rusqlite::Result<Option<(usize, QuickStats)>> {
    let started = std::time::Instant::now();
    let changes_before = connection.total_changes();
    let roots = normalized_roots(&options.roots);
    let remote = RemoteMounts::read(&roots);
    let active_db = main_db_path(connection);
    remote.forget(connection)?;
    let mut directories = SavedDirectories::default();
    // Visited after the saved ones: roots never saved, folders found on the way.
    let mut found = VecDeque::new();
    for root in &roots {
        if saved_directory(connection, root)?.is_none() {
            found.push_back(root.clone());
        }
    }
    let mut missing: HashSet<PathBuf> = HashSet::new();
    let mut stats = QuickStats {
        setup_time: started.elapsed(),
        ..QuickStats::default()
    };
    let walk_started = std::time::Instant::now();
    loop {
        let (path, saved) = match directories.next(connection)? {
            Some((path, signature)) => (path, Some(signature)),
            None => match found.pop_front() {
                Some(path) => (path, None),
                None => break,
            },
        };
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if !roots.iter().any(|root| path.starts_with(root))
            || path.ancestors().any(|p| missing.contains(p))
        {
            continue;
        }
        if is_excluded_with(&path, &options.exclude)
            || is_db_or_sidecar(&path, active_db.as_deref())
        {
            // Prune previously indexed directories that match expanded defaults or user excludes.
            remove_under(connection, &path, false, &[])?;
            missing.insert(path);
            continue;
        }
        if remote.skips(&path)
            || remote.is_mount_point(&path)
            || (!options.hidden && hidden_below(&path, &roots))
        {
            continue;
        }
        // WalkDir follows explicitly configured root symlinks, while links
        // encountered below a root remain leaves. Keep that same policy here.
        let metadata = match std::fs::symlink_metadata(&path).and_then(|metadata| {
            if metadata.file_type().is_symlink() && roots.contains(&path) {
                std::fs::metadata(&path)
            } else {
                Ok(metadata)
            }
        }) {
            Ok(m) if m.is_dir() => m,
            Ok(_) => {
                remove_under(connection, &path, false, &[])?;
                let mut pending = Pending::new(&options.tag_bits);
                pending.absorb_metadata(&path);
                write_batch(connection, &pending, false, false)?;
                missing.insert(path);
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                remove_under(connection, &path, false, &[])?;
                missing.insert(path);
                continue;
            }
            Err(e) => {
                qk_core::to_stderr!("Quack directory stat {path:?}: {e}");
                continue;
            }
        };
        let inaccessible = directory(&path);
        // Capture before read_dir. If names change during the read, retaining
        // this older fingerprint forces a re-read next time (notify also queues it).
        let mut signature = DirSignature::from(&metadata);
        stats.directories += 1;
        if inaccessible {
            signature.inaccessible = true;
            if saved != Some(signature) {
                remove_tree(connection, &path, false, &[], false)?;
                save_directory(connection, &path, signature)?;
            }
            missing.insert(path);
            continue;
        }
        let was_inaccessible = saved.is_some_and(|s| s.inaccessible);
        let children = if was_inaccessible {
            // chmod need not change mtime/ino. Probe only previously denied
            // directories so newly readable children are found on the next open.
            match std::fs::read_dir(&path) {
                Err(e) if permission_denied(&e) => {
                    signature.inaccessible = true;
                    if saved != Some(signature) {
                        save_directory(connection, &path, signature)?;
                    }
                    continue;
                }
                result => Some(result),
            }
        } else {
            None
        };
        if children.is_none() && saved == Some(signature) {
            continue;
        }
        stats.reread += 1;
        qk_core::to_stderr!(
            "Quack directory changed {path:?}: {}",
            if was_inaccessible {
                "readable"
            } else if saved.is_some() {
                "signature"
            } else {
                "new"
            }
        );
        let children = match children.unwrap_or_else(|| std::fs::read_dir(&path)) {
            Ok(children) => children.collect::<Result<Vec<_>, _>>(),
            Err(e) => Err(e),
        };
        let children = match children {
            Ok(children) => children,
            Err(e) => {
                if permission_denied(&e) {
                    // The index cannot claim children the scanner cannot read.
                    remove_tree(connection, &path, false, &[], false)?;
                    signature.inaccessible = true;
                    save_directory(connection, &path, signature)?;
                }
                qk_core::to_stderr!("Quack directory read {path:?}: {e}");
                continue;
            }
        };
        let mut names = HashSet::new();
        let mut pending = Pending::new(&options.tag_bits);
        pending.absorb_metadata(&path);
        for child in children {
            let child_path = child.path();
            if is_excluded_with(&child_path, &options.exclude)
                || is_db_or_sidecar(&child_path, active_db.as_deref())
                || remote.skips(&child_path)
                || (!options.hidden && hidden_below(&child_path, &roots))
            {
                continue;
            }
            if child.file_type().is_ok_and(|t| t.is_dir()) && !remote.is_mount_point(&child_path) {
                if saved_directory(connection, &child_path)?.is_none() {
                    found.push_back(child_path.clone());
                }
            } else {
                stats.files += 1;
            }
            names.insert(child_path.clone());
            if remote.is_mount_point(&child_path) {
                pending.upserts.push((child_path, EntryKind::Dir, 0, None, 0));
            } else {
                pending.absorb_metadata(&child_path);
            }
            if pending.upserts.len() + pending.removals.len() >= BATCH_SIZE {
                write_batch(connection, &pending, false, false)?;
                pending = Pending::new(&options.tag_bits);
            }
        }
        write_batch(connection, &pending, false, false)?;
        for old in direct_children(connection, &path)? {
            if !names.contains(&old) {
                remove_under(connection, &old, false, &[])?;
            }
        }
        save_directory(connection, &path, signature)?;
    }
    let old_roots = connection
        .prepare_cached("SELECT path FROM roots")?
        .query_map([], |r| Ok(bytes_path(&r.get::<_, Vec<u8>>(0)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    replace_roots(connection, &old_roots, &roots)?;
    let total =
        connection.query_row("SELECT total FROM index_state WHERE id=1", [], |r| r.get(0))?;
    if connection.total_changes() > changes_before {
        let _ = maybe_incremental_vacuum(connection, 4096);
    }
    stats.database_changes = connection.total_changes() - changes_before;
    stats.walk_time = walk_started.elapsed();
    Ok(Some((total, stats)))
}

fn main_db_path(connection: &Connection) -> Option<PathBuf> {
    // Connection::path() requires UTF-8. Preserve native filename bytes here,
    // just as entries and the generation pointer do.
    // SAFETY: `connection.handle()` is live and `c"main"` is a valid NUL-terminated string.
    let filename =
        unsafe { rusqlite::ffi::sqlite3_db_filename(connection.handle(), c"main".as_ptr()) };
    if filename.is_null() {
        return None;
    }
    // SAFETY: non-null pointer returned by SQLite stays valid while the connection is open and unclosed.
    let bytes = unsafe { std::ffi::CStr::from_ptr(filename) }.to_bytes();
    if bytes.is_empty() {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

fn is_db_or_sidecar(path: &Path, db: Option<&Path>) -> bool {
    let Some(db) = db else {
        return false;
    };
    if path == db
        || ["-wal", "-shm", "-journal", ".clean", ".running", ".link"]
            .iter()
            .any(|suffix| path == sidecar(db, suffix))
    {
        return true;
    }
    if path.parent() == db.parent() {
        if let (Some(base), Some(name)) = (db.file_name(), path.file_name()) {
            let base = base.as_bytes();
            let name = name.as_bytes();
            if name.starts_with(base) && name[base.len()..].starts_with(b".generation-") {
                return true;
            }
        }
    }
    false
}

// Reuse a successful integrity check only when SQLite's entire checkpointed
// file is the same one certified at clean close. External SQL/header edits,
// replacement, recovery and a nonempty WAL invalidate this receipt.
fn database_signature(connection: &Connection, logical_path: &Path) -> Option<String> {
    let path = main_db_path(connection)?;
    if std::fs::canonicalize(logical_path).ok()? != path {
        return None;
    }
    if std::fs::metadata(sidecar(&path, "-wal")).is_ok_and(|m| m.len() != 0) {
        return None;
    }
    let m = std::fs::metadata(&path).ok()?;
    Some(format!(
        "{} {} {} {} {} {} {}\n",
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    ))
}

fn certified_database(connection: &Connection, logical_path: &Path) -> bool {
    database_signature(connection, logical_path).is_some_and(|signature| {
        std::fs::read_to_string(sidecar(logical_path, ".clean"))
            .is_ok_and(|saved| saved == signature)
    })
}

fn finish_clean(connection: &Connection, logical_path: &Path) -> rusqlite::Result<()> {
    let _ = maybe_incremental_vacuum(connection, 4096)?;
    connection.execute(
        "UPDATE scan_state SET clean_shutdown_at=?1 WHERE id=1",
        [epoch_secs(Some(SystemTime::now()))],
    )?;
    certify(connection, logical_path)
}

/// A stop before the watcher was sound (mid-scan, a watch lost) is still no
/// crash: what was committed is whole, so the next start skips the integrity
/// check. It walks the tree in full, though: the walk did not finish.
/// `db_failed`: a database error this session, which the next start must check.
fn finish_stopped(connection: &Connection, logical_path: &Path, db_failed: bool) -> rusqlite::Result<()> {
    // A first build cut short starts over anyway: nothing to keep.
    let complete: bool = connection.query_row("SELECT complete FROM index_state WHERE id=1", [], |r| r.get(0))?;
    if db_failed || !complete {
        return Ok(());
    }
    connection.execute("UPDATE scan_state SET clean_shutdown_at=0 WHERE id=1", [])?;
    certify(connection, logical_path)
}

fn certify(connection: &Connection, logical_path: &Path) -> rusqlite::Result<()> {
    let busy: i64 = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
    if busy == 0 {
        if let Some(signature) = database_signature(connection, logical_path) {
            // The crash marker is removed last, so an interrupted checkpoint or
            // receipt write can never certify a partially flushed session.
            std::fs::write(sidecar(logical_path, ".clean"), signature).map_err(sql_io)?;
        }
    }
    std::fs::remove_file(sidecar(logical_path, ".running")).map_err(sql_io)?;
    Ok(())
}

fn full_scan_due(connection: &Connection) -> rusqlite::Result<bool> {
    let last: i64 = connection.query_row(
        "SELECT last_full_scan_at FROM scan_state WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    Ok(epoch_secs(Some(SystemTime::now())) - last >= DAY)
}

fn background_priority() {
    // SAFETY: scalar syscalls targeting the current thread (tid 0); no pointers passed.
    #[cfg(target_os = "linux")]
    unsafe {
        // Linux applies PRIO_PROCESS to this TID (0), not every app thread.
        if libc::setpriority(libc::PRIO_PROCESS, 0, 19) != 0 {
            qk_core::to_stderr!("Quack index nice: {}", std::io::Error::last_os_error());
        }
        const IOPRIO_CLASS_IDLE: libc::c_int = 3 << 13;
        if libc::syscall(libc::SYS_ioprio_set, 1, 0, IOPRIO_CLASS_IDLE) != 0 {
            qk_core::to_stderr!("Quack index ioprio: {}", std::io::Error::last_os_error());
        }
    }
}

// A short-lived thread owns the irreversible nice reduction. The watcher and
// checkpoint stay on their original thread, including on errors/cancellation.
fn background_reconcile(
    connection: &mut Connection,
    watches: &mut Watches,
    options: &IndexerOptions,
    stop: &AtomicBool,
    fresh: bool,
    mut progress: impl FnMut(usize),
) -> rusqlite::Result<Option<usize>> {
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let scan = scope.spawn(move || {
            background_priority();
            reconcile(
                connection,
                options,
                stop,
                fresh,
                |p| {
                    watches.add(p, false);
                },
                |n| {
                    let _ = tx.send(n);
                },
            )
        });
        for scanned in rx {
            progress(scanned);
        }
        scan.join().expect("index scan thread panicked")
    })
}

// Release the scan's SQLite cache and allocator pages before returning to the
// long-lived watcher. Startup and corruption recovery share this handoff.
fn reopen_after_scan(connection: Connection, db_path: &Path) -> rusqlite::Result<Connection> {
    drop(connection);
    let (connection, _) = open_index(db_path, false)?;
    qk_core::procutil::return_free_memory();
    Ok(connection)
}

fn scan_progress(events: &Sender<IndexEvent>, repaint: &impl Fn(), scanned: usize) {
    let _ = events.send(IndexEvent::Progress { scanned });
    repaint();
}

fn report_index_error(
    events: &Sender<IndexEvent>,
    repaint: &impl Fn(),
    recovering: &Cell<bool>,
    error: impl std::fmt::Display,
) {
    recovering.set(true);
    let _ = events.send(IndexEvent::Error(error.to_string()));
    repaint();
}

fn should_repaint(interested: &AtomicBool, watched_size_roots: &Mutex<Vec<PathBuf>>, paths: &[PathBuf]) -> bool {
    if interested.load(Ordering::Relaxed) {
        return true;
    }
    let roots = watched_size_roots.lock().unwrap_or_else(|e| e.into_inner());
    !roots.is_empty()
        && paths
            .iter()
            .any(|path| roots.iter().any(|root| path.starts_with(root) || root.starts_with(path)))
}

/// Size receipts cannot depend on the disposable search database accepting a
/// write. On failure send them once through Rescan; retry still repairs search.
fn size_fallback(
    events: &Sender<IndexEvent>,
    repaint: &impl Fn(),
    interested: &AtomicBool,
    watched_size_roots: &Mutex<Vec<PathBuf>>,
    touched: &mut HashSet<PathBuf>,
) {
    if !touched.is_empty() {
        let paths: Vec<_> = touched.drain().collect();
        let wake = should_repaint(interested, watched_size_roots, &paths);
        let _ = events.send(IndexEvent::Rescan(paths));
        if wake {
            repaint();
        }
    }
}

/// Runs before each watch is asked for. An error takes the place of the watch.
#[cfg(test)]
type WatchInstaller = Box<dyn FnMut(&Path) -> std::io::Result<()> + Send>;

struct WatchRetry {
    next_attempt: std::time::Instant,
    delay: Duration,
    capacity_limited: bool,
}

struct Watches {
    watcher: FolderWatcher,
    tx: Sender<WatcherMsg>,
    rx: mpsc::Receiver<WatcherMsg>,
    failed: HashMap<PathBuf, WatchRetry>,
    sound: bool,
    install_time: Duration,
    #[cfg(test)]
    installer: Option<WatchInstaller>,
}

impl Watches {
    fn new() -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let queue = tx.clone();
        Ok(Self {
            watcher: FolderWatcher::new(move |read| {
                let _ = queue.send(match read {
                    Ok(read) => WatcherMsg::Queue(read),
                    Err(error) => WatcherMsg::Fs(Err(notify::Error::io(error))),
                });
            })?,
            tx,
            rx,
            failed: HashMap::new(),
            sound: true,
            install_time: Duration::ZERO,
            #[cfg(test)]
            installer: None,
        })
    }

    fn changes(&mut self, read: &[u8]) -> Vec<notify::Result<notify::Event>> {
        self.watcher.events(read).into_iter().map(Ok).collect()
    }

    /// Returns true only when both watch installation and read_dir deny access.
    fn add(&mut self, path: &Path, reinstall: bool) -> bool {
        if self
            .failed
            .get(path)
            .is_some_and(|retry| std::time::Instant::now() < retry.next_attempt)
        {
            return false;
        }
        if reinstall || !self.watcher.is_watching(path) {
            let started = std::time::Instant::now();
            #[cfg(test)]
            let result = self
                .installer
                .as_mut()
                .map_or(Ok(()), |install| install(path))
                .and_then(|()| self.watcher.watch(path));
            #[cfg(not(test))]
            let result = self.watcher.watch(path);
            let inaccessible = self.record_installation(path, result);
            self.install_time += started.elapsed();
            return inaccessible;
        }
        false
    }

    fn record_installation(&mut self, path: &Path, result: std::io::Result<()>) -> bool {
        match result {
            Ok(()) => {
                self.failed.remove(path);
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(path)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                {
                    self.forget(path);
                    return false;
                }
                self.watcher.refuse(path);
                let unreadable = permission_denied(&e)
                    && std::fs::read_dir(path).is_err_and(|error| permission_denied(&error));
                if unreadable {
                    self.failed.remove(path);
                    return true;
                }
                self.sound = false;
                let capacity_limited = e.raw_os_error() == Some(libc::ENOSPC);
                let delay = if capacity_limited {
                    Duration::from_secs(60)
                } else {
                    self.failed
                        .get(path)
                        .map_or(Duration::from_secs(1), |retry| {
                            (retry.delay * 2).min(Duration::from_secs(60))
                        })
                };
                self.failed.insert(
                    path.to_path_buf(),
                    WatchRetry {
                        next_attempt: std::time::Instant::now() + delay,
                        delay,
                        capacity_limited,
                    },
                );
            }
        }
        false
    }

    // Retrying coverage must not walk an unprotected subtree. Only successful
    // installations become scan work, exactly once, in the next event batch.
    fn retry_failed(&mut self) -> HashSet<PathBuf> {
        let now = std::time::Instant::now();
        let due: Vec<_> = self
            .failed
            .iter()
            .filter(|(_, retry)| now >= retry.next_attempt)
            .map(|(path, _)| path.clone())
            .collect();
        let mut installed = HashSet::new();
        let attempts = due.len();
        for path in due {
            self.add(&path, true);
            if self.watcher.is_watching(&path) {
                installed.insert(path);
            }
        }
        if attempts != 0 {
            qk_core::to_stderr!(
                "Quack index watch retry: attempted={attempts} installed={} pending={}",
                installed.len(),
                self.failed.len()
            );
        }
        installed
    }

    fn forget(&mut self, path: &Path) {
        self.failed.retain(|failed, _| !failed.starts_with(path));
        if self.watcher.forget(path) {
            let now = std::time::Instant::now();
            for retry in self
                .failed
                .values_mut()
                .filter(|retry| retry.capacity_limited)
            {
                retry.next_attempt = now;
            }
        }
    }

    /// Overlap both generations of watches before stopping the previous writer.
    /// No integrity check or file scan is needed for this handoff.
    fn overlap(
        db_path: &Path,
        options: &IndexerOptions,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut watches = Self::new()?;
        let connection = open_raw(db_path)?;
        let active_db = main_db_path(&connection);
        let roots = normalized_roots(&options.roots);
        let remote = RemoteMounts::read(&roots);
        let mut add = |path: &Path| {
            if roots.iter().any(|r| path.starts_with(r))
                && !is_excluded_with(path, &options.exclude)
                && !is_db_or_sidecar(path, active_db.as_deref())
                && !remote.skips(path)
                && (options.hidden || !hidden_below(path, &roots))
            {
                watches.add(path, false);
            }
        };
        let mut saved = SavedDirectories::default();
        while let Some((path, _)) = saved.next(&connection)? {
            add(&path);
        }
        roots.iter().for_each(|root| add(root));
        Ok(watches)
    }
}

struct RunMode {
    force: bool,
    startup: bool,
    watches: Option<Watches>,
    control: Arc<Mutex<Option<Sender<WatcherMsg>>>>,
    pending_tags: Arc<Mutex<Option<Arc<TagBits>>>>,
}

struct WatchStop<'a> {
    stop: &'a AtomicBool,
    deadline: &'a mut Option<std::time::Instant>,
}

impl WatchStop<'_> {
    fn expired(&mut self) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            let deadline = self
                .deadline
                .get_or_insert_with(|| std::time::Instant::now() + Duration::from_millis(300));
            std::time::Instant::now() >= *deadline
        } else {
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_watch_paths(
    connection: &mut Connection,
    watches: &mut Watches,
    paths: &HashSet<PathBuf>,
    rescan: &HashSet<PathBuf>,
    reset: &HashSet<PathBuf>,
    roots: &[PathBuf],
    remote: &RemoteMounts,
    skip: &impl Fn(&Path) -> bool,
    tag_bits: &Arc<TagBits>,
    mut stopping: WatchStop<'_>,
) -> rusqlite::Result<Option<bool>> {
    let mut changed = false;
    let mut pending = Pending::new(tag_bits);
    let mut paths: Vec<_> = paths.iter().collect();
    paths.sort();
    for path in paths {
        if stopping.expired() {
            return Ok(None);
        }
        if reset.contains(path) {
            changed |= remove_under(connection, path, false, &[])? != 0;
        }
        if remote.is_mount_point(path) {
            continue;
        }
        let is_root = roots.iter().any(|r| r == path);
        let is_dir = std::fs::symlink_metadata(path)
            .and_then(|m| {
                if is_root && m.file_type().is_symlink() {
                    std::fs::metadata(path)
                } else {
                    Ok(m)
                }
            })
            .is_ok_and(|m| m.is_dir());
        if is_dir
            && (!watches.watcher.is_watching(path) || rescan.contains(path))
        {
            // A retry that fails again skips the walk; the first failure
            // still indexes the folder once, so it is searchable unwatched.
            let retrying = watches.failed.contains_key(path);
            watches.add(path, true);
            if retrying && watches.failed.contains_key(path) {
                pending.absorb_entry(path, is_root);
                continue;
            }
            let mut it = WalkDir::new(path)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| !skip(e.path()));
            while let Some(entry) = it.next() {
                if stopping.stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        if error.io_error().is_some_and(permission_denied) {
                            if let Some(path) = error.path() {
                                if let Ok(metadata) = std::fs::symlink_metadata(path) {
                                    if metadata.is_dir() {
                                        let mut signature = DirSignature::from(&metadata);
                                        signature.inaccessible = true;
                                        changed |=
                                            remove_tree(connection, path, false, &[], false)? != 0;
                                        save_directory(connection, path, signature)?;
                                    }
                                }
                            }
                        }
                        continue;
                    }
                };
                if remote.is_mount_point(entry.path()) {
                    pending.upserts.push((entry.path().to_path_buf(), EntryKind::Dir, 0, None, 0));
                    it.skip_current_dir();
                    continue;
                }
                if entry.file_type().is_dir() {
                    watches.add(entry.path(), false);
                    // Keep an older fingerprint on existing directories; a
                    // subsequent quick pass can reconcile any deleted children.
                }
                pending.absorb_entry(entry.path(), entry.path() == path && is_root);
                if pending.upserts.len() >= BATCH_SIZE {
                    changed |= apply_batch(connection, &pending)?;
                    pending = Pending::new(tag_bits);
                }
            }
        } else {
            if !is_dir {
                watches.forget(path);
            }
            pending.absorb_entry(path, is_root);
        }
    }
    if stopping.expired() {
        return Ok(None);
    }
    if !pending.is_empty() {
        changed |= apply_batch(connection, &pending)?;
    }
    Ok(Some(changed))
}

/// Brings the stored masks in line with `bits`, the map files are read with
/// from now on: a tag gone clears its bit and a tag moved to another bit takes
/// its files along, so a freed bit never lists another tag's files. Only
/// tagged rows are read, and nothing is written while the map is unchanged.
fn sync_tag_map(connection: &mut Connection, bits: &TagBits) -> rusqlite::Result<()> {
    let stored: HashMap<String, u8> = connection
        .prepare_cached("SELECT id, bit FROM tag_map")?
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, u8>(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if stored == *bits {
        return Ok(());
    }
    let transaction = connection.transaction()?;
    // The masks were written with the stored map; an index that has none
    // yet was written with this one (or the seven defaults it starts as).
    if !stored.is_empty() {
        let mut target = [None; 64];
        for (id, old) in &stored {
            if *old < 63 {
                if let Some(slot) = target.get_mut(usize::from(*old)) {
                    *slot = bits.get(id).copied().filter(|&b| b < 63);
                }
            }
        }
        let rows = transaction
            .prepare("SELECT id, tags FROM entries WHERE tags != 0")?
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? as u64)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut update = transaction.prepare("UPDATE entries SET tags=?2 WHERE id=?1")?;
        for (id, mask) in rows {
            let moved = (0..63usize)
                .filter(|bit| mask & (1 << bit) != 0)
                .filter_map(|bit| target[bit])
                .fold(0u64, |acc, bit| acc | 1 << bit);
            if moved != mask {
                update.execute(params![id, moved as i64])?;
            }
        }
    }
    transaction.execute("DELETE FROM tag_map", [])?;
    {
        let mut insert = transaction.prepare("INSERT INTO tag_map(id, bit) VALUES(?1, ?2)")?;
        for (id, bit) in bits {
            if *bit < 63 {
                insert.execute(params![id, bit])?;
            }
        }
    }
    transaction.commit()
}

fn normalize_excludes(extra: &[String]) -> Vec<String> {
    let mut rules: Vec<String> = extra
        .iter()
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    rules.sort();
    rules.dedup();
    rules
}

fn load_stored_excludes(connection: &Connection) -> rusqlite::Result<Option<Vec<String>>> {
    connection
        .query_row("SELECT value FROM index_meta WHERE key='exclude'", [], |r| r.get::<_, String>(0))
        .optional()
        .map(|opt| {
            opt.map(|raw| {
                raw.lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
        })
}

fn save_stored_excludes(connection: &Connection, rules: &[String]) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT OR REPLACE INTO index_meta(key, value) VALUES('exclude', ?1)",
        [rules.join("\n")],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_indexer(
    db_path: &Path,
    options: &IndexerOptions,
    stop: &AtomicBool,
    events: &Sender<IndexEvent>,
    repaint: &impl Fn(),
    interested: &AtomicBool,
    watched_size_roots: &Mutex<Vec<PathBuf>>,
    mode: RunMode,
) -> Result<(), Box<dyn std::error::Error>> {
    // The tag map can change while this runs; everything below reads it here.
    let mut options = options.clone();
    let control_slot = mode.control;
    let pending_tags = mode.pending_tags;
    if mode.startup {
        cleanup_generations(db_path)?;
    }
    let recovering = Cell::new(false);
    // A marker survives SIGKILL; clearing a SQLite field on every open would
    // force persistent database writes even on a completely unchanged tree.
    let running = sidecar(db_path, ".running");
    let interrupted = running.exists();
    let absent = std::fs::symlink_metadata(db_path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    let opened = std::time::Instant::now();
    let (mut connection, mut fresh) = open_index(db_path, mode.force)?;
    std::fs::write(&running, b"running")?;
    // Stopped before anything was written: the marker goes back to how it was.
    let unmark = || if !interrupted { let _ = std::fs::remove_file(&running); };
    if stop.load(Ordering::Relaxed) {
        unmark();
        return Ok(());
    }
    let read_meta = |conn: &mut Connection, bits: &TagBits| -> rusqlite::Result<(i64, bool, Option<Vec<String>>)> {
        sync_tag_map(conn, bits)?;
        let clean_at: i64 = conn.query_row("SELECT clean_shutdown_at FROM scan_state WHERE id=1", [], |r| r.get(0))?;
        let old_hidden: bool = conn.query_row("SELECT hidden FROM index_state WHERE id=1", [], |r| r.get(0))?;
        let stored_excludes = load_stored_excludes(conn)?;
        Ok((clean_at, old_hidden, stored_excludes))
    };
    if !fresh {
        let saved = match connection.query_row(
            "SELECT total,complete FROM index_state WHERE id=1",
            [],
            |r| Ok((r.get::<_, usize>(0)?, r.get::<_, bool>(1)?)),
        ) {
            Ok(saved) => Some(saved),
            Err(error) if corrupt(&error) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(saved) = saved {
            if saved.1 {
                let _ = events.send(IndexEvent::Ready { total: saved.0 });
                repaint();
            }
            fresh = !saved.1
                || (mode.startup
                    && (interrupted || !certified_database(&connection, db_path))
                    && match healthy(&connection, stop) {
                        Ok(ok) => !ok,
                        // Stopped mid-check: nothing was judged or written.
                        Err(_) if stop.load(Ordering::Relaxed) => {
                            unmark();
                            return Ok(());
                        }
                        Err(error) if corrupt(&error) => true,
                        Err(error) => return Err(error.into()),
                    });
        } else {
            fresh = true;
        }
        if fresh {
            connection = rebuild_schema(db_path, connection)?;
        }
    }
    let (clean_at, old_hidden, stored_excludes) = match read_meta(&mut connection, &options.tag_bits) {
        Ok(meta) => meta,
        Err(error) if corrupt(&error) => {
            connection = discard_corrupt(db_path, connection)?;
            fresh = true;
            read_meta(&mut connection, &options.tag_bits)?
        }
        Err(error) => return Err(error.into()),
    };
    if fresh {
        let _ = events.send(IndexEvent::Started {
            fresh: absent && !mode.force,
        });
        repaint();
    }
    qk_core::to_stderr!(
        "Quack index open/health: {:.3}s",
        opened.elapsed().as_secs_f64()
    );
    let roots = normalized_roots(&options.roots);
    // Reread each minute: a drive mounted after start is skipped from then on.
    let remote = std::cell::RefCell::new(RemoteMounts::read(&roots));
    let active_db = std::cell::RefCell::new(main_db_path(&connection));
    let compiled_excludes = CompiledExcludes::new(&options.exclude);
    let skip = |path: &Path| {
        compiled_excludes.matches(path)
            || is_db_or_sidecar(path, Some(db_path))
            || is_db_or_sidecar(path, active_db.borrow().as_deref())
            || remote.borrow().skips(path)
            || !roots.iter().any(|r| path.starts_with(r))
            || (!options.hidden && hidden_below(path, &roots))
    };
    let handoff_gap = !mode.startup && mode.watches.is_none();
    let mut watches = match mode.watches {
        Some(watches) => watches,
        None => Watches::new()?,
    };
    *control_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(watches.tx.clone());
    struct ClearControl(Arc<Mutex<Option<Sender<WatcherMsg>>>>);
    impl Drop for ClearControl {
        fn drop(&mut self) {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
    let _clear_control = ClearControl(control_slot.clone());
    let current_excludes = normalize_excludes(&options.exclude);
    let excludes_loosened = stored_excludes
        .as_deref()
        .is_some_and(|prev| prev.iter().any(|rule| !current_excludes.contains(rule)));
    let excludes_tightened = stored_excludes
        .as_deref()
        .is_some_and(|prev| current_excludes.iter().any(|rule| !prev.contains(rule)));
    let quick = !fresh
        && !interrupted
        && !handoff_gap
        && clean_at != 0
        && old_hidden == options.hidden
        && !excludes_loosened;
    let total = if quick {
        reconcile_quick(&mut connection, &options, stop, |path| {
            watches.add(path, false)
        })?
        .map(|(mut total, stats)| {
            if excludes_tightened && !stop.load(Ordering::Relaxed) {
                if let Ok(pruned) = prune_newly_excluded(&mut connection, &compiled_excludes, &roots) {
                    if pruned > 0 {
                        total = connection
                            .query_row("SELECT total FROM index_state WHERE id=1", [], |r| r.get(0))
                            .unwrap_or(total);
                    }
                }
            }
            qk_core::to_stderr!(
                "Quack index quick: directories={} reread={} files={} database_changes={} setup_s={:.6} walk_s={:.6}",
                stats.directories, stats.reread, stats.files, stats.database_changes,
                stats.setup_time.as_secs_f64(), stats.walk_time.as_secs_f64()
            );
            total
        })
    } else {
        background_reconcile(
            &mut connection,
            &mut watches,
            &options,
            stop,
            fresh,
            |scanned| scan_progress(events, repaint, scanned),
        )?
    };
    let Some(total) = total else {
        finish_stopped(&connection, db_path, false)?;
        return Ok(());
    };
    save_stored_excludes(&connection, &current_excludes)?;
    if !stop.load(Ordering::Relaxed) && !migrate_incremental_vacuum(&mut connection)? {
        let _ = maybe_incremental_vacuum(&connection, 4096)?;
    }
    qk_core::to_stderr!(
        "Quack index watches: count={} install_s={:.6} failed={}",
        watches.watcher.len(),
        watches.install_time.as_secs_f64(),
        watches.failed.len()
    );
    let mut connection = reopen_after_scan(connection, db_path)?;
    let _ = events.send(IndexEvent::Ready { total });
    repaint();
    let mut retry = HashSet::new();
    let mut rescan = HashSet::new();
    let mut reset = HashSet::new();
    let mut touched = HashSet::new();
    let mut sound = true;
    let mut db_failed = false;
    let mut rebuild_needed = false;
    let mut rebuild_attempted = false;
    let mut shutdown_deadline = None;
    let mut daily_check = std::time::Instant::now() + Duration::from_secs(1);
    loop {
        if let Some(bits) = pending_tags.lock().unwrap_or_else(|e| e.into_inner()).take() {
            sync_tag_map(&mut connection, &bits)?;
            options.tag_bits = bits;
        }
        let stopping = stop.load(Ordering::Relaxed);
        if stopping && rebuild_needed {
            return Ok(());
        }
        if stopping {
            let deadline = *shutdown_deadline
                .get_or_insert_with(|| std::time::Instant::now() + Duration::from_millis(300));
            if std::time::Instant::now() >= deadline {
                finish_stopped(&connection, db_path, db_failed)?;
                return Ok(());
            }
        }
        if rebuild_needed && !stopping {
            if rebuild_attempted {
                return Err("index corrupted again after recovery".into());
            }
            rebuild_attempted = true;
            rebuild_needed = false;
            connection = discard_corrupt(db_path, connection)?;
            *active_db.borrow_mut() = main_db_path(&connection);
            sync_tag_map(&mut connection, &options.tag_bits)?;
            let _ = events.send(IndexEvent::Started { fresh: false });
            repaint();
            let Some(total) = background_reconcile(
                &mut connection,
                &mut watches,
                &options,
                stop,
                true,
                |scanned| scan_progress(events, repaint, scanned),
            )?
            else {
                finish_stopped(&connection, db_path, db_failed)?;
                return Ok(());
            };
            save_stored_excludes(&connection, &current_excludes)?;
            connection = reopen_after_scan(connection, db_path)?;
            *active_db.borrow_mut() = main_db_path(&connection);
            let _ = events.send(IndexEvent::Ready { total });
            repaint();
            recovering.set(false);
            retry.clear();
            rescan.clear();
            reset.clear();
        }
        let mut first = Vec::new();
        let mut wake_stop = false;
        let mut pending_bits: Option<Arc<TagBits>> = None;
        if stopping {
            loop {
                match watches.rx.try_recv() {
                    Ok(WatcherMsg::Queue(read)) => {
                        first = watches.changes(&read);
                        if !first.is_empty() {
                            break;
                        }
                    }
                    Ok(WatcherMsg::Fs(event)) => {
                        first = vec![event];
                        break;
                    }
                    Ok(WatcherMsg::TagBits(bits)) => pending_bits = Some(bits),
                    Ok(WatcherMsg::Stop) => {}
                    Err(_) => break,
                }
            }
        } else {
            let now = std::time::Instant::now();
            let mut next_deadline = daily_check;
            for retry_entry in watches.failed.values() {
                if retry_entry.next_attempt < next_deadline {
                    next_deadline = retry_entry.next_attempt;
                }
            }
            let wait = next_deadline.saturating_duration_since(now);
            match watches.rx.recv_timeout(wait) {
                Ok(WatcherMsg::Queue(read)) => first = watches.changes(&read),
                Ok(WatcherMsg::Fs(event)) => first = vec![event],
                Ok(WatcherMsg::TagBits(bits)) => pending_bits = Some(bits),
                Ok(WatcherMsg::Stop) => wake_stop = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
        if let Some(bits) = pending_bits.take() {
            sync_tag_map(&mut connection, &bits)?;
            options.tag_bits = bits;
            if first.is_empty() && !wake_stop && !stop.load(Ordering::Relaxed) {
                continue;
            }
        }
        let stopping = stopping || wake_stop || stop.load(Ordering::Relaxed);
        if stopping && first.is_empty() && retry.is_empty() {
            if sound && watches.sound && watches.failed.is_empty() && !rebuild_needed {
                finish_clean(&connection, db_path)?;
            } else {
                finish_stopped(&connection, db_path, db_failed || rebuild_needed)?;
            }
            return Ok(());
        }
        let check_daily = !stopping && std::time::Instant::now() >= daily_check;
        if check_daily {
            *remote.borrow_mut() = RemoteMounts::read(&roots);
            daily_check = std::time::Instant::now() + Duration::from_secs(60);
        }
        let due = if check_daily {
            match full_scan_due(&connection) {
                Ok(due) => due,
                Err(error) => {
                    db_failed = true;
                    rebuild_needed |= corrupt(&error);
                    report_index_error(events, repaint, &recovering, error);
                    false
                }
            }
        } else {
            false
        };
        if due {
            match background_reconcile(&mut connection, &mut watches, &options, stop, false, |_| {})
            {
                Ok(Some(total)) => {
                    let _ = connection.execute_batch(
                        "INSERT INTO entries_fts(entries_fts, rank) VALUES('merge', 16);",
                    );
                    let _ = maybe_incremental_vacuum(&connection, 4096);
                    let _ = events.send(IndexEvent::Ready { total });
                    repaint();
                    recovering.set(false);
                }
                Ok(None) => {
                    finish_stopped(&connection, db_path, db_failed)?;
                    return Ok(());
                }
                Err(e) => {
                    sound = false;
                    db_failed = true;
                    rebuild_needed |= corrupt(&e);
                    report_index_error(events, repaint, &recovering, e);
                }
            }
        }
        // A failed installation stays pending even without another OS event.
        if !stopping {
            let installed = watches.retry_failed();
            retry.extend(installed.iter().cloned());
            rescan.extend(installed.iter().cloned());
            reset.extend(installed);
        }
        if first.is_empty() && retry.is_empty() && !recovering.get() {
            continue;
        }
        let mut invalidated = HashSet::new();
        let mut replaced = HashSet::new();
        let mut absorb = |event: notify::Result<notify::Event>| {
            if event.as_ref().is_ok_and(|event| event.need_rescan()) {
                let event = event.as_ref().unwrap();
                let affected: Vec<_> = roots.iter().filter(|root| event.paths.is_empty()
                    || event.paths.iter().any(|path| path.starts_with(root) || root.starts_with(path))).cloned().collect();
                let wake = should_repaint(interested, watched_size_roots, &affected);
                let _ = events.send(IndexEvent::Rescan(affected));
                if wake {
                    repaint();
                }
                sound = false;
                report_index_error(
                    events,
                    repaint,
                    &recovering,
                    "filesystem watcher lost events; full scan required at next startup",
                );
            }
            match event {
                Ok(event) if !matches!(event.kind, notify::EventKind::Access(_)) => {
                    // Size caches include names the search index intentionally
                    // skips (target, .git, ...), and in-place writes may leave
                    // indexed size/mtime unchanged. Preserve ALL event paths.
                    touched.extend(event.paths.iter().cloned());
                    if matches!(event.kind, notify::EventKind::Create(_) | notify::EventKind::Remove(_)
                        | notify::EventKind::Modify(notify::event::ModifyKind::Name(_) | notify::event::ModifyKind::Metadata(_))) {
                        replaced.extend(event.paths.iter().cloned());
                    }
                    let removed = matches!(
                        event.kind,
                        notify::EventKind::Remove(_)
                            | notify::EventKind::Modify(notify::event::ModifyKind::Name(
                                notify::event::RenameMode::From | notify::event::RenameMode::Both
                            ))
                    );
                    let appeared = matches!(
                        event.kind,
                        notify::EventKind::Create(_)
                            | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                    );
                    for path in event.paths.into_iter().filter(|p| !skip(p)) {
                        if removed {
                            invalidated.insert(path.clone());
                        }
                        if appeared {
                            rescan.insert(path.clone());
                        }
                        retry.insert(path);
                    }
                }
                Err(e) => {
                    sound = false;
                    report_index_error(events, repaint, &recovering, e);
                }
                _ => {}
            }
        };
        first.into_iter().for_each(&mut absorb);
        let until = std::time::Instant::now() + Duration::from_millis(300);
        while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
            if stop.load(Ordering::Relaxed) {
                let deadline = *shutdown_deadline
                    .get_or_insert_with(|| std::time::Instant::now() + Duration::from_millis(300));
                if std::time::Instant::now() >= deadline {
                    finish_stopped(&connection, db_path, db_failed)?;
                    return Ok(());
                }
                match watches.rx.try_recv() {
                    Ok(WatcherMsg::Queue(read)) => {
                        watches.changes(&read).into_iter().for_each(&mut absorb);
                    }
                    Ok(WatcherMsg::Fs(event)) => absorb(event),
                    Ok(WatcherMsg::TagBits(bits)) => {
                        *pending_tags.lock().unwrap_or_else(|e| e.into_inner()) = Some(bits);
                    }
                    Ok(WatcherMsg::Stop) => break,
                    Err(_) => break,
                }
                continue;
            }
            match watches.rx.recv_timeout(left) {
                Ok(WatcherMsg::Queue(read)) => {
                    watches.changes(&read).into_iter().for_each(&mut absorb);
                }
                Ok(WatcherMsg::Fs(event)) => absorb(event),
                Ok(WatcherMsg::TagBits(bits)) => {
                    *pending_tags.lock().unwrap_or_else(|e| e.into_inner()) = Some(bits);
                }
                Ok(WatcherMsg::Stop) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if !replaced.is_empty() {
            let paths: Vec<_> = replaced.into_iter().collect();
            let wake = should_repaint(interested, watched_size_roots, &paths);
            let _ = events.send(IndexEvent::Rescan(paths));
            if wake {
                repaint();
            }
        }
        for path in invalidated {
            watches.forget(&path);
            retry.retain(|pending| pending == &path || !pending.starts_with(&path));
            rescan.retain(|pending| !pending.starts_with(&path));
            // A rename/create in this batch still needs the replacement walk.
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                rescan.insert(path.clone());
            }
            reset.insert(path);
        }
        if rebuild_needed {
            size_fallback(events, repaint, interested, watched_size_roots, &mut touched);
            continue;
        }
        // A tag created a moment ago may already be on the files of this
        // batch: take the newest map right before reading them.
        if let Some(bits) = pending_tags.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if let Err(error) = sync_tag_map(&mut connection, &bits) {
                size_fallback(events, repaint, interested, watched_size_roots, &mut touched);
                return Err(error.into());
            }
            options.tag_bits = bits;
        }
        let remote_now = remote.borrow();
        match apply_watch_paths(
            &mut connection,
            &mut watches,
            &retry,
            &rescan,
            &reset,
            &roots,
            &remote_now,
            &skip,
            &options.tag_bits,
            WatchStop {
                stop,
                deadline: &mut shutdown_deadline,
            },
        ) {
            Ok(None) => {
                finish_stopped(&connection, db_path, db_failed)?;
                return Ok(());
            }
            Ok(Some(changed)) => {
                if recovering.get() {
                    let total = match connection.query_row(
                        "SELECT total FROM index_state WHERE id=1",
                        [],
                        |r| r.get(0),
                    ) {
                        Ok(total) => total,
                        Err(error) => {
                            size_fallback(events, repaint, interested, watched_size_roots, &mut touched);
                            db_failed = true;
                            rebuild_needed |= corrupt(&error);
                            report_index_error(events, repaint, &recovering, error);
                            if stopping {
                                return Ok(());
                            }
                            continue;
                        }
                    };
                    let _ = events.send(IndexEvent::Ready { total });
                    repaint();
                    recovering.set(false);
                }
                if changed || !touched.is_empty() {
                    touched.extend(retry.iter().cloned());
                    let paths: Vec<_> = touched.drain().collect();
                    let wake = should_repaint(interested, watched_size_roots, &paths);
                    let _ = events.send(IndexEvent::Updated(paths));
                    if wake {
                        repaint();
                    }
                }
                retry.clear();
                rescan.clear();
                reset.clear();
            }
            Err(e) => {
                size_fallback(events, repaint, interested, watched_size_roots, &mut touched);
                // Preserve the paths and retry on the next batch, even if no
                // further filesystem event arrives after a transient BUSY/FULL.
                db_failed = true;
                rebuild_needed |= corrupt(&e);
                report_index_error(events, repaint, &recovering, e);
                if stopping {
                    return Ok(());
                }
            }
        }
    }
}

/// Whether a name below one of the roots starts with a dot. The roots'
/// own path may hold dots: only what comes after it counts.
pub fn hidden_below(path: &Path, roots: &[PathBuf]) -> bool {
    let Some(rest) = roots
        .iter()
        .filter_map(|root| path.strip_prefix(root).ok())
        .min_by_key(|r| r.as_os_str().len())
    else {
        return false;
    };
    rest.components()
        .any(|part| part.as_os_str().as_bytes().first() == Some(&b'.'))
}

/// Folders never indexed, wherever they are (and never searched inside).
pub const EXCLUDED_NAMES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".cache",
    "__pycache__",
    ".venv",
    "venv",
    ".rustup",
    ".pub-cache",
    ".dartServer",
    ".gradle",
    ".npm",
    ".pnpm-store",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    ".terraform",
    "Cache",
    "Code Cache",
    "GPUCache",
    "CachedData",
];

/// Relative path suffixes never indexed and never searched inside.
pub const EXCLUDED_SUFFIXES: &[&str] = &[
    ".local/share/Trash",
    ".local/share/quack",
    ".cargo/registry",
    ".cargo/git",
    ".local/share/flatpak",
    ".local/share/Steam",
    ".local/share/pnpm",
    ".local/share/android-sdk",
    ".local/share/containers",
    ".local/lib",
    ".mozilla",
    ".zen",
    ".config/google-chrome",
    ".config/chromium",
    ".config/Code/Cache",
    ".hermes/cache",
    ".android/avd",
    ".var/app",
];

/// Pre-parsed exclusion rules for fast repeated matching during walks/watching.
struct CompiledExcludes {
    prefixes: Vec<PathBuf>,
    suffixes: Vec<PathBuf>,
    names: Vec<OsString>,
}

impl CompiledExcludes {
    fn new(extra: &[String]) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut prefixes = Vec::new();
        let mut suffixes = Vec::new();
        let mut names = Vec::new();
        for raw in extra {
            let rule = raw.trim().trim_end_matches('/');
            if rule.is_empty() {
                continue;
            }
            if rule.starts_with('/') {
                prefixes.push(PathBuf::from(rule));
            } else if let Some(rest) = rule.strip_prefix("~/").or_else(|| (rule == "~").then_some("")) {
                if let Some(h) = &home {
                    prefixes.push(if rest.is_empty() { h.clone() } else { h.join(rest) });
                }
            } else if rule.contains('/') {
                suffixes.push(PathBuf::from(rule));
            } else {
                names.push(OsString::from(rule));
            }
        }
        Self { prefixes, suffixes, names }
    }

    fn matches(&self, path: &Path) -> bool {
        if ["/proc", "/sys", "/dev"]
            .iter()
            .any(|p| path.starts_with(p))
            || (path.starts_with("/run") && !path.starts_with("/run/media"))
        {
            return true;
        }
        if path
            .components()
            .any(|part| EXCLUDED_NAMES.iter().any(|name| part.as_os_str() == *name))
            || path
                .ancestors()
                .any(|part| EXCLUDED_SUFFIXES.iter().any(|suffix| part.ends_with(suffix)))
        {
            return true;
        }
        if self.prefixes.iter().any(|p| path == p || path.starts_with(p)) {
            return true;
        }
        if !self.suffixes.is_empty()
            && path
                .ancestors()
                .any(|part| self.suffixes.iter().any(|suffix| part.ends_with(suffix)))
        {
            return true;
        }
        if !self.names.is_empty()
            && path
                .components()
                .any(|part| self.names.iter().any(|name| part.as_os_str() == name.as_os_str()))
        {
            return true;
        }
        false
    }
}

fn prune_newly_excluded(
    connection: &mut Connection,
    excludes: &CompiledExcludes,
    roots: &[PathBuf],
) -> rusqlite::Result<usize> {
    let mut to_remove = Vec::new();
    {
        let mut stmt = connection.prepare_cached("SELECT path FROM entries")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let bytes: Vec<u8> = row.get(0)?;
            let path = bytes_path(&bytes);
            if roots.iter().any(|r| path.starts_with(r)) && excludes.matches(&path) {
                to_remove.push(path);
            }
        }
    }
    if to_remove.is_empty() {
        return Ok(0);
    }
    let tx = connection.transaction()?;
    for path in &to_remove {
        tx.execute("DELETE FROM entries WHERE path=?1", params![path_bytes(path)])?;
    }
    let total: usize = tx.query_row("SELECT count(*) FROM entries", [], |r| r.get(0))?;
    tx.execute("UPDATE index_state SET total=?1 WHERE id=1", params![total])?;
    tx.commit()?;
    Ok(to_remove.len())
}

pub fn is_excluded(path: &Path) -> bool {
    is_excluded_with(path, &[])
}

pub fn is_excluded_with(path: &Path, extra: &[String]) -> bool {
    CompiledExcludes::new(extra).matches(path)
}

/// Network drives mounted inside the roots. Listing one asks the remote, a
/// folder per request (a cloud drive takes hours), and inotify never hears
/// what changes there. The drive's own folder stays indexed, not what is in
/// it. A root on such a drive, or below one, is still indexed: only a drive
/// met while walking a root is skipped.
#[derive(Debug, Default)]
struct RemoteMounts {
    /// Mount points strictly inside a root, as the walk spells them.
    points: Vec<PathBuf>,
}

impl RemoteMounts {
    #[cfg(test)]
    fn empty() -> Self {
        Self { points: Vec::new() }
    }

    fn read(roots: &[PathBuf]) -> Self {
        let canonical: Vec<Option<PathBuf>> = roots.iter().map(|root| std::fs::canonicalize(root).ok()).collect();
        Self::parse(&std::fs::read("/proc/self/mounts").unwrap_or_default(), roots, &canonical)
    }

    /// `canonical[i]` is `roots[i]` with its links resolved: /proc names the
    /// real path, the walk the configured one.
    fn parse(table: &[u8], roots: &[PathBuf], canonical: &[Option<PathBuf>]) -> Self {
        let mut points: Vec<PathBuf> = Vec::new();
        for line in table.split(|&b| b == b'\n') {
            let mut fields = line.split(|&b| b == b' ');
            let (Some(_), Some(point), Some(kind)) = (fields.next(), fields.next(), fields.next()) else { continue };
            if !qk_core::disks::network_fs(kind) {
                continue;
            }
            let point = PathBuf::from(std::ffi::OsString::from_vec(qk_core::disks::unescape_mount(point)));
            for (root, real) in roots.iter().zip(canonical) {
                for base in std::iter::once(root).chain(real.iter().filter(|real| *real != root)) {
                    if let Ok(rest) = point.strip_prefix(base) {
                        if !rest.as_os_str().is_empty() {
                            points.push(root.join(rest));
                        }
                    }
                }
            }
        }
        points.sort();
        points.dedup();
        Self { points }
    }

    fn skips(&self, path: &Path) -> bool {
        self.points.iter().any(|point| path != point && path.starts_with(point))
    }

    fn is_mount_point(&self, path: &Path) -> bool {
        self.points.iter().any(|point| point == path)
    }

    /// Rows a walk into a drive left behind, before it was skipped.
    fn forget(&self, connection: &mut Connection) -> rusqlite::Result<()> {
        for point in &self.points {
            remove_tree(connection, point, false, &[], false)?;
        }
        Ok(())
    }
}


#[cfg(test)]
mod tests;
