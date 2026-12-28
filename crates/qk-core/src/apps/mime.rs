//! File type and default app, read straight from the shared MIME database
//! and `mimeapps.list` instead of asking `xdg-mime` (a shell script that
//! costs ~14 ms per file). Follows the freedesktop "Shared MIME-info" and
//! "MIME Applications Associations" specs, minus what the pane never needs.

use std::collections::HashSet;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::mime::Lineage;
pub use crate::mime::data_dirs;

/// One `weight:type:pattern[:flags]` line of `globs2`.
struct Glob {
    weight: u32,
    mime: String,
    pattern: Vec<u8>,
    case_sensitive: bool,
}

/// The glob table of every MIME directory, read once per worker.
pub struct Globs(Vec<Glob>);

impl Globs {
    pub fn load() -> Self {
        // Least important directory first: a `__NOGLOBS__` hides that type's
        // globs from the directories below it, and a glob listed again by a
        // more important directory replaces the old one.
        let texts: Vec<String> = data_dirs()
            .iter()
            .filter_map(|dir| std::fs::read_to_string(dir.join("mime/globs2")).ok())
            .collect();
        Self::merge(&texts)
    }

    /// The `globs2` files, most important first, as one table.
    fn merge(texts: &[String]) -> Self {
        let mut globs: Vec<Glob> = Vec::new();
        for text in texts.iter().rev() {
            let (added, cleared) = parse_globs2(text);
            let keys: HashSet<(&str, &[u8])> = added
                .iter()
                .map(|g| (g.mime.as_str(), g.pattern.as_slice()))
                .collect();
            globs.retain(|g| {
                !cleared.contains(&g.mime)
                    && !keys.contains(&(g.mime.as_str(), g.pattern.as_slice()))
            });
            globs.splice(0..0, added);
        }
        Globs(globs)
    }

    /// The types a file name says: those of the best matching glob. More than one means the name is ambiguous.
    pub fn match_name(&self, name: &OsStr) -> Vec<&str> {
        let name = name.as_bytes();
        let lower = name.to_ascii_lowercase();
        // Weight, then a glob that cared about case, then the longest pattern.
        let mut best: Option<(u32, bool, usize)> = None;
        let mut types: Vec<&str> = Vec::new();
        for glob in &self.0 {
            let subject = if glob.case_sensitive { name } else { &lower };
            if !glob_match(&glob.pattern, subject) {
                continue;
            }
            let rank = (glob.weight, glob.case_sensitive, glob.pattern.len());
            if best.is_none_or(|b| rank > b) {
                best = Some(rank);
                types.clear();
            }
            if best == Some(rank) && !types.contains(&glob.mime.as_str()) {
                types.push(&glob.mime);
            }
        }
        types
    }
}

/// The globs of one file, and the types its `__NOGLOBS__` lines clear.
fn parse_globs2(text: &str) -> (Vec<Glob>, Vec<String>) {
    let mut globs = Vec::new();
    let mut cleared = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut parts = line.splitn(4, ':');
        let (Some(weight), Some(mime), Some(pattern)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if pattern == "__NOGLOBS__" {
            cleared.push(mime.to_string());
            continue;
        }
        let case_sensitive = parts
            .next()
            .is_some_and(|flags| flags.split(',').any(|f| f == "cs"));
        let pattern = if case_sensitive {
            pattern.as_bytes().to_vec()
        } else {
            pattern.to_ascii_lowercase().into_bytes()
        };
        globs.push(Glob {
            weight: weight.parse().unwrap_or(50),
            mime: mime.to_string(),
            pattern,
            case_sensitive,
        });
    }
    (globs, cleared)
}

