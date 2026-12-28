//! SQLite schema, lifecycle, recovery, vacuum and row conversion helpers.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use qk_core::EntryKind;
use rusqlite::Connection;

use crate::background_priority;

pub(crate) const SCHEMA: &str = r#"
PRAGMA auto_vacuum=INCREMENTAL;
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA temp_store=MEMORY;
CREATE TABLE IF NOT EXISTS index_state(
  id INTEGER PRIMARY KEY CHECK(id=1), total INTEGER NOT NULL, hidden INTEGER NOT NULL, complete INTEGER NOT NULL
);
INSERT OR IGNORE INTO index_state VALUES(1,0,0,0);
CREATE TABLE IF NOT EXISTS roots(path BLOB PRIMARY KEY) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS entries(
  id     INTEGER PRIMARY KEY,
  path   BLOB NOT NULL,
  name   TEXT NOT NULL,
  ext    TEXT,
  kind   INTEGER NOT NULL,
  size   INTEGER,
  mtime  INTEGER,
  flags  INTEGER NOT NULL DEFAULT 0,
  tags   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_tags ON entries(tags) WHERE tags != 0;
CREATE VIRTUAL TABLE IF NOT EXISTS entries_fts USING fts5(
  name, ext,
  content='',
  prefix='2 3',
  tokenize="unicode61 remove_diacritics 2"
);
"#;

/// Bumped when the tables change shape. The index is disposable, so an older
/// file is dropped and rebuilt by the next scan rather than migrated.
pub const SCHEMA_VERSION: i64 = 3;

pub(crate) const BATCH_SIZE: usize = 10_000;
pub(crate) const DAY: i64 = 24 * 60 * 60;
pub(crate) const SCAN_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS directories(
 path BLOB PRIMARY KEY, dev INTEGER NOT NULL, ino INTEGER NOT NULL,
 mtime INTEGER NOT NULL, mtime_ns INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS inaccessible_directories(path BLOB PRIMARY KEY) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS directories_delete_access AFTER DELETE ON directories BEGIN
 DELETE FROM inaccessible_directories WHERE path=old.path;
END;
CREATE TABLE IF NOT EXISTS scan_state(
 id INTEGER PRIMARY KEY CHECK(id=1), clean_shutdown_at INTEGER NOT NULL DEFAULT 0,
 last_full_scan_at INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO scan_state(id) VALUES(1);
CREATE TABLE IF NOT EXISTS tag_map(id TEXT PRIMARY KEY, bit INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS index_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;";

pub(crate) fn sql_io(error: std::io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

pub(crate) fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

pub(crate) fn kind_to_int(kind: EntryKind) -> i64 {
    match kind {
        EntryKind::Dir => 0,
        EntryKind::File => 1,
        EntryKind::Symlink => 2,
        EntryKind::Other => 3,
    }
}

pub(crate) fn int_to_kind(value: i64) -> EntryKind {
    match value {
        0 => EntryKind::Dir,
        1 => EntryKind::File,
        2 => EntryKind::Symlink,
        _ => EntryKind::Other,
    }
}

pub(crate) fn path_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

pub(crate) fn bytes_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
}

pub(crate) fn epoch_secs(time: Option<SystemTime>) -> i64 {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn from_epoch(secs: i64) -> Option<SystemTime> {
    if secs <= 0 {
        None
    } else {
        Some(UNIX_EPOCH + Duration::from_secs(secs as u64))
    }
}

pub(crate) fn open_raw(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let connection = Connection::open(path)?;
    // The indexer and the searcher open the file at the same time on startup;
    // without a timeout the loser gets SQLITE_BUSY on the WAL pragma.
    connection.busy_timeout(Duration::from_secs(5))?;
    Ok(connection)
}

pub(crate) fn reset_schema(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(
        "BEGIN; DROP TABLE IF EXISTS entries_fts; DROP TABLE IF EXISTS entries;
         DROP TABLE IF EXISTS roots; DROP TABLE IF EXISTS index_state;
         DROP TABLE IF EXISTS directories; DROP TABLE IF EXISTS inaccessible_directories;
         DROP TABLE IF EXISTS scan_state; DROP TABLE IF EXISTS tag_map;
         DROP TABLE IF EXISTS index_meta; COMMIT; PRAGMA auto_vacuum=INCREMENTAL; VACUUM;",
    )?;
    connection.execute_batch(SCHEMA)?;
    connection.execute_batch(SCAN_SCHEMA)?;
    connection.pragma_update(None, "user_version", SCHEMA_VERSION)
}

/// Switches a legacy `auto_vacuum=NONE` database to `INCREMENTAL` once and compacts
/// its accumulated freelist + newly pruned rows in a single pass at background IO priority.
pub(crate) fn migrate_incremental_vacuum(connection: &mut Connection) -> rusqlite::Result<bool> {
    let mode: i64 = connection.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if mode == 2 {
        return Ok(false);
    }
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                background_priority();
                connection.execute_batch(
                    "PRAGMA auto_vacuum=INCREMENTAL; VACUUM; PRAGMA wal_checkpoint(TRUNCATE);",
                )
            })
            .join()
            .expect("vacuum thread panicked")
    })?;
    Ok(true)
}

/// Reclaims dead pages incrementally when the database uses `auto_vacuum=INCREMENTAL`
/// and has accumulated enough free pages to justify writing.
pub(crate) fn maybe_incremental_vacuum(connection: &Connection, max_pages: usize) -> rusqlite::Result<bool> {
    let mode: i64 = connection.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
    if mode != 2 {
        return Ok(false);
    }
    let free: i64 = connection.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    if free <= 1024 {
        return Ok(false);
    }
    connection.execute_batch(&format!("PRAGMA incremental_vacuum({max_pages});"))?;
    Ok(true)
}

pub(crate) fn corrupt(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    )
}

