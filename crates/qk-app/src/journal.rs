//! Undo journal: what each operation did, so Ctrl+Z can reverse it.
//! Persisted as JSON lines so undo survives a restart.

use std::path::PathBuf;
use std::time::Instant;

use qk_core::UndoAction;
use serde::{Deserialize, Serialize};

use qk_core::places::data_dir;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalEntry {
    /// Numbers this session's entries (from 1), so redo can find the request
    /// behind one; entries from before it read as 0.
    #[serde(default)]
    pub id: u64,
    pub label: String,
    pub at: String,
    pub actions: Vec<UndoAction>,
    /// When the operation ended, for entries of this session: a quick action
    /// reaches the journal from its own thread, maybe after a copy that ended
    /// later, and still goes under it.
    #[serde(skip)]
    pub finished: Option<Instant>,
}

pub struct Journal {
    path: PathBuf,
    entries: Vec<JournalEntry>,
    last_id: u64,
}

impl Journal {
    /// Explicit path, used by tests so they never touch the real journal.
    pub fn at(path: PathBuf) -> Self {
        let mut journal = Self { path, entries: Vec::new(), last_id: 0 };
        journal.reload();
        journal
    }

    /// Kept in memory only: the file picker's window, which must not rewrite
    /// the journal of a Quack window running beside it.
    pub fn memory() -> Self {
        Self { path: PathBuf::new(), entries: Vec::new(), last_id: 0 }
    }

    pub fn load() -> Self {
        Self::at(data_dir().join("journal.jsonl"))
    }

    fn reload(&mut self) {
        self.entries.clear();
        if let Ok(text) = std::fs::read_to_string(&self.path) {
            for line in text.lines() {
                if let Ok(mut entry) = serde_json::from_str::<JournalEntry>(line) {
                    // Another session's numbers mean nothing here.
                    entry.id = 0;
                    self.entries.push(entry);
                }
            }
        }
    }

    /// Returns the new entry's id; nothing to undo makes no entry.
    pub fn push(&mut self, label: impl Into<String>, actions: Vec<UndoAction>) -> Option<u64> {
        self.push_finished(label, actions, Instant::now())
    }

    /// Inserts the undo entry in the order operations finished across workers.
    pub fn push_finished(&mut self, label: impl Into<String>, actions: Vec<UndoAction>, finished: Instant) -> Option<u64> {
        if actions.is_empty() {
            return None;
        }
        self.last_id += 1;
        let entry = JournalEntry {
            id: self.last_id,
            label: label.into(),
            at: chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
            actions,
            finished: Some(finished),
        };
        let at = self.entries.iter().rposition(|e| e.finished.is_none_or(|ended| ended <= finished)).map_or(0, |i| i + 1);
        self.entries.insert(at, entry);
        if self.entries.len() > 100 {
            let excess = self.entries.len() - 100;
            self.entries.drain(0..excess);
        }
        self.save();
        Some(self.last_id)
    }

    /// Whether the entry `id` of this session is still there to undo.
    pub fn holds(&self, id: u64) -> bool {
        id != 0 && self.entries.iter().any(|entry| entry.id == id)
    }

    pub fn take_last(&mut self) -> Option<JournalEntry> {
        let entry = self.entries.pop();
        if entry.is_some() {
            self.save();
        }
        entry
    }

    /// Drops the undo steps that would restore these trashed items: they left
    /// the trash another way (restored or deleted for good from it).
    pub fn forget_trashed(&mut self, info_files: &[PathBuf]) {
        let before: usize = self.entries.iter().map(|e| e.actions.len()).sum();
        for entry in &mut self.entries {
            let had = entry.actions.len();
            entry.actions.retain(
                |action| !matches!(action, UndoAction::RestoreTrash(info) if info_files.contains(info)),
            );
            // What is left no longer undoes the whole request: redo would redo too much.
            if entry.actions.len() != had {
                entry.id = 0;
            }
        }
        self.entries.retain(|entry| !entry.actions.is_empty());
        if self.entries.iter().map(|e| e.actions.len()).sum::<usize>() != before {
            self.save();
        }
    }

