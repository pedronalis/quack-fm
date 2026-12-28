//! Optional monochrome Git status badges, computed off-thread via `git status`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::preview_load::run_with_timeout;

/// Compact single-character badge shown next to entries in Git repositories.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitBadge {
    Modified,
    Added,
    Untracked,
    Ignored,
}

impl GitBadge {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Untracked => "?",
            Self::Ignored => "!",
        }
    }
}

/// Finds the enclosing `.git` root directory for `dir`, if any.
pub fn find_repo_root(dir: &Path) -> Option<PathBuf> {
    let mut cur = dir;
    loop {
        if cur.join(".git").exists() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

/// Runs `git status --porcelain=v1 -z` safely (no optional locks, no fsmonitor RCE)
/// inside `repo_root` with a 2s timeout.
pub fn read_badges(repo_root: &Path) -> HashMap<PathBuf, GitBadge> {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::metadata(repo_root) else {
        return HashMap::new();
    };
    // SAFETY: geteuid() has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        return HashMap::new();
    }
    if is_remote_mount(repo_root) {
        return HashMap::new();
    }
    let mut cmd = Command::new("git");
    cmd.args(["-C"])
        .arg(repo_root)
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "protocol.file.allow=user",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=normal",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let Ok(out) = run_with_timeout(cmd, 2) else {
        return HashMap::new();
    };
    if !out.status.success() {
        return HashMap::new();
    }
    parse_porcelain_z(repo_root, &out.stdout)
}

fn is_remote_mount(path: &Path) -> bool {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let Ok(mounts) = std::fs::read("/proc/self/mounts") else {
        return false;
    };
    let mut best: Option<(usize, &[u8])> = None;
    for line in mounts.split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ' || b == b'\t').filter(|f| !f.is_empty());
        let Some(_src) = fields.next() else { continue };
        let Some(mp_raw) = fields.next() else { continue };
        let Some(fstype) = fields.next() else { continue };
        let mp = qk_core::disks::unescape_mount(mp_raw);
        let mp_path = Path::new(OsStr::from_bytes(&mp));
        if path.starts_with(mp_path) && best.is_none_or(|(len, _)| mp.len() > len) {
            best = Some((mp.len(), fstype));
        }
    }
    best.is_some_and(|(_, fs)| qk_core::disks::network_fs(fs))
}

fn parse_porcelain_z(root: &Path, bytes: &[u8]) -> HashMap<PathBuf, GitBadge> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let mut out = HashMap::new();
    let mut iter = bytes.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(rec) = iter.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let rel = &rec[3..];
        if x == b'R' || x == b'C' || y == b'R' || y == b'C' {
            // Skip original path entry for renames/copies.
            let _ = iter.next();
        }
        let badge = match (x, y) {
            (b'?', b'?') => GitBadge::Untracked,
            (b'!', b'!') => GitBadge::Ignored,
            (b'A', _) | (_, b'A') => GitBadge::Added,
            _ => GitBadge::Modified,
        };
        let path = root.join(OsStr::from_bytes(rel));
        out.insert(path, badge);
    }
    out
}

/// Small per-repo debounce cache kept on the app worker side.
pub struct GitDebounce {
    pub last_checked: HashMap<PathBuf, Instant>,
}

impl GitDebounce {
    pub fn remaining(&self, root: &Path) -> Duration {
        let Some(prev) = self.last_checked.get(root) else {
            return Duration::ZERO;
        };
        Duration::from_secs(2).saturating_sub(prev.elapsed())
    }

    pub fn should_check(&mut self, root: &Path) -> bool {
        let now = Instant::now();
        if self.last_checked.len() > 256 {
            self.last_checked.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
        }
        match self.last_checked.get(root) {
            Some(prev) if now.duration_since(*prev) < Duration::from_secs(2) => false,
            _ => {
                self.last_checked.insert(root.to_path_buf(), now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_z_statuses_and_renames() {
        let root = Path::new("/repo");
        let data = b" M src/main.rs\0A  new.txt\0?? untracked.md\0R  dst.rs\0old.rs\0!! ignored.log\0";
        let badges = parse_porcelain_z(root, data);
        assert_eq!(badges.get(&root.join("src/main.rs")), Some(&GitBadge::Modified));
        assert_eq!(badges.get(&root.join("new.txt")), Some(&GitBadge::Added));
        assert_eq!(badges.get(&root.join("untracked.md")), Some(&GitBadge::Untracked));
        assert_eq!(badges.get(&root.join("dst.rs")), Some(&GitBadge::Modified));
        assert!(!badges.contains_key(&root.join("old.rs")));
        assert_eq!(badges.get(&root.join("ignored.log")), Some(&GitBadge::Ignored));
    }
}
