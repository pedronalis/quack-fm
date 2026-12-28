//! Suggestions for Go to folder, on their own thread: the folders inside the
//! one being typed, then folders of that name the index knows elsewhere.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use qk_core::{expand, home, natural_cmp};
use qk_ui::Suggestion;
use qk_ui::preview::home_relative;

/// Folders from the typed folder, and from the index.
const FROM_DISK: usize = 6;
const FROM_INDEX: usize = 3;

pub struct Answer {
    pub text: String,
    pub suggestions: Vec<Suggestion>,
    /// The text already names a folder: Enter goes there, not to the first
    /// suggestion.
    pub typed_is_dir: bool,
}

pub struct Suggester {
    tx: Sender<String>,
    rx: Receiver<Answer>,
}

impl Suggester {
    pub fn new(ctx: egui::Context, index_path: PathBuf) -> Self {
        let (tx, texts) = mpsc::channel::<String>();
        let (answers, rx) = mpsc::channel::<Answer>();
        thread::spawn(move || {
            let mut reader: Option<qk_index::IndexReader> = None;
            while let Ok(mut text) = texts.recv() {
                // Only the latest of a burst of keys is answered.
                while let Ok(next) = texts.try_recv() {
                    text = next;
                }
                let (parent, prefix) = split_typed(&text);
                let place = typed_place(&text).unwrap_or_else(|| home_relative(&parent));
                let mounts: Vec<PathBuf> = qk_core::places::mounts().into_iter().map(|p| p.path).collect();
                let disks = Disks { mounts: &mounts, home: home() };
                let mut suggestions = from_disk(&parent, &prefix, &place, &disks);
                if prefix.chars().count() >= 2 {
                    if reader.is_none() {
                        reader = qk_index::IndexReader::open(&index_path).ok();
                    }
                    if let Some(reader) = &reader {
                        let hits = reader.search(&prefix, 60);
                        let dirs =
                            hits.into_iter().filter(|h| h.kind == qk_core::EntryKind::Dir).map(|h| h.path);
                        suggestions.extend(elsewhere(dirs, &parent, &prefix, &suggestions, &disks));
                    }
                }
                let typed_is_dir = !text.trim().is_empty() && expand(&text).is_dir();
                if answers.send(Answer { text, suggestions, typed_is_dir }).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Self { tx, rx }
    }

    pub fn suggest(&self, text: String) {
        let _ = self.tx.send(text);
    }

    pub fn drain(&self) -> Vec<Answer> {
        self.rx.try_iter().collect()
    }
}

/// "~/Documents/Clients/Or" is "Or" inside ~/Documents/Clients; a text
/// ending in "/" asks for everything inside it.
pub fn split_typed(text: &str) -> (PathBuf, String) {
    let path = expand(text);
    if text.trim_end().ends_with('/') {
        return (path, String::new());
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => (parent.to_path_buf(), name.to_string_lossy().into_owned()),
        _ => (path, String::new()),
    }
}

/// The folder part of the text as it was typed ("/home/p/Doc" gives
/// "/home/p", "~/Doc" gives "~"), so a suggestion continues what is written.
pub fn typed_place(text: &str) -> Option<String> {
    let text = text.trim();
    let cut = text.strip_suffix('/').unwrap_or(text.rsplit_once('/')?.0);
    Some(if cut.is_empty() { "/".to_string() } else { cut.to_string() })
}

/// Which mounted disk holds a path, to tell a folder on another disk.
struct Disks<'a> {
    mounts: &'a [PathBuf],
    home: PathBuf,
}

impl Disks<'_> {
    fn holder(&self, path: &Path) -> Option<&PathBuf> {
        self.mounts.iter().filter(|m| path.starts_with(m)).max_by_key(|m| m.components().count())
    }

    /// On a different disk from home.
    fn elsewhere(&self, path: &Path) -> bool {
        self.holder(path) != self.holder(&self.home)
    }
}

fn starts_with_folded(name: &str, prefix: &str) -> bool {
    name.to_lowercase().starts_with(&prefix.to_lowercase())
}

/// Folders in `parent` whose name starts with `prefix`, any case; hidden
/// ones only when the prefix asks for them. `place` is how the parent is
/// written in the field.
fn from_disk(parent: &Path, prefix: &str, place: &str, disks: &Disks) -> Vec<Suggestion> {
    let Ok(dir) = std::fs::read_dir(parent) else { return Vec::new() };
    let mut found: Vec<(String, PathBuf)> = dir
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let wanted =
                (!name.starts_with('.') || prefix.starts_with('.')) && starts_with_folded(&name, prefix);
            (wanted && path.is_dir()).then_some((name, path))
        })
        .collect();
    found.sort_by(|a, b| natural_cmp(&a.0, &b.0));
    let on_disk = disks.elsewhere(parent);
    found
        .into_iter()
        .take(FROM_DISK)
        .map(|(name, path)| Suggestion { name, place: place.to_string(), path, elsewhere: false, on_disk })
        .collect()
}

