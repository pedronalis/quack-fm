//! The trash as a place: what the worker last read from it, newest first,
//! and the rows the trash view draws.

use std::cmp::Reverse;
use std::path::PathBuf;

use qk_core::trash::TrashEntry;
use qk_core::{Entry, EntryKind, format_relative, format_size};
use qk_ui::preview::home_relative;
use qk_ui::trash_view::TrashRow;

/// Deleting for good waits for a yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    /// One item, named as the question names it.
    Purge {
        info_file: PathBuf,
        name: String,
    },
    Empty(Vec<PathBuf>),
}

#[derive(Default)]
pub struct TrashPlace {
    /// `None` until the first read arrives.
    items: Option<Vec<TrashEntry>>,
    pub rows: Vec<TrashRow>,
    pub selected: Option<usize>,
    /// The trash is on screen and its read was asked for.
    pub shown: bool,
    pub confirm: Option<Confirm>,
    /// The trash as the shown items were read ([`qk_core::trash::trash_stamp`]),
    /// and the one a read already on its way was asked for.
    stamp: Option<u64>,
    asked: Option<u64>,
    /// The selection moved by keyboard: the list brings it into view.
    pub scroll_pending: bool,
}

impl TrashPlace {
    /// Takes a new read; the selected item stays selected, or the one that
    /// took its place when it left.
    pub fn fill(&mut self, mut items: Vec<TrashEntry>, stamp: u64) {
        self.stamp = Some(stamp);
        self.asked = None;
        let kept = self.selected_item().map(|e| e.info_file.clone());
        items.sort_by_key(|e| (Reverse(e.deleted_time()), e.original.clone()));
        self.selected = match kept {
            _ if items.is_empty() => None,
            Some(info) => items
                .iter()
                .position(|e| e.info_file == info)
                .or_else(|| self.selected.map(|i| i.min(items.len() - 1))),
            None => Some(0),
        };
        self.rows = items.iter().map(row).collect();
        self.items = Some(items);
    }

    /// Whether the trash changed since the shown read and no newer read is
    /// on its way; marks one as asked when so.
    pub fn wants_read(&mut self, stamp: u64) -> bool {
        if !self.shown || self.stamp == Some(stamp) || self.asked == Some(stamp) {
            return false;
        }
        self.asked = Some(stamp);
        true
    }

    /// "23 items · 4.2 GB"; `None` before the first read.
    pub fn summary(&self) -> Option<String> {
        let items = self.items.as_ref()?;
        Some(format!(
            "{} · {}",
            qk_ui::status_bar::count(items.len(), "item", tr!("items", "itens")),
            format_size(self.total())
        ))
    }

    pub fn total(&self) -> u64 {
        self.items.iter().flatten().fold(0u64, |acc, e| acc.saturating_add(e.size))
    }

    pub fn selected_item(&self) -> Option<&TrashEntry> {
        self.selected.and_then(|i| self.items.as_ref()?.get(i))
    }

    pub fn selected_row(&self) -> Option<&TrashRow> {
        self.selected.and_then(|i| self.rows.get(i))
    }

    /// Every `.trashinfo` listed, for emptying exactly what is on screen.
    pub fn all_info_files(&self) -> Vec<PathBuf> {
        self.items.iter().flatten().map(|e| e.info_file.clone()).collect()
    }

    pub fn step(&mut self, delta: i64) -> bool {
        let count = self.rows.len() as i64;
        if count == 0 {
            return false;
        }
        let at = self.selected.map_or(if delta > 0 { -1 } else { count }, |i| i as i64);
        let next = (at + delta).clamp(0, count - 1) as usize;
        let moved = self.selected != Some(next);
        self.selected = Some(next);
        self.scroll_pending = true;
        moved
    }
}

fn row(item: &TrashEntry) -> TrashRow {
    let name = item
        .original
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| item.trashed.as_os_str().into());
    let kind = if item.is_dir { EntryKind::Dir } else { EntryKind::File };
    let mut entry = Entry::new(name, item.trashed.clone(), kind);
    entry.size = Some(item.size);
    entry.mtime = item.mtime;
    TrashRow {
        entry,
        from: item.original.parent().map(home_relative).unwrap_or_default(),
        deleted: item.deleted_time().map(format_relative).unwrap_or_else(|| "—".to_string()),
        size: format_size(item.size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, deleted: &str) -> TrashEntry {
        TrashEntry {
            trashed: PathBuf::from(format!("/t/files/{name}")),
            original: PathBuf::from(format!("/home/x/{name}")),
            info_file: PathBuf::from(format!("/t/info/{name}.trashinfo")),
            deleted_at: Some(deleted.to_string()),
            size: 10,
            is_dir: false,
            mtime: None,
        }
    }

    #[test]
    fn newest_first_and_the_selection_follows_its_item() {
        let mut place = TrashPlace::default();
        place.fill(vec![item("a", "2026-10-01T10:00:00"), item("b", "2026-10-02T10:00:00")], 0);
        assert_eq!(place.rows[0].entry.display_name(), "b");
        assert_eq!(place.selected, Some(0));
        place.step(1);
        // "a" stays selected when something newer arrives above it.
        place.fill(
            vec![
                item("a", "2026-10-01T10:00:00"),
                item("b", "2026-10-02T10:00:00"),
                item("c", "2026-10-03T10:00:00"),
            ],
            0,
        );
        assert_eq!(place.selected_row().map(|r| r.entry.display_name()), Some(std::borrow::Cow::Borrowed("a")));
        // Restored: the row that took its place is selected.
        place.fill(vec![item("b", "2026-10-02T10:00:00"), item("c", "2026-10-03T10:00:00")], 0);
        assert_eq!(place.selected, Some(1));
        place.fill(Vec::new(), 0);
        assert_eq!(place.selected, None);
        assert_eq!(place.summary().as_deref(), Some("0 items · 0 B"));
    }

    #[test]
    fn reads_again_once_per_change_while_shown() {
        let mut place = TrashPlace::default();
        assert!(!place.wants_read(1));
        place.shown = true;
        place.fill(Vec::new(), 1);
        assert!(!place.wants_read(1));
        assert!(place.wants_read(2));
        assert!(!place.wants_read(2));
    }

    #[test]
    fn fill_clears_stale_asked_stamp_so_revisited_stamp_reloads() {
        let mut place = TrashPlace { shown: true, ..Default::default() };
        assert!(place.wants_read(10));
        place.fill(Vec::new(), 12);
        assert!(place.wants_read(10));
    }
}
