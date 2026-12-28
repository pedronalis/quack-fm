//! Several items selected in the focused folder. The column's `selected` stays
//! the cursor (what the pane, Quick Look and the arrows act on); this set adds
//! the other marked rows, and always holds the cursor.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use qk_core::Entry;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Where a Shift range starts: the last plain or Ctrl click.
    pub anchor: Option<usize>,
    pub items: BTreeSet<usize>,
    /// The folder the indices belong to.
    pub dir: PathBuf,
    /// The same selection by path, so a new listing of the folder (a reload
    /// leaves no old entries to compare with) finds the same files. `None`
    /// after a change, until [`Selection::remember`] runs again.
    remembered: Option<Remembered>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Remembered {
    items: Vec<PathBuf>,
    anchor: Option<PathBuf>,
    cursor: Option<(usize, PathBuf)>,
}

impl Selection {
    /// Just the cursor, or nothing.
    pub fn reset(&mut self, dir: &Path, cursor: Option<usize>) {
        self.dir = dir.to_path_buf();
        self.anchor = cursor;
        self.items = cursor.into_iter().collect();
        self.remembered = None;
    }

    /// Keeps the set honest after something else moved the cursor (a plain
    /// click, an arrow, navigation): the set collapses to the cursor.
    pub fn follow(&mut self, dir: &Path, cursor: Option<usize>) {
        if !self.holds(dir, cursor) {
            self.reset(dir, cursor);
        }
    }

    /// Whether the set still belongs to this folder and cursor.
    pub fn holds(&self, dir: &Path, cursor: Option<usize>) -> bool {
        self.dir == dir
            && match cursor {
                Some(index) => self.items.contains(&index),
                None => self.items.is_empty(),
            }
    }

    pub fn is_multiple(&self) -> bool {
        self.items.len() > 1
    }

    /// Ctrl+click: adds or removes one item. Returns the new cursor: the
    /// clicked item when added; when the cursor itself is removed, its nearest
    /// marked neighbour; otherwise the cursor stays.
    pub fn toggle(&mut self, index: usize, cursor: Option<usize>) -> Option<usize> {
        self.anchor = Some(index);
        self.remembered = None;
        if !self.items.remove(&index) {
            self.items.insert(index);
            return Some(index);
        }
        if cursor.is_some_and(|c| c != index && self.items.contains(&c)) {
            return cursor;
        }
        self.items.range(..index).next_back().or_else(|| self.items.range(index..).next()).copied()
    }

    /// Shift+click and Shift+arrows: everything from the anchor to `index`.
    pub fn extend_to(&mut self, index: usize) -> Option<usize> {
        let anchor = *self.anchor.get_or_insert(index);
        let (low, high) = if anchor <= index { (anchor, index) } else { (index, anchor) };
        self.items = (low..=high).collect();
        self.remembered = None;
        Some(index)
    }

    /// Ctrl+Shift+click: adds everything from the anchor to `index` and
    /// keeps the rest; the anchor stays for the next range.
    pub fn add_range(&mut self, index: usize) -> Option<usize> {
        let anchor = *self.anchor.get_or_insert(index);
        let (low, high) = if anchor <= index { (anchor, index) } else { (index, anchor) };
        self.items.extend(low..=high);
        self.remembered = None;
        Some(index)
    }

    /// The selection rectangle: exactly `items` in `dir`. The cursor stays
    /// inside the set: the asked one if it is there, else the first item.
    /// Returns the cursor kept.
    pub fn set(&mut self, dir: &Path, items: BTreeSet<usize>, cursor: Option<usize>) -> Option<usize> {
        let cursor = cursor.filter(|c| items.contains(c)).or_else(|| items.first().copied());
        self.dir = dir.to_path_buf();
        self.items = items;
        self.anchor = cursor;
        self.remembered = None;
        cursor
    }

    /// Ctrl+A.
    pub fn all(&mut self, count: usize, cursor: Option<usize>) -> Option<usize> {
        self.items = (0..count).collect();
        self.remembered = None;
        let cursor = cursor.or((count > 0).then_some(0));
        if self.anchor.is_none() {
            self.anchor = cursor;
        }
        cursor
    }

    /// Notes the paths behind the indices, once per change (or cursor move),
    /// while `entries` is still the listing they point into.
    pub fn remember(&mut self, entries: &[Entry], cursor: Option<usize>) {
        if !self.is_multiple() {
            self.remembered = None;
            return;
        }
        let fresh = self.remembered.as_ref().is_some_and(|r| r.cursor.as_ref().map(|c| c.0) == cursor);
        if fresh {
            return;
        }
        let path = |index: usize| entries.get(index).map(|e| e.path.clone());
        self.remembered = Some(Remembered {
            items: self.items.iter().filter_map(|&i| path(i)).collect(),
            anchor: self.anchor.and_then(path),
            cursor: cursor.and_then(|i| path(i).map(|p| (i, p))),
        });
    }