/// Index folders named like the prefix, outside `parent` and not listed yet.
fn elsewhere(
    dirs: impl Iterator<Item = PathBuf>,
    parent: &Path,
    prefix: &str,
    listed: &[Suggestion],
    disks: &Disks,
) -> Vec<Suggestion> {
    dirs.filter(|path| path.parent() != Some(parent) && !listed.iter().any(|s| &s.path == path))
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            starts_with_folded(&name, prefix).then(|| Suggestion {
                place: path.parent().map(home_relative).unwrap_or_default(),
                on_disk: disks.elsewhere(&path),
                name,
                path,
                elsewhere: true,
            })
        })
        .take(FROM_INDEX)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_splits_into_folder_and_start_of_name() {
        let (parent, prefix) = split_typed("/srv/clientes/Qu");
        assert_eq!(parent, PathBuf::from("/srv/clientes"));
        assert_eq!(prefix, "Qu");
        let (parent, prefix) = split_typed("/srv/clientes/");
        assert_eq!(parent, PathBuf::from("/srv/clientes/"));
        assert_eq!(prefix, "");
    }

    #[test]
    fn the_folder_is_written_as_typed() {
        assert_eq!(typed_place("/home/p/Doc").as_deref(), Some("/home/p"));
        assert_eq!(typed_place("~/Doc").as_deref(), Some("~"));
        assert_eq!(typed_place("$HOME/Documentos/").as_deref(), Some("$HOME/Documentos"));
        assert_eq!(typed_place("/us").as_deref(), Some("/"));
        assert_eq!(typed_place("Doc"), None);
        let s = Suggestion {
            name: "Documentos".into(),
            place: "/home/p".into(),
            path: "/home/p/Documentos".into(),
            elsewhere: false,
            on_disk: false,
        };
        assert_eq!(s.written(), "/home/p/Documentos");
    }

    #[test]
    fn disk_suggestions_are_folders_matching_any_case() {
        let root = std::env::temp_dir().join(format!("qk-suggest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["Québec Trip", "québec trip — old", "Zebra", ".Quarantine"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("Quadro.txt"), "x").unwrap();

        let mounts = [PathBuf::from("/"), PathBuf::from("/mnt/backup")];
        let disks = Disks { mounts: &mounts, home: PathBuf::from("/home/p") };
        let disk = |prefix: &str| from_disk(&root, prefix, "~/x", &disks);
        let names: Vec<String> = disk("qu").into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["Québec Trip", "québec trip — old"]);
        let hidden: Vec<String> = disk(".q").into_iter().map(|s| s.name).collect();
        assert_eq!(hidden, [".Quarantine"]);

        let other = PathBuf::from("/mnt/backup/Québec Trip");
        let system = PathBuf::from("/usr/share/Quebec");
        let more = elsewhere(
            [root.join("Québec Trip"), other.clone(), system.clone(), PathBuf::from("/mnt/x/Other")]
                .into_iter(),
            &root,
            "qu",
            &disk("qu"),
            &disks,
        );
        assert_eq!(more.iter().map(|s| s.path.clone()).collect::<Vec<_>>(), [other, system]);
        // Another disk gets the disk's icon; the system disk is home's own.
        assert!(more[0].on_disk && more[0].elsewhere);
        assert!(!more[1].on_disk);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
