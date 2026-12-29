//! Optional monochrome Git status badges, computed off-thread via `git status`.

use std::collections::HashMap;
use std::os::unix::ffi::OsStringExt;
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

/// `git` for a repository that may have come in somebody's archive: nothing its
/// own config names gets to run, be it a monitor, a filter (one of the user's
/// own config still does) or the server of a missing object.
fn harmless_git(repo_root: &Path) -> Option<Command> {
    let git = || {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(repo_root)
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false"])
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        cmd
    };
    let mut list = git();
    list.args(["config", "--null", "--show-scope", "--name-only", "--get-regexp", r"^filter\."]);
    let listed = run_with_timeout(list, 2).ok()?;
    // 1: there is none.
    if !matches!(listed.status.code(), Some(0 | 1)) {
        return None;
    }
    let mut cmd = git();
    let mut settings = 0;
    let mut fields = listed.stdout.split(|&b| b == 0);
    while let (Some(scope), Some(key)) = (fields.next(), fields.next()) {
        let Some(dot) = key.iter().rposition(|&b| b == b'.') else { continue };
        if matches!(scope, b"system" | b"global") {
            continue;
        }
        // Not "-c", which reads a filter named "a=b" as something else.
        for (name, value) in [("clean", ""), ("process", ""), ("required", "false")] {
            let key = [&key[..=dot], name.as_bytes()].concat();
            cmd.env(format!("GIT_CONFIG_KEY_{settings}"), std::ffi::OsString::from_vec(key));
            cmd.env(format!("GIT_CONFIG_VALUE_{settings}"), value);
            settings += 1;
        }
    }
    cmd.env("GIT_CONFIG_COUNT", settings.to_string());
    Some(cmd)
}

/// Runs `git status --porcelain=v1 -z` inside `repo_root` with a 2s timeout.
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
    let Some(mut cmd) = harmless_git(repo_root) else {
        return HashMap::new();
    };
    // "dirty" doesn't run git inside the submodules, with the filters of theirs.
    cmd.args(["status", "--porcelain=v1", "-z", "--untracked-files=normal", "--ignore-submodules=dirty"]);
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
    fn a_repository_from_elsewhere_runs_nothing_of_its_own() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("quack-git-{}", std::process::id()));
        let git = |repo: &str, args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir.join(repo))
                .args(["-c", "user.name=x", "-c", "user.email=x@x", "-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };
        let ran = dir.join("ran");
        let trap = format!("touch '{}'; cat", ran.display());
        // Its content has to be read again, and goes through the filter.
        let touched = |file: &str| std::fs::File::options().write(true).open(dir.join(file)).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        let repo = |name: &str| {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            git(name, &["init", "-q"]);
            std::fs::write(dir.join(name).join("a"), "a").unwrap();
            git(name, &["add", "a"]);
            git(name, &["commit", "-q", "-m", "x"]);
        };

        repo("filter");
        // A name "-c" would read as something else.
        git("filter", &["config", "filter.a=b.clean", &trap]);
        git("filter", &["config", "filter.a=b.required", "true"]);
        std::fs::write(dir.join("filter/.gitattributes"), "* filter=a=b\n").unwrap();
        touched("filter/a");

        repo("module");
        repo("submodule");
        git("submodule", &["submodule", "--quiet", "add", dir.join("module").to_str().unwrap(), "m"]);
        git("submodule/m", &["config", "filter.x.process", &trap]);
        std::fs::write(dir.join("submodule/.git/modules/m/info/attributes"), "* filter=x\n").unwrap();
        touched("submodule/m/a");

        // An object that is missing, and the "server" that has it.
        repo("partial");
        let tree = git("partial", &["rev-parse", "HEAD^{tree}"]);
        std::fs::remove_file(dir.join("partial/.git/objects").join(&tree[..2]).join(tree[2..].trim())).unwrap();
        for (key, value) in [
            ("core.repositoryformatversion", "1"),
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.url", "ssh://x/y"),
            ("core.sshCommand", &trap),
        ] {
            git("partial", &["config", key, value]);
        }
        std::fs::write(dir.join("partial/b"), "b").unwrap();
        git("partial", &["update-index", "--add", "--cacheinfo", &format!("100644,{},b", git("filter", &["hash-object", "a"]).trim())]);
        let _ = std::fs::remove_file(&ran);

        for name in ["filter", "submodule", "partial"] {
            let badges = read_badges(&dir.join(name));
            assert!(!ran.exists(), "{name} ran a command");
            if name == "filter" {
                assert_eq!(badges.keys().collect::<Vec<_>>(), [&dir.join("filter/.gitattributes")]);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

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