    /// The same files in a new listing of the folder: files that went away
    /// drop out. Returns the cursor's new index, if it is still there.
    pub fn remap(&mut self, after: &[Entry]) -> Option<usize> {
        let remembered = self.remembered.take()?;
        let index: HashMap<&Path, usize> =
            after.iter().enumerate().map(|(i, e)| (e.path.as_path(), i)).collect();
        let find = |path: &PathBuf| index.get(path.as_path()).copied();
        self.items = remembered.items.iter().filter_map(find).collect();
        self.anchor = remembered.anchor.as_ref().and_then(find);
        remembered.cursor.as_ref().and_then(|(_, path)| find(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[usize]) -> BTreeSet<usize> {
        items.iter().copied().collect()
    }

    fn entries(names: &[&str]) -> Vec<Entry> {
        names
            .iter()
            .map(|name| Entry::new((*name).into(), PathBuf::from("/d").join(name), qk_core::EntryKind::File))
            .collect()
    }

    #[test]
    fn ctrl_click_adds_and_removes() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(2));
        assert_eq!(s.toggle(5, Some(2)), Some(5));
        assert_eq!(s.toggle(7, Some(5)), Some(7));
        assert_eq!(s.items, set(&[2, 5, 7]));
        // Removing the cursor hands it to the nearest marked neighbour.
        assert_eq!(s.toggle(7, Some(7)), Some(5));
        assert_eq!(s.items, set(&[2, 5]));
        assert_eq!(s.toggle(2, Some(5)), Some(5));
        assert_eq!(s.toggle(5, Some(5)), None);
        assert!(s.items.is_empty());
    }

    #[test]
    fn removing_another_item_keeps_the_cursor() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(2));
        s.toggle(5, Some(2));
        s.toggle(7, Some(5));
        assert_eq!(s.toggle(2, Some(7)), Some(7));
        assert_eq!(s.items, set(&[5, 7]));
    }

    #[test]
    fn shift_extends_from_the_anchor_both_ways() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(4));
        s.extend_to(7);
        assert_eq!(s.items, set(&[4, 5, 6, 7]));
        s.extend_to(2);
        assert_eq!(s.items, set(&[2, 3, 4]));
        // A Ctrl+click moves the anchor; the next range starts there.
        s.toggle(9, Some(2));
        s.extend_to(11);
        assert_eq!(s.items, set(&[9, 10, 11]));
    }

    #[test]
    fn ctrl_shift_adds_a_range_and_keeps_the_rest() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(1));
        s.toggle(8, Some(1));
        // The anchor is 8 now; 8..=10 joins 1 and 8.
        assert_eq!(s.add_range(10), Some(10));
        assert_eq!(s.items, set(&[1, 8, 9, 10]));
        assert_eq!(s.add_range(6), Some(6));
        assert_eq!(s.items, set(&[1, 6, 7, 8, 9, 10]));
        assert_eq!(s.anchor, Some(8));
    }

    #[test]
    fn the_rectangle_sets_the_items_and_keeps_the_cursor_inside() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(1));
        assert_eq!(s.set(Path::new("/d"), set(&[3, 4, 5]), Some(1)), Some(3));
        assert_eq!(s.items, set(&[3, 4, 5]));
        assert_eq!(s.set(Path::new("/d"), set(&[3, 4, 5]), Some(4)), Some(4));
        assert!(s.holds(Path::new("/d"), Some(4)));
        // Ctrl keeps what was there: the app hands the union.
        let base = set(&[0, 9]);
        let band = set(&[4, 5]);
        let both: BTreeSet<usize> = base.union(&band).copied().collect();
        assert_eq!(s.set(Path::new("/d"), both, Some(9)), Some(9));
        assert_eq!(s.items, set(&[0, 4, 5, 9]));
        assert_eq!(s.set(Path::new("/d"), BTreeSet::new(), Some(9)), None);
        assert!(s.holds(Path::new("/d"), None));
    }

    #[test]
    fn select_all_keeps_the_cursor() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(3));
        assert_eq!(s.all(5, Some(3)), Some(3));
        assert_eq!(s.items, set(&[0, 1, 2, 3, 4]));
        let mut empty = Selection::default();
        assert_eq!(empty.all(0, None), None);
    }

    #[test]
    fn a_plain_move_or_another_folder_collapses_the_set() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(1));
        s.extend_to(3);
        // The cursor is still inside the set: nothing changes.
        s.follow(Path::new("/d"), Some(2));
        assert_eq!(s.items.len(), 3);
        // An arrow moved it outside.
        s.follow(Path::new("/d"), Some(6));
        assert_eq!(s.items, set(&[6]));
        s.follow(Path::new("/e"), Some(6));
        assert_eq!(s.dir, PathBuf::from("/e"));
        s.follow(Path::new("/e"), None);
        assert!(s.items.is_empty());
    }

    #[test]
    fn a_new_listing_keeps_the_same_files() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(0));
        s.extend_to(2);
        let before = entries(&["a", "b", "c"]);
        s.remember(&before, Some(2));
        // "b" was deleted and "0" appeared at the top; the old listing is gone.
        let after = entries(&["0", "a", "c"]);
        assert_eq!(s.remap(&after), Some(2));
        assert_eq!(s.items, set(&[1, 2]));
        assert_eq!(s.anchor, Some(1));
    }

    #[test]
    fn remember_follows_the_cursor() {
        let mut s = Selection::default();
        s.reset(Path::new("/d"), Some(0));
        s.extend_to(2);
        let before = entries(&["a", "b", "c"]);
        s.remember(&before, Some(2));
        // The cursor moved inside the set without changing it.
        s.remember(&before, Some(1));
        let after = entries(&["b", "c", "a"]);
        assert_eq!(s.remap(&after), Some(0));
        assert_eq!(s.items, set(&[0, 1, 2]));
    }
}