/// Shell-style match: `*`, `?` and `[...]` (with `!` or `^` negation and ranges).
fn glob_match(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    // Where the last `*` was, and how much of the name it had swallowed.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() {
            match pattern[p] {
                b'*' => {
                    star = Some((p, n));
                    p += 1;
                    continue;
                }
                b'?' => {
                    p += 1;
                    n += 1;
                    continue;
                }
                b'[' => {
                    if let Some((matched, next)) = class_match(&pattern[p..], name[n]) {
                        if matched {
                            p += next;
                            n += 1;
                            continue;
                        }
                    } else if name[n] == b'[' {
                        p += 1;
                        n += 1;
                        continue;
                    }
                }
                c if c == name[n] => {
                    p += 1;
                    n += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star {
            Some((sp, sn)) => {
                p = sp + 1;
                n = sn + 1;
                star = Some((sp, sn + 1));
            }
            None => return false,
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Whether `c` is in the class `[...]` at the start of `pattern`, and the
/// class's length; `None` when the bracket never closes.
fn class_match(pattern: &[u8], c: u8) -> Option<(bool, usize)> {
    let mut i = 1;
    let negated = matches!(pattern.get(i), Some(b'!' | b'^'));
    if negated {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let &start = pattern.get(i)?;
        if start == b']' && !first {
            return Some((matched != negated, i + 1));
        }
        first = false;
        if pattern.get(i + 1) == Some(&b'-') && pattern.get(i + 2).is_some_and(|&e| e != b']') {
            let end = pattern[i + 2];
            matched |= (start..=end).contains(&c);
            i += 3;
        } else {
            matched |= start == c;
            i += 1;
        }
    }
}

/// The type of a file: its name first, as the desktop does, then its first
/// bytes for names that say nothing or say two things. Only regular files
/// are read: a FIFO or a device would block the worker on `open`.
pub fn file_type(globs: &Globs, path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.is_dir() {
        return Some("inode/directory".to_string());
    }
    let named = path
        .file_name()
        .map(|name| globs.match_name(name))
        .unwrap_or_default();
    if !meta.is_file() {
        return None;
    }
    if let [only] = named.as_slice() {
        return Some(only.to_string());
    }
    tree_magic_mini::from_filepath(path)
        .map(str::to_string)
        .or_else(|| named.first().map(|m| m.to_string()))
}

/// The desktop entry that opens `mime`, by the `mimeapps.list` chain and
/// then the installed apps' `mimeinfo.cache`. Only entries that exist count.
pub fn default_app(mime: &str) -> Option<String> {
    super::default_app(mime)
}

#[cfg(test)]
use super::list_entries;

/// Per-worker memory of the MIME database and desktop catalog, read on first use.
#[derive(Default)]
pub struct MimeCache {
    globs: Option<Globs>,
    lineage: Option<Lineage>,
    entries: Option<Vec<super::DesktopApp>>,
    lists: Option<Vec<String>>,
}

impl MimeCache {
    /// Cached installed entries (including `NoDisplay=true`).
    pub fn entries(&mut self) -> &[super::DesktopApp] {
        self.entries.get_or_insert_with(super::all_entries)
    }

    /// Cached visible apps (excluding `NoDisplay=true`).
    pub fn visible_apps(&mut self) -> Vec<super::DesktopApp> {
        self.entries().iter().filter(|a| !a.no_display).cloned().collect()
    }

    /// Cached `mimeapps.list` contents in priority order.
    fn lists(&mut self) -> &[String] {
        self.lists.get_or_insert_with(|| {
            super::mimeapps_lists()
                .iter()
                .filter_map(|p| std::fs::read_to_string(p).ok())
                .collect()
        })
    }

    /// The apps associated with `mime`, using the cached catalog and `mimeapps.list`s.
    pub fn apps_for(&mut self, mime: &str) -> Vec<super::DesktopApp> {
        let chain = self.lineage.get_or_insert_with(Lineage::load).chain(mime);
        let _ = self.entries();
        let _ = self.lists();
        super::associated(
            self.entries.as_deref().unwrap_or(&[]),
            self.lists.as_deref().unwrap_or(&[]),
            &chain,
        )
    }

    /// The type a name alone tells, when it tells exactly one. Reads no file.
    pub fn type_by_name(&mut self, name: &std::ffi::OsStr) -> Option<String> {
        match self.globs.get_or_insert_with(Globs::load).match_name(name).as_slice() {
            [only] => Some(only.to_string()),
            _ => None,
        }
    }

    pub fn type_of(&mut self, path: &Path) -> Option<String> {
        file_type(self.globs.get_or_insert_with(Globs::load), path)
    }

    /// The desktop entry for `mime`, or for its nearest ancestor that has one.
    pub fn app_for(&mut self, mime: &str) -> Option<String> {
        self.apps_for(mime).first().map(|app| app.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Globs {
        Globs(parse_globs2(text).0)
    }

    #[test]
    fn globs_match_like_the_shell() {
        assert!(glob_match(b"*.png", b"foto.png"));
        assert!(!glob_match(b"*.png", b"foto.png.txt"));
        assert!(glob_match(b"*.so.[0-9]*", b"libx.so.6"));
        assert!(!glob_match(b"*.so.[0-9]*", b"libx.so.a"));
        assert!(glob_match(b"*.[!a]", b"x.b"));
        assert!(glob_match(b"makefile", b"makefile"));
        assert!(glob_match(b"cachegrind.out*", b"cachegrind.out.123"));
        assert!(glob_match(b"*~", b"nota.txt~"));
        assert!(glob_match(b"a?c", b"abc"));
        assert!(glob_match(b"*.[ch]", b"main.c"));
    }

    #[test]
    fn the_heaviest_then_longest_glob_wins() {
        let globs = table(
            "50:application/x-extension-html:*.html\n80:text/html:*.html\n50:application/gzip:*.gz\n\
             50:application/x-compressed-tar:*.tar.gz\n50:text/x-makefile:makefile\n",
        );
        assert_eq!(globs.match_name(OsStr::new("Index.HTML")), ["text/html"]);
        assert_eq!(
            globs.match_name(OsStr::new("a.tar.gz")),
            ["application/x-compressed-tar"]
        );
        assert_eq!(globs.match_name(OsStr::new("a.gz")), ["application/gzip"]);
        assert_eq!(
            globs.match_name(OsStr::new("Makefile")),
            ["text/x-makefile"]
        );
        assert!(globs.match_name(OsStr::new("sem-extensao")).is_empty());
    }

    #[test]
    fn case_sensitive_globs_keep_case() {
        let globs = table("50:text/x-c++src:*.C:cs\n50:text/x-csrc:*.c\n");
        assert_eq!(globs.match_name(OsStr::new("a.C")), ["text/x-c++src"]);
        assert_eq!(globs.match_name(OsStr::new("a.c")), ["text/x-csrc"]);
    }

    #[test]
    fn a_name_that_is_not_utf8_still_matches() {
        let globs = table("50:image/png:*.png\n");
        let name = OsStr::from_bytes(b"f\xffoto.png");
        assert_eq!(globs.match_name(name), ["image/png"]);
    }

    #[test]
    fn noglobs_hides_only_the_less_important_directories() {
        let user = "50:text/x-log:__NOGLOBS__\n50:text/x-log:*.journal\n60:text/x-mine:*.png\n"
            .to_string();
        let system =
            "50:text/x-log:*.log\n50:image/png:*.png\n50:text/x-log:*.journal\n".to_string();
        let globs = Globs::merge(&[user, system]);
        assert!(globs.match_name(OsStr::new("a.log")).is_empty());
        assert_eq!(globs.match_name(OsStr::new("a.journal")), ["text/x-log"]);
        assert_eq!(globs.match_name(OsStr::new("a.png")), ["text/x-mine"]);
        // A NOGLOBS below never reaches up.
        let system = "50:text/x-mine:__NOGLOBS__\n".to_string();
        let globs = Globs::merge(&["50:text/x-mine:*.mine\n".to_string(), system]);
        assert_eq!(globs.match_name(OsStr::new("a.mine")), ["text/x-mine"]);
        assert_eq!(globs.0.len(), 1);
    }

    #[test]
    fn a_tie_between_types_is_ambiguous() {
        let globs =
            table("50:video/mp2t:*.ts\n50:text/vnd.trolltech.linguist:*.ts\n50:video/mp2t:*.m2t\n");
        assert_eq!(globs.match_name(OsStr::new("app.ts")).len(), 2);
    }

    #[test]
    fn a_fifo_is_never_opened() {
        let dir = std::env::temp_dir().join(format!("quack-mime-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let fifo = dir.join("cano");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid C path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(file_type(&table(""), &fifo), None);
        assert_eq!(
            file_type(&table(""), &dir).as_deref(),
            Some("inode/directory")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mimeapps_sections_are_read_apart() {
        let text = "[Added Associations]\nimage/png=gimp.desktop;\n\n[Default Applications]\n\
                    image/png = org.kde.krita.desktop;gimp.desktop\ntext/plain=nvim.desktop\n";
        assert_eq!(
            list_entries(text, "Default Applications", "image/png"),
            ["org.kde.krita.desktop", "gimp.desktop"]
        );
        assert_eq!(
            list_entries(text, "Added Associations", "image/png"),
            ["gimp.desktop"]
        );
        assert!(list_entries(text, "Default Applications", "image/jpeg").is_empty());
    }

    /// Against `xdg-mime` on this machine's real database (run by hand).
    #[test]
    #[ignore]
    fn agrees_with_xdg_mime() {
        for mime in [
            "image/png",
            "application/pdf",
            "text/plain",
            "video/mp4",
            "inode/directory",
        ] {
            let out = std::process::Command::new("xdg-mime")
                .args(["query", "default", mime])
                .output()
                .unwrap();
            let theirs = String::from_utf8_lossy(&out.stdout).trim().to_string();
            assert_eq!(default_app(mime).unwrap_or_default(), theirs, "{mime}");
        }
    }
}
