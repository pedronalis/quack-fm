//! Minimal rotating logger and panic hook for runtime diagnostics.

use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};

const MAX_BYTES: u64 = 2 * 1024 * 1024;

static LOGGER: Mutex<Option<File>> = Mutex::new(None);
static PANIC_HOOK: Once = Once::new();

/// Path to the active log file under `$XDG_DATA_HOME/quack/quack.log`.
pub fn log_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::home().join(".local/share"));
    base.join("quack").join("quack.log")
}

fn open_rotated(path: &Path) -> Option<File> {
    if let Some(parent) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        let _ = builder.create(parent);
    }
    if fs::metadata(path).is_ok_and(|m| m.len() >= MAX_BYTES) {
        let backup = path.with_extension("log.1");
        let _ = fs::rename(path, backup);
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .ok()
}

/// Appends one timestamped line to `quack.log`, rotating at 2 MiB. Never panics.
pub fn log(level: &str, target: &str, msg: impl Display) {
    let path = log_path();
    let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
    let line = format!("{ts} [{level}] {target}: {msg}\n");
    let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    let needs_rotate = guard
        .as_ref()
        .and_then(|f| f.metadata().ok())
        .is_some_and(|m| m.len() >= MAX_BYTES);
    if needs_rotate {
        *guard = None;
    }
    if guard.is_none() {
        *guard = open_rotated(&path);
    }
    if let Some(file) = guard.as_mut() {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn warn(target: &str, msg: impl Display) {
    log("WARN", target, msg);
}

pub fn error(target: &str, msg: impl Display) {
    log("ERROR", target, msg);
}

/// `eprintln!` for the app itself: that one panics when the terminal (or the
/// pipe) that started Quack is gone, and takes its thread down.
#[macro_export]
macro_rules! to_stderr {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

/// Installs a global panic hook writing panic details and a backtrace to
/// `quack.log` and stderr. Idempotent.
pub fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let thread = std::thread::current();
            let name = thread.name().unwrap_or("unnamed");
            let bt = std::backtrace::Backtrace::force_capture();
            let msg = format!("thread={name} {info}\n{bt}");
            error("panic", &msg);
            let _ = writeln!(std::io::stderr(), "Quack panic: {msg}");
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_rotated_rotates_files_at_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quack.log");
        fs::write(&path, vec![b'x'; MAX_BYTES as usize]).unwrap();
        let mut file = open_rotated(&path).unwrap();
        writeln!(file, "after").unwrap();
        assert!(path.with_extension("log.1").exists());
        assert!(fs::metadata(&path).unwrap().len() < MAX_BYTES);
    }
}
