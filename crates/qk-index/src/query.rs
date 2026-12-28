//! Index query types and read-only SQLite/FTS5 reader.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use qk_core::EntryKind;
use rusqlite::{params, params_from_iter, types::Value, Connection};

use crate::schema::{bytes_path, from_epoch, int_to_kind, open_raw, sql_io};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexHit {
    pub path: PathBuf,
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

/// What kind of file a search keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KindFilter {
    Folders,
    Images,
    Videos,
    Audio,
    Documents,
    Archives,
}

impl KindFilter {
    pub const ALL: [KindFilter; 6] =
        [Self::Folders, Self::Images, Self::Videos, Self::Audio, Self::Documents, Self::Archives];

    pub fn label(self) -> &'static str {
        match self {
            Self::Folders => tr!("Folders", "Pastas"),
            Self::Images => tr!("Images", "Imagens"),
            Self::Videos => tr!("Videos", "Vídeos"),
            Self::Audio => tr!("Audio", "Áudio"),
            Self::Documents => tr!("Documents", "Documentos"),
            Self::Archives => tr!("Archives", "Compactados"),
        }
    }

    /// The extensions (lowercase, no dot) of this kind; empty for folders.
    pub(crate) fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Folders => &[],
            Self::Images => &["png", "jpg", "jpeg", "gif", "webp", "avif", "heic", "bmp", "tif", "tiff", "svg", "ico", "raw", "cr2", "nef", "dng"],
            Self::Videos => qk_core::format::VIDEO_EXTS,
            Self::Audio => qk_core::format::AUDIO_EXTS,
            Self::Documents => &["pdf", "txt", "md", "doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "csv", "ppt", "pptx", "odp", "epub", "tex"],
            Self::Archives => &["zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst", "tgz", "iso"],
        }
    }
}

/// What a search keeps besides the name: a kind, a date, a size, a tag bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchFilter {
    pub kind: Option<KindFilter>,
    /// Modified at or after this.
    pub since: Option<SystemTime>,
    /// Bytes, both ends included.
    pub size: Option<(u64, u64)>,
    /// Require this tag bit (0..63) to be set on `tags`.
    pub tag_bit: Option<u8>,
}

impl SearchFilter {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The same test as the query, for hits that do not come from the index.
    pub fn accepts(&self, path: &Path, kind: EntryKind, size: u64, mtime: Option<SystemTime>) -> bool {
        self.accepts_with_tags(path, kind, size, mtime, None)
    }

    /// Same as [`Self::accepts`], also checking `tag_bit` against `tag_mask` when set.
    pub fn accepts_with_tags(
        &self,
        path: &Path,
        kind: EntryKind,
        size: u64,
        mtime: Option<SystemTime>,
        tag_mask: Option<u64>,
    ) -> bool {
        let kind_ok = match self.kind {
            None => true,
            Some(KindFilter::Folders) => kind == EntryKind::Dir,
            Some(filter) => {
                kind != EntryKind::Dir
                    && path
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_lowercase())
                        .is_some_and(|e| filter.extensions().contains(&e.as_str()))
            }
        };
        let since_ok = self.since.is_none_or(|since| mtime.is_some_and(|m| m >= since));
        let size_ok = self.size.is_none_or(|(low, high)| kind != EntryKind::Dir && (low..=high).contains(&size));
        let tag_ok = match self.tag_bit {
            None => true,
            Some(bit) if bit >= 63 => false,
            Some(bit) => tag_mask.is_some_and(|mask| (mask & (1u64 << bit)) != 0),
        };
        kind_ok && since_ok && size_ok && tag_ok
    }

    /// The filter as SQL over `entries` aliased `alias`; only constants of
    /// this module go into it, never the user's text.
    fn sql(&self, alias: &str) -> String {
        let mut clauses = String::new();
        match self.kind {
            None => {}
            Some(KindFilter::Folders) => clauses.push_str(&format!(" AND {alias}kind = 0")),
            Some(filter) => {
                let list: Vec<String> = filter.extensions().iter().map(|e| format!("'{e}'")).collect();
                clauses.push_str(&format!(" AND {alias}kind != 0 AND {alias}ext IN ({})", list.join(",")));
            }
        }
        if let Some(since) = self.since {
            let secs = since.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            clauses.push_str(&format!(" AND {alias}mtime >= {secs}"));
        }
        if let Some((low, high)) = self.size {
            let high = high.min(i64::MAX as u64);
            clauses.push_str(&format!(" AND {alias}kind != 0 AND coalesce({alias}size,0) BETWEEN {low} AND {high}"));
        }
        if let Some(bit) = self.tag_bit {
            if bit < 63 {
                clauses.push_str(&format!(" AND ({alias}tags & {}) != 0", 1i64 << bit));
            } else {
                clauses.push_str(" AND 0");
            }
        }
        clauses
    }
}


