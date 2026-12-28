//! Back/forward navigation history, one per tab.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct History {
    entries: Vec<PathBuf>,
    index: usize,
    limit: usize,
}

impl History {
    pub fn new(root: PathBuf) -> Self {
        Self { entries: vec![root], index: 0, limit: 200 }
    }

    pub fn current(&self) -> Option<&Path> {
        self.entries.get(self.index).map(PathBuf::as_path)
    }

    /// Records a new location, dropping whatever was ahead of it.
    pub fn push(&mut self, path: PathBuf) {
        if self.current() == Some(path.as_path()) {
            return;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(path);
        self.index = self.entries.len() - 1;
        if self.entries.len() > self.limit {
            let excess = self.entries.len() - self.limit;
            self.entries.drain(0..excess);
            self.index = self.index.saturating_sub(excess);
        }
    }

    pub fn back(&mut self) -> Option<PathBuf> {
        if self.index == 0 {
            return None;
        }
        self.index -= 1;
        self.current().map(PathBuf::from)
    }

    pub fn forward(&mut self) -> Option<PathBuf> {
        if self.index + 1 >= self.entries.len() {
            return None;
        }
        self.index += 1;
        self.current().map(PathBuf::from)
    }

    pub fn can_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history() -> History {
        History::new(PathBuf::from("/a"))
    }

    #[test]
    fn starts_with_one_entry_and_no_navigation() {
        let history = history();
        assert_eq!(history.current(), Some(Path::new("/a")));
        assert!(!history.can_back());
        assert!(!history.can_forward());
    }

    #[test]
    fn walks_back_and_forward() {
        let mut history = history();
        history.push(PathBuf::from("/b"));
        history.push(PathBuf::from("/c"));
        assert!(history.can_back());
        assert_eq!(history.back(), Some(PathBuf::from("/b")));
        assert_eq!(history.back(), Some(PathBuf::from("/a")));
        assert_eq!(history.back(), None);
        assert_eq!(history.forward(), Some(PathBuf::from("/b")));
        assert_eq!(history.forward(), Some(PathBuf::from("/c")));
        assert_eq!(history.forward(), None);
    }

    #[test]
    fn pushing_after_back_drops_the_future() {
        let mut history = history();
        history.push(PathBuf::from("/b"));
        history.push(PathBuf::from("/c"));
        history.back();
        history.push(PathBuf::from("/d"));
        assert!(!history.can_forward());
        assert_eq!(history.current(), Some(Path::new("/d")));
        assert_eq!(history.back(), Some(PathBuf::from("/b")));
    }

    #[test]
    fn consecutive_duplicates_are_ignored() {
        let mut history = history();
        history.push(PathBuf::from("/a"));
        assert!(!history.can_back());
    }

    #[test]
    fn old_entries_are_dropped_past_the_limit() {
        let mut history = History::new(PathBuf::from("/0"));
        for i in 1..250 {
            history.push(PathBuf::from(format!("/{i}")));
        }
        assert_eq!(history.entries.len(), 200);
        assert_eq!(history.current(), Some(Path::new("/249")));
    }
}