    /// Used by the status bar hint and by tests.
    #[allow(dead_code)]
    pub fn last_label(&self) -> Option<&str> {
        self.entries.last().map(|entry| entry.label.as_str())
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    fn save(&self) {
        if self.path.as_os_str().is_empty() {
            return;
        }
        if let Err(err) = self.try_save() {
            qk_core::log::warn("journal", format_args!("failed to save {}: {err}", self.path.display()));
        }
    }

    fn try_save(&self) -> std::io::Result<()> {
        use std::io::Write;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut text = String::new();
        for entry in &self.entries {
            if let Ok(line) = serde_json::to_string(entry) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        let mut temp = self.path.as_os_str().to_os_string();
        temp.push(format!(".{}.tmp", std::process::id()));
        let temp = PathBuf::from(temp);
        let mut file = std::fs::File::create(&temp)?;
        let written = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
        drop(file);
        if let Err(err) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        std::fs::rename(&temp, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })?;
        if let Some(parent) = self.path.parent() {
            qk_core::fsutil::sync_dir(parent);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_that_ended_earlier_goes_under_one_that_ended_later() {
        let mut journal = Journal::memory();
        let action = |p: &str| vec![UndoAction::TrashCreated(PathBuf::from(p))];
        let converted = Instant::now();
        let copied = converted + std::time::Duration::from_millis(5);
        // The copy ended later but reached the journal first.
        journal.push_finished("copying 1 item", action("/c"), copied);
        journal.push_finished("converting 1 item", action("/a"), converted);
        assert_eq!(journal.last_label(), Some("copying 1 item"));
        assert_eq!(journal.take_last().map(|e| e.label), Some("copying 1 item".into()));
        assert_eq!(journal.last_label(), Some("converting 1 item"));
    }

    #[test]
    fn entries_survive_a_reload_and_can_be_taken_back() {
        let path = std::env::temp_dir().join(format!("quack-journal-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let mut journal = Journal::at(path.clone());
        journal.push("copiar 2 itens", vec![UndoAction::RemoveCreated(PathBuf::from("/tmp/x"))]);
        journal.push("mover 1 item", vec![UndoAction::MoveBack {
            from: PathBuf::from("/tmp/b"),
            to: PathBuf::from("/tmp/a"),
        }]);

        let mut reloaded = Journal::at(path.clone());
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded.last_label(), Some("mover 1 item"));

        let entry = reloaded.take_last().expect("undoes the last one");
        assert_eq!(entry.actions.len(), 1);
        assert_eq!(reloaded.len(), 1);

        let after = Journal::at(path.clone());
        assert_eq!(after.len(), 1, "take_last precisa persistir");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn forgets_restores_of_items_that_left_the_trash() {
        let dir = std::env::temp_dir().join(format!("quack-journal-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut journal = Journal::at(dir.join("journal.jsonl"));
        let (a, b) = (PathBuf::from("/t/info/a.trashinfo"), PathBuf::from("/t/info/b.trashinfo"));
        journal.push("lixeira", vec![UndoAction::RestoreTrash(a.clone())]);
        let both = journal
            .push("lixeira", vec![UndoAction::RestoreTrash(a.clone()), UndoAction::RestoreTrash(b.clone())])
            .unwrap();
        assert!(journal.holds(both));
        journal.forget_trashed(std::slice::from_ref(&a));
        assert_eq!(journal.len(), 1);
        // Cut short, it no longer undoes the whole request: redo must not offer it.
        assert!(!journal.holds(both));
        let last = journal.take_last().unwrap();
        assert!(matches!(last.actions.as_slice(), [UndoAction::RestoreTrash(info)] if *info == b));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