pub(crate) fn discard_corrupt(path: &Path, connection: Connection) -> rusqlite::Result<Connection> {
    // SQLite resolves symlinks before deriving WAL/SHM names. Every replacement
    // therefore gets a permanently unique physical pathname. An old reader can
    // close at any time without unlinking the new generation's live WAL.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let generation = sidecar(
        path,
        &format!(
            ".generation-{}-{}-{}.sqlite",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ),
    );
    let replacement = open_raw(&generation)?;
    reset_schema(&replacement)?;
    let pointer = sidecar(&generation, ".link");
    let link_name = generation
        .file_name()
        .ok_or_else(|| sql_io(std::io::Error::new(std::io::ErrorKind::InvalidInput, "generation path has no file name")))?;
    std::os::unix::fs::symlink(link_name, &pointer).map_err(sql_io)?;
    std::fs::rename(&pointer, path).map_err(sql_io)?;
    // Do not unlink old generations: readers may still hold them. They are
    // disposable, but their filenames must never be reused by another database.
    drop(connection);
    Ok(replacement)
}

// Called only at startup, before opening the writer. Never collect generations
// during recovery: readers from this session may still be using the old inode.
pub(crate) fn cleanup_generations(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let current = std::fs::canonicalize(path).ok();
    let mut prefix = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "database path has no file name"))?
        .as_bytes()
        .to_vec();
    prefix.extend_from_slice(b".generation-");
    let files = match std::fs::read_dir(parent) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for file in files {
        let file = file?;
        let name = file.file_name();
        let bytes = name.as_bytes();
        if !bytes.starts_with(&prefix) {
            continue;
        }
        let base = bytes
            .strip_suffix(b"-wal")
            .or_else(|| bytes.strip_suffix(b"-shm"))
            .unwrap_or(bytes);
        if !base.ends_with(b".sqlite")
            || current
                .as_ref()
                .and_then(|p| p.file_name())
                .is_some_and(|n| n.as_bytes() == base)
        {
            continue;
        }
        if file.file_type()?.is_file() {
            match std::fs::remove_file(file.path()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

pub(crate) fn rebuild_schema(path: &Path, connection: Connection) -> rusqlite::Result<Connection> {
    match reset_schema(&connection) {
        Ok(()) => Ok(connection),
        Err(error) if corrupt(&error) => discard_corrupt(path, connection),
        Err(error) => Err(error),
    }
}

pub(crate) fn open_index(path: &Path, force: bool) -> rusqlite::Result<(Connection, bool)> {
    let connection = open_raw(path)?;
    let init = (|| -> rusqlite::Result<(bool, bool)> {
        let version = connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?;
        let mut rebuild = force || version != SCHEMA_VERSION;
        if !rebuild {
            let tables: i64 = connection.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('entries','entries_fts','index_state','roots')",
                [],
                |r| r.get(0),
            )?;
            rebuild = tables != 4;
        }
        if rebuild {
            return Ok((true, false));
        }
        connection.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;",
        )?;
        connection.execute_batch(SCAN_SCHEMA)?;
        Ok((false, true))
    })();
    match init {
        Ok((true, _)) => Ok((rebuild_schema(path, connection)?, true)),
        Ok((false, _)) => Ok((connection, false)),
        Err(error) if corrupt(&error) => Ok((discard_corrupt(path, connection)?, true)),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub(crate) fn open_writer(path: &Path) -> rusqlite::Result<Connection> {
    let (connection, _) = open_index(path, false)?;
    connection.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS idx_path ON entries(path)")?;
    Ok(connection)
}

/// The integrity check reads the whole file, tens of seconds on a large
/// index: a stop interrupts it, and it then fails with `Interrupt`.
pub(crate) fn healthy(connection: &Connection, stop: &AtomicBool) -> rusqlite::Result<bool> {
    /// Ends the watcher however the check ends, a panic included.
    struct Done<'a>(&'a AtomicBool, std::thread::Thread);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
            self.1.unpark();
        }
    }
    let interrupt = connection.get_interrupt_handle();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            // Again and again: an interrupt before a statement starts is lost.
            while !done.load(Ordering::Acquire) {
                if stop.load(Ordering::Relaxed) {
                    interrupt.interrupt();
                }
                std::thread::park_timeout(Duration::from_millis(5));
            }
        });
        let _done = Done(&done, watcher.thread().clone());
        check_integrity(connection)
    })
}

pub(crate) fn check_integrity(connection: &Connection) -> rusqlite::Result<bool> {
    let check: String = connection.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if check != "ok" {
        return Ok(false);
    }
    connection.execute(
        "INSERT INTO entries_fts(entries_fts) VALUES('integrity-check')",
        [],
    )?;
    connection.query_row(
        "SELECT (SELECT count(*) FROM entries) = (SELECT count(*) FROM entries_fts_docsize)",
        [],
        |r| r.get(0),
    )
}

