//! Reading a directory into sorted entries. No background work here: the caller
//! decides which thread performs the read.

use std::path::{Path, PathBuf};

use crate::entry::{CHILD_COUNT_CAP, Entry, EntryKind};
use crate::group::GroupBy;
use crate::sort::{sort_entries, SortKey, SortOrder};

#[derive(Clone, Debug)]
pub struct Listing {
    pub dir: PathBuf,
    pub entries: Vec<Entry>,
    /// Present when the directory could not be read at all.
    pub error: Option<String>,
    /// Set when reading was refused: the folder's owner, when known.
    pub denied: Option<Option<String>>,
}

impl Listing {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReadOptions {
    pub show_hidden: bool,
    /// Stat every child. Needed for size/date sorting and for the list view.
    pub with_stat: bool,
    pub sort: SortKey,
    pub order: SortOrder,
    /// Folders above files, whatever the order.
    pub folders_first: bool,
    /// The list shows picture sizes or lengths: the app reads them after listing.
    pub media: bool,
    /// The app gathers them after preparing the dates.
    pub group: GroupBy,
}

impl Default for ReadOptions {
    fn default() -> Self {
        Self {
            show_hidden: false,
            with_stat: false,
            sort: SortKey::Name,
            order: SortOrder::Ascending,
            folders_first: true,
            media: false,
            group: GroupBy::None,
        }
    }
}

pub fn read_directory(dir: &Path, show_hidden: bool) -> Listing {
    read_directory_with(dir, ReadOptions { show_hidden, ..ReadOptions::default() })
}

pub fn read_directory_with(dir: &Path, options: ReadOptions) -> Listing {
    let mut entries = Vec::new();
    let mut error = None;
    let mut denied = None;

    match std::fs::read_dir(dir) {
        Ok(read) => {
            for item in read {
                let Ok(item) = item else { continue };
                let name = item.file_name();
                if !options.show_hidden && name.to_string_lossy().starts_with('.') {
                    continue;
                }

                // `DirEntry::path` grows its buffer to twice the folder's length.
                let mut path = PathBuf::with_capacity(dir.as_os_str().len() + 1 + name.len());
                path.push(dir);
                path.push(&name);
                let file_type = match item.file_type() {
                    Ok(ft) => ft,
                    Err(_) => continue,
                };

                let mut link_target = None;
                let kind = if file_type.is_symlink() {
                    // Only symlinks pay the follow-up stat; it is what makes a
                    // link to a directory navigable.
                    link_target = std::fs::read_link(&path).ok().map(PathBuf::into_boxed_path);
                    match std::fs::metadata(&path) {
                        Ok(md) if md.is_dir() => EntryKind::Dir,
                        Ok(md) if md.is_file() => EntryKind::File,
                        _ => EntryKind::Symlink,
                    }
                } else if file_type.is_dir() {
                    EntryKind::Dir
                } else if file_type.is_file() {
                    EntryKind::File
                } else {
                    EntryKind::Other
                };

                let mut entry = Entry::new(name, path, kind);
                entry.link_target = link_target;
                if options.with_stat {
                    if let Ok(md) = std::fs::metadata(&entry.path) {
                        use std::os::unix::fs::MetadataExt;
                        entry.size = Some(md.len());
                        entry.mtime = md.modified().ok();
                        entry.created = md.created().ok();
                        entry.accessed = md.accessed().ok();
                        entry.changed = u64::try_from(md.ctime()).ok().and_then(|secs| {
                            let nsec = u32::try_from(md.ctime_nsec()).ok().filter(|&n| n < 1_000_000_000).unwrap_or(0);
                            std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nsec))
                        });
                    }
                    if entry.kind == EntryKind::Dir {
                        entry.children = count_children(&entry.path, options.show_hidden);
                    }
                    // Only files and folders: opening a FIFO to read its xattr would block.
                    if matches!(entry.kind, EntryKind::Dir | EntryKind::File) {
                        entry.tags = crate::tags::read(&entry.path);
                    }
                }
                entries.push(entry);
            }
        }
        Err(err) => {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                denied = Some(owner_of(dir));
            }
            error = Some(describe(&err, dir));
        }
    }

    // Growing by doubling can leave half of a big folder's list empty.
    entries.shrink_to_fit();
    sort_entries(&mut entries, options.sort, options.order, options.folders_first);

    Listing { dir: dir.to_path_buf(), entries, error, denied }
}

/// Visible children of a directory, stopping at [`CHILD_COUNT_CAP`].
fn count_children(dir: &Path, show_hidden: bool) -> Option<u32> {
    let read = std::fs::read_dir(dir).ok()?;
    let mut count = 0;
    for item in read.flatten() {
        if !show_hidden && item.file_name().as_encoded_bytes().first() == Some(&b'.') {
            continue;
        }
        count += 1;
        if count >= CHILD_COUNT_CAP {
            break;
        }
    }
    Some(count)
}

/// The login name owning `path`, from `/etc/passwd`.
fn owner_of(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata(path).ok()?.uid();
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let id: u32 = fields.nth(1)?.parse().ok()?;
        (id == uid).then(|| name.to_string())
    })
}

fn describe(err: &std::io::Error, dir: &Path) -> String {
    use std::io::ErrorKind;
    let suffix = match err.kind() {
        ErrorKind::NotFound => tr!("This folder does not exist", "A pasta não existe"),
        ErrorKind::PermissionDenied => tr!("No permission to read this folder", "Sem permissão para ler esta pasta"),
        ErrorKind::NotADirectory => tr!("This is not a folder", "Isto não é uma pasta"),
        _ => tr!("Could not read this folder", "Não foi possível ler esta pasta"),
    };
    format!("{suffix} ({})", dir.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("quack-listing-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn lists_and_sorts_dirs_first() {
        let base = temp_dir("sort");
        std::fs::create_dir(base.join("zebra")).unwrap();
        std::fs::write(base.join("apple.txt"), b"hi").unwrap();
        std::fs::write(base.join(".hidden"), b"hi").unwrap();

        let listing = read_directory(&base, false);
        let names: Vec<String> = listing.entries.iter().map(|e| e.display_name().into_owned()).collect();
        assert_eq!(names, vec!["zebra", "apple.txt"]);
        assert!(listing.entries[0].is_dir());

        let with_hidden = read_directory(&base, true);
        assert_eq!(with_hidden.len(), 3);

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn missing_directory_reports_error_instead_of_panicking() {
        let listing = read_directory(Path::new("/definitely/not/here/quack"), true);
        assert!(listing.is_empty());
        assert!(listing.error.is_some());
    }
}
