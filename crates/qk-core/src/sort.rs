//! Sort keys and orders. Directories come first, like the Finder, unless asked not to.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::entry::{natural_cmp, Entry};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    Kind,
    /// "Date added": the inode's change time.
    Added,
    Created,
    Accessed,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => tr!("Name", "Nome"),
            Self::Size => tr!("Size", "Tamanho"),
            Self::Modified => tr!("Modified", "Modificação"),
            Self::Kind => tr!("Type", "Tipo"),
            Self::Added => tr!("Date added", "Adicionado em"),
            Self::Created => tr!("Created", "Criação"),
            Self::Accessed => tr!("Last accessed", "Último acesso"),
        }
    }

    /// Sorting by size or date needs metadata, which means a stat per entry.
    pub fn needs_stat(self) -> bool {
        matches!(self, Self::Size | Self::Modified | Self::Added | Self::Created | Self::Accessed)
    }

    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::Size,
            Self::Size => Self::Modified,
            Self::Modified => Self::Created,
            Self::Created => Self::Kind,
            Self::Kind | Self::Added | Self::Accessed => Self::Name,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SortOrder {
    #[default]
    Ascending,
    Descending,
}

impl SortOrder {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ascending => tr!("Ascending", "Crescente"),
            Self::Descending => tr!("Descending", "Decrescente"),
        }
    }

    pub fn flipped(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }
}

/// Owned once per entry, including lossy names: comparisons never allocate,
/// even for non-UTF8 filenames. The original OsString remains untouched.
#[derive(Eq, PartialEq)]
struct NameKey {
    kind: (u8, String),
    name: String,
}

impl Ord for NameKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.kind.cmp(&other.kind).then_with(|| natural_cmp(&self.name, &other.name))
    }
}

impl PartialOrd for NameKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

fn name_key(entry: &Entry, key: SortKey) -> NameKey {
    let name = entry.name.to_string_lossy().into_owned();
    let kind = if key == SortKey::Kind && !entry.is_dir() {
        (1, entry.extension().unwrap_or_default())
    } else { (0, String::new()) };
    NameKey { kind, name }
}

pub fn sort_entries(entries: &mut [Entry], key: SortKey, order: SortOrder, folders_first: bool) {
    if matches!(key, SortKey::Name | SortKey::Kind) {
        // Cached-key sorting is stable, including names equivalent after lossy
        // decoding. Folder rank is outside Reverse so folders always stay first.
        let folder = |entry: &Entry| folders_first && !entry.is_dir();
        match order {
            SortOrder::Ascending => entries.sort_by_cached_key(|e| (folder(e), name_key(e, key))),
            SortOrder::Descending => entries.sort_by_cached_key(|e| (folder(e), std::cmp::Reverse(name_key(e, key)))),
        }
        return;
    }
    entries.sort_by(|a, b| {
        // Folders stay on top in both directions, as in Finder's default.
        let dir_order = b.is_dir().cmp(&a.is_dir());
        if folders_first && dir_order != Ordering::Equal {
            return dir_order;
        }

        let order_by_key = match key {
            SortKey::Name | SortKey::Kind => unreachable!("name keys were cached above"),
            SortKey::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
            SortKey::Modified => a.mtime.cmp(&b.mtime),
            SortKey::Added => a.changed.cmp(&b.changed),
            SortKey::Created => a.created.cmp(&b.created),
            SortKey::Accessed => a.accessed.cmp(&b.accessed),
        };

        match order {
            SortOrder::Ascending => order_by_key,
            SortOrder::Descending => order_by_key.reverse(),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use std::time::{Duration, SystemTime};

    fn file(name: &str, size: u64, secs: u64) -> Entry {
        let mut entry = Entry::new(name.into(), format!("/tmp/{name}").into(), EntryKind::File);
        entry.size = Some(size);
        entry.mtime = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        entry
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name.into(), format!("/tmp/{name}").into(), EntryKind::Dir)
    }

    #[test]
    fn sorts_by_the_date_it_arrived() {
        let at = |secs| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs));
        let mut old = file("old.txt", 1, 50);
        old.changed = at(10);
        let mut new = file("new.txt", 1, 5);
        new.changed = at(90);
        let mut entries = vec![new, old];
        sort_entries(&mut entries, SortKey::Added, SortOrder::Ascending, true);
        assert_eq!(entries[0].display_name(), "old.txt");
        sort_entries(&mut entries, SortKey::Added, SortOrder::Descending, true);
        assert_eq!(entries[0].display_name(), "new.txt");
    }

    #[test]
    fn dirs_stay_first_in_both_orders() {
        let mut entries = vec![file("b.txt", 2, 20), dir("zdir"), file("a.txt", 1, 10)];
        sort_entries(&mut entries, SortKey::Size, SortOrder::Ascending, true);
        assert_eq!(entries[0].display_name(), "zdir");
        sort_entries(&mut entries, SortKey::Size, SortOrder::Descending, true);
        assert_eq!(entries[0].display_name(), "zdir");
    }

    #[test]
    fn folders_mix_in_when_not_first() {
        let mut entries = vec![file("b.txt", 2, 20), dir("a-pasta"), file("c.txt", 1, 10)];
        sort_entries(&mut entries, SortKey::Name, SortOrder::Descending, false);
        let names: Vec<_> = entries.iter().map(|e| e.display_name()).collect();
        assert_eq!(names, vec!["c.txt", "b.txt", "a-pasta"]);
    }

    #[test]
    fn sorts_by_size_and_date() {
        let mut entries = vec![file("grande", 900, 10), file("pequeno", 10, 30), file("medio", 500, 20)];

        sort_entries(&mut entries, SortKey::Size, SortOrder::Ascending, true);
        let names: Vec<_> = entries.iter().map(|e| e.display_name()).collect();
        assert_eq!(names, vec!["pequeno", "medio", "grande"]);

        sort_entries(&mut entries, SortKey::Modified, SortOrder::Descending, true);
        let names: Vec<_> = entries.iter().map(|e| e.display_name()).collect();
        assert_eq!(names, vec!["pequeno", "medio", "grande"]);
    }

    #[test]
    fn sorts_by_name_naturally() {
        let mut entries = vec![file("arquivo10", 0, 0), file("arquivo2", 0, 0), file("arquivo1", 0, 0)];
        sort_entries(&mut entries, SortKey::Name, SortOrder::Ascending, true);
        let names: Vec<_> = entries.iter().map(|e| e.display_name()).collect();
        assert_eq!(names, vec!["arquivo1", "arquivo2", "arquivo10"]);
    }

    #[test]
    fn sorts_by_kind_grouping_extensions() {
        let mut entries = vec![file("a.zip", 0, 0), file("b.pdf", 0, 0), file("c.aac", 0, 0)];
        sort_entries(&mut entries, SortKey::Kind, SortOrder::Ascending, true);
        let names: Vec<_> = entries.iter().map(|e| e.display_name()).collect();
        assert_eq!(names, vec!["c.aac", "b.pdf", "a.zip"]);
    }

    #[test]
    fn stat_is_only_needed_for_size_and_date() {
        assert!(!SortKey::Name.needs_stat());
        assert!(SortKey::Size.needs_stat());
        assert!(SortKey::Modified.needs_stat());
    }
}

#[cfg(test)]
#[path = "sort_reference.rs"]
mod reference;