/// Read handle shared with the UI. WAL allows readers while the indexer writes.
#[derive(Clone)]
pub struct IndexReader {
    connection: Arc<Mutex<ReaderDb>>,
    path: Arc<PathBuf>,
    #[cfg(test)]
    pub(crate) fts_error_logged: Arc<AtomicBool>,
    #[cfg(not(test))]
    fts_error_logged: Arc<AtomicBool>,
}

pub(crate) struct ReaderDb {
    connection: Connection,
    inode: u64,
}

impl std::ops::Deref for ReaderDb {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.connection
    }
}

fn open_reader_raw(path: &Path) -> rusqlite::Result<Connection> {
    use rusqlite::OpenFlags;
    match Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => {
            conn.busy_timeout(std::time::Duration::from_secs(5))?;
            conn.execute_batch("PRAGMA query_only=ON;")?;
            Ok(conn)
        }
        Err(rusqlite::Error::SqliteFailure(err, _))
            if matches!(
                err.code,
                rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::CannotOpen
            ) =>
        {
            let conn = open_raw(path)?;
            conn.execute_batch("PRAGMA query_only=ON;")?;
            Ok(conn)
        }
        Err(err) => Err(err),
    }
}

impl IndexReader {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        // Do not create a placeholder file ahead of the writer: file absence
        // is the first-run signal. Until it exists, searches stay empty in RAM.
        let (connection, inode) = match std::fs::metadata(path) {
            Ok(metadata) => (open_reader_raw(path)?, metadata.ino()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (Connection::open_in_memory()?, 0)
            }
            Err(error) => return Err(sql_io(error)),
        };
        Ok(Self {
            connection: Arc::new(Mutex::new(ReaderDb { connection, inode })),
            path: Arc::new(path.to_path_buf()),
            fts_error_logged: Arc::new(AtomicBool::new(false)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ReaderDb> {
        let mut guard = self.connection.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(metadata) = std::fs::metadata(self.path.as_path()) {
            if metadata.ino() != guard.inode {
                if let Ok(connection) = open_reader_raw(&self.path) {
                    *guard = ReaderDb {
                        connection,
                        inode: metadata.ino(),
                    };
                }
            }
        }
        guard
    }

    pub fn count(&self) -> i64 {
        let guard = self.lock();
        guard
            .query_row("SELECT count(*) FROM entries", [], |row| row.get(0))
            .unwrap_or(0)
    }

    /// Entries stored below `dir`, at any depth.
    pub fn count_under(&self, dir: &Path) -> i64 {
        let (low, high) = path_range(Some(dir));
        let guard = self.lock();
        guard
            .query_row(
                "SELECT count(*) FROM entries WHERE path >= ?1 AND path < ?2",
                params![low, high],
                |row| row.get(0),
            )
            .unwrap_or(0)
    }

    /// Search by name, ranked by FTS relevance and capped at `limit`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<IndexHit> {
        self.search_in(query, limit, None)
    }

    /// Search by name inside `under` only (any depth), or everywhere.
    pub fn search_in(&self, query: &str, limit: usize, under: Option<&Path>) -> Vec<IndexHit> {
        self.search_filtered(query, limit, under, &SearchFilter::default())
    }

    /// [`Self::search_filtered`] also requiring one of `exts` (lowercase, no dot) when non-empty.
    pub fn search_filtered_exts(
        &self,
        query: &str,
        exts: &[String],
        limit: usize,
        under: Option<&Path>,
        filter: &SearchFilter,
    ) -> Vec<IndexHit> {
        if exts.is_empty() {
            return self.search_filtered(query, limit, under, filter);
        }
        let (low, high) = path_range(under);
        let trimmed = query.trim();
        let guard = self.lock();
        let placeholders = std::iter::repeat_n("?", exts.len()).collect::<Vec<_>>().join(",");
        let mut hits = Vec::new();
        if trimmed.is_empty() {
            let sql = format!(
                "SELECT path, name, kind, coalesce(size,0), coalesce(mtime,0)
                 FROM entries WHERE path >= ? AND path < ? AND kind != 0 AND ext IN ({placeholders}){}
                 ORDER BY mtime DESC LIMIT ?",
                filter.sql(""),
            );
            let mut bind: Vec<Value> = vec![Value::Blob(low), Value::Blob(high)];
            bind.extend(exts.iter().map(|e| Value::Text(e.to_ascii_lowercase())));
            bind.push(Value::Integer(limit as i64));
            if let Ok(mut statement) = guard.prepare(&sql) {
                if let Ok(rows) = statement.query_map(params_from_iter(bind), |row| {
                    let path: Vec<u8> = row.get(0)?;
                    let name: String = row.get(1)?;
                    let kind: i64 = row.get(2)?;
                    let size: i64 = row.get(3)?;
                    let mtime: i64 = row.get(4)?;
                    Ok(IndexHit {
                        path: bytes_path(&path),
                        name,
                        kind: int_to_kind(kind),
                        size: size.max(0) as u64,
                        mtime: from_epoch(mtime),
                    })
                }) {
                    hits.extend(rows.flatten());
                }
            }
            return hits;
        }
        let fts_query = fts_sanitize(trimmed);
        if !fts_query.is_empty() {
            let sql = format!(
                "SELECT e.path, e.name, e.kind, coalesce(e.size,0), coalesce(e.mtime,0)
                 FROM entries_fts f JOIN entries e ON e.id = f.rowid
                 WHERE entries_fts MATCH ? AND e.path >= ? AND e.path < ? AND e.kind != 0 AND e.ext IN ({placeholders}){}
                 ORDER BY rank LIMIT ?",
                filter.sql("e."),
            );
            let mut bind: Vec<Value> = vec![Value::Text(fts_query), Value::Blob(low.clone()), Value::Blob(high.clone())];
            bind.extend(exts.iter().map(|e| Value::Text(e.to_ascii_lowercase())));
            bind.push(Value::Integer(limit as i64));
            let result = (|| -> rusqlite::Result<Vec<IndexHit>> {
                let mut statement = guard.prepare(&sql)?;
                let rows = statement.query_map(params_from_iter(bind), |row| {
                    let path: Vec<u8> = row.get(0)?;
                    let name: String = row.get(1)?;
                    let kind: i64 = row.get(2)?;
                    let size: i64 = row.get(3)?;
                    let mtime: i64 = row.get(4)?;
                    Ok(IndexHit {
                        path: bytes_path(&path),
                        name,
                        kind: int_to_kind(kind),
                        size: size.max(0) as u64,
                        mtime: from_epoch(mtime),
                    })
                })?;
                rows.collect()
            })();
            match result {
                Ok(found) => hits = found,
                Err(error) => {
                    if !self.fts_error_logged.swap(true, Ordering::Relaxed) {
                        qk_core::to_stderr!("Quack index MATCH failed (using substring fallback): {error}");
                    }
                }
            }
        }
        if hits.is_empty() {
            let escaped = trimmed
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let pattern = format!("%{escaped}%");
            let sql = format!(
                "SELECT path, name, kind, coalesce(size,0), coalesce(mtime,0)
                 FROM entries WHERE name LIKE ? ESCAPE '\\' AND path >= ? AND path < ? AND kind != 0 AND ext IN ({placeholders}){}
                 LIMIT ?",
                filter.sql(""),
            );
            let mut bind: Vec<Value> = vec![Value::Text(pattern), Value::Blob(low), Value::Blob(high)];
            bind.extend(exts.iter().map(|e| Value::Text(e.to_ascii_lowercase())));
            bind.push(Value::Integer(limit as i64));
            if let Ok(mut statement) = guard.prepare(&sql) {
                if let Ok(rows) = statement.query_map(params_from_iter(bind), |row| {
                    let path: Vec<u8> = row.get(0)?;
                    let name: String = row.get(1)?;
                    let kind: i64 = row.get(2)?;
                    let size: i64 = row.get(3)?;
                    let mtime: i64 = row.get(4)?;
                    Ok(IndexHit {
                        path: bytes_path(&path),
                        name,
                        kind: int_to_kind(kind),
                        size: size.max(0) as u64,
                        mtime: from_epoch(mtime),
                    })
                }) {
                    hits.extend(rows.flatten());
                }
            }
        }
        hits
    }

    /// [`Self::search_in`] keeping only what `filter` lets through.
    pub fn search_filtered(&self, query: &str, limit: usize, under: Option<&Path>, filter: &SearchFilter) -> Vec<IndexHit> {
        let (low, high) = path_range(under);
        let trimmed = query.trim();
        if trimmed.is_empty() && filter.is_empty() {
            return Vec::new();
        }
        let guard = self.lock();

        if trimmed.is_empty() {
            let mut hits = Vec::new();
            if let Ok(mut statement) = guard.prepare(&format!(
                "SELECT path, name, kind, coalesce(size,0), coalesce(mtime,0)
                 FROM entries WHERE path >= ?2 AND path < ?3{}
                 ORDER BY mtime DESC LIMIT ?1",
                filter.sql(""),
            )) {
                if let Ok(rows) = statement.query_map(params![limit as i64, low, high], |row| {
                    let path: Vec<u8> = row.get(0)?;
                    let name: String = row.get(1)?;
                    let kind: i64 = row.get(2)?;
                    let size: i64 = row.get(3)?;
                    let mtime: i64 = row.get(4)?;
                    Ok(IndexHit {
                        path: bytes_path(&path),
                        name,
                        kind: int_to_kind(kind),
                        size: size.max(0) as u64,
                        mtime: from_epoch(mtime),
                    })
                }) {
                    hits.extend(rows.flatten());
                }
            }
            return hits;
        }

        let fts_query = fts_sanitize(trimmed);
        let mut hits = Vec::new();
        if !fts_query.is_empty() {
            let result = (|| -> rusqlite::Result<Vec<IndexHit>> {
                let mut statement = guard.prepare(
                    &format!("SELECT e.path, e.name, e.kind, coalesce(e.size,0), coalesce(e.mtime,0)
                 FROM entries_fts f JOIN entries e ON e.id = f.rowid
                 WHERE entries_fts MATCH ?1 AND e.path >= ?3 AND e.path < ?4{}
                 ORDER BY rank LIMIT ?2", filter.sql("e.")),
                )?;
                let rows =
                    statement.query_map(params![fts_query, limit as i64, low, high], |row| {
                        let path: Vec<u8> = row.get(0)?;
                        let name: String = row.get(1)?;
                        let kind: i64 = row.get(2)?;
                        let size: i64 = row.get(3)?;
                        let mtime: i64 = row.get(4)?;
                        Ok(IndexHit {
                            path: bytes_path(&path),
                            name,
                            kind: int_to_kind(kind),
                            size: size.max(0) as u64,
                            mtime: from_epoch(mtime),
                        })
                    })?;
                rows.collect()
            })();
            match result {
                Ok(found) => hits = found,
                Err(error) => {
                    if !self.fts_error_logged.swap(true, Ordering::Relaxed) {
                        qk_core::to_stderr!("Quack index MATCH failed (using substring fallback): {error}");
                    }
                }
            }
        }

        if hits.is_empty() {
            // Punctuation-only queries break FTS syntax; fall back to bounded substring
            // without ORDER BY mtime DESC so SQLite stops at LIMIT instead of scanning all rows.
            let escaped = trimmed
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let pattern = format!("%{escaped}%");
            if let Ok(mut statement) = guard.prepare(&format!(
                "SELECT path, name, kind, coalesce(size,0), coalesce(mtime,0)
                 FROM entries WHERE name LIKE ?1 ESCAPE '\\' AND path >= ?3 AND path < ?4{}
                 LIMIT ?2",
                filter.sql(""),
            )) {
                if let Ok(rows) =
                    statement.query_map(params![pattern, limit as i64, low, high], |row| {
                        let path: Vec<u8> = row.get(0)?;
                        let name: String = row.get(1)?;
                        let kind: i64 = row.get(2)?;
                        let size: i64 = row.get(3)?;
                        let mtime: i64 = row.get(4)?;
                        Ok(IndexHit {
                            path: bytes_path(&path),
                            name,
                            kind: int_to_kind(kind),
                            size: size.max(0) as u64,
                            mtime: from_epoch(mtime),
                        })
                    })
                {
                    hits.extend(rows.flatten());
                }
            }
        }

        hits
    }
}

impl IndexReader {
    /// Everything carrying the tag on `bit`, by name.
    pub fn tagged(&self, bit: u8, limit: usize) -> Vec<IndexHit> {
        if bit >= 63 {
            return Vec::new();
        }
        let guard = self.lock();
        let Ok(mut statement) = guard.prepare(
            "SELECT path, name, kind, coalesce(size,0), coalesce(mtime,0)
             FROM entries WHERE tags != 0 AND (tags & ?1) != 0
             ORDER BY name COLLATE NOCASE LIMIT ?2",
        ) else {
            return Vec::new();
        };
        let rows = statement.query_map(params![(1u64 << bit) as i64, limit as i64], |row| {
            let path: Vec<u8> = row.get(0)?;
            let kind: i64 = row.get(2)?;
            let size: i64 = row.get(3)?;
            Ok(IndexHit {
                path: bytes_path(&path),
                name: row.get(1)?,
                kind: int_to_kind(kind),
                size: size.max(0) as u64,
                mtime: from_epoch(row.get(4)?),
            })
        });
        rows.map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }

    /// How many entries carry each bit, for the bits anything carries.
    /// Tagged rows are few, so one pass over them beats a query per bit.
    pub fn count_by_tag(&self) -> Vec<(u8, i64)> {
        let guard = self.lock();
        let mut counts = [0i64; 64];
        let Ok(mut statement) = guard.prepare("SELECT tags FROM entries WHERE tags != 0") else {
            return Vec::new();
        };
        let Ok(rows) = statement.query_map([], |row| row.get::<_, i64>(0)) else {
            return Vec::new();
        };
        for mask in rows.flatten() {
            let mask = mask as u64;
            for (bit, count) in counts.iter_mut().enumerate() {
                if mask & (1 << bit) != 0 {
                    *count += 1;
                }
            }
        }
        (0u8..64).zip(counts).filter(|(_, count)| *count > 0).collect()
    }

    /// How many files carry at least one tag: a file with two counts once.
    pub fn count_tagged(&self) -> i64 {
        self.lock().query_row("SELECT COUNT(*) FROM entries WHERE tags != 0", [], |row| row.get(0)).unwrap_or(0)
    }
}

/// The stored paths below `under` sort between these two byte strings:
/// "<dir>/" up to "<dir>0" ('0' follows '/'). Everything without a folder.
pub(crate) fn path_range(under: Option<&Path>) -> (Vec<u8>, Vec<u8>) {
    use std::os::unix::ffi::OsStrExt;
    match under.map(|dir| dir.as_os_str().as_bytes().to_vec()) {
        Some(mut dir) if dir != b"/" => {
            while dir.last() == Some(&b'/') {
                dir.pop();
            }
            let mut low = dir.clone();
            low.push(b'/');
            dir.push(b'0');
            (low, dir)
        }
        _ => (Vec::new(), vec![0xff]),
    }
}

/// Turns user input into a safe FTS5 query: every term becomes a prefix match,
/// terms are ANDed, and quotes are neutralised.
pub(crate) fn fts_sanitize(input: &str) -> String {
    let terms: Vec<String> = input
        .split_whitespace()
        .map(|term| {
            term.replace(['"', '(', ')', '*', ':', '^', '\0'], " ")
        })
        .map(|term| term.trim().to_string())
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{term}\"*"))
        .collect();
    terms.join(" ")
}

