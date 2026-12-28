//! Filesystem mutation receipts. Collection runs on the writing worker; only
//! owned paths cross into the size coordinator (including failed partial work).

use super::sizes;
use qk_core::{OpRequest, TrashDirs, UndoAction};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

#[derive(Clone)]
pub(crate) struct SizeInvalidator(pub(super) Sender<sizes::Request>);

impl SizeInvalidator {
    pub(crate) fn changed(&self, paths: Vec<PathBuf>) {
        self.send(Changes {
            paths,
            replaced: Vec::new(),
        });
    }

    pub(crate) fn rescan(&self, roots: Vec<PathBuf>) {
        self.send(Changes {
            paths: roots.clone(),
            replaced: roots,
        });
    }

    pub(crate) fn job(&self, inputs: &[PathBuf], undo: &[UndoAction], rescan: &[PathBuf], trash: &TrashDirs) {
        let mut changes = Changes {
            paths: inputs.to_vec(),
            replaced: rescan.to_vec(),
        };
        changes.paths.extend_from_slice(rescan);
        changes.undo(undo, trash);
        self.send(changes);
    }

    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        Self(std::sync::mpsc::channel().0)
    }

    pub(super) fn send(&self, changes: Changes) {
        if !changes.paths.is_empty() || !changes.replaced.is_empty() {
            let _ = self.0.send(sizes::Request::Touched(changes));
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Changes {
    pub paths: Vec<PathBuf>,
    /// A subtree was removed/replaced, so its old descendants cannot survive
    /// merely because their names and directory mtimes happen to match.
    pub replaced: Vec<PathBuf>,
}

impl Changes {
    fn entry(&mut self, path: &Path, replaced: bool) {
        self.paths.push(path.to_path_buf());
        if replaced {
            self.replaced.push(path.to_path_buf());
        }
    }

    fn invalidate_trash(&mut self, trash: &TrashDirs) {
        self.entry(&trash.files, false);
        self.entry(&trash.info, false);
        if trash.per_volume {
            for extra in TrashDirs::all_user() {
                if extra.files != trash.files {
                    self.entry(&extra.files, false);
                }
                if extra.info != trash.info {
                    self.entry(&extra.info, false);
                }
            }
        }
    }

    fn trash_entries(&mut self, info_files: &[PathBuf], trash: &TrashDirs) {
        for entry in qk_core::trash::find_in(trash, info_files) {
            self.entry(&entry.original, true);
            self.entry(&entry.trashed, true);
            self.entry(&entry.info_file, false);
        }
        // Includes orphan cleanup, failed writes and newly created trash dirs.
        self.invalidate_trash(trash);
    }

    pub fn request(request: &OpRequest, trash: &TrashDirs) -> Self {
        let mut changes = Self::default();
        match request {
            OpRequest::Copy { sources, dest_dir } | OpRequest::Move { sources, dest_dir } => {
                let moving = matches!(request, OpRequest::Move { .. });
                for source in sources {
                    if moving {
                        changes.entry(source, true);
                    }
                    if let Some(name) = source.file_name() {
                        changes.entry(&dest_dir.join(name), true);
                    }
                }
            }
            OpRequest::Trash { paths } | OpRequest::Delete { paths } => {
                for path in paths {
                    changes.entry(path, true);
                }
                if matches!(request, OpRequest::Trash { .. }) {
                    changes.invalidate_trash(trash);
                }
            }
            OpRequest::Rename { from, to } => {
                changes.entry(from, true);
                changes.entry(to, true);
            }
            OpRequest::CreateDir { parent, name } => changes.entry(&parent.join(name), false),
            OpRequest::CreateFile { parent, name, .. } => changes.entry(&parent.join(name), false),
            OpRequest::Symlink { dir, .. } => changes.entry(dir, false),
            OpRequest::RenameMany { pairs } => {
                for (from, to) in pairs { changes.entry(from, true); changes.entry(to, true); }
            }
            // The image file is read; the block device is outside the folder tree.
            OpRequest::WriteImage { .. } => {},
            OpRequest::CreateDirWith {
                parent,
                name,
                sources,
            } => {
                changes.entry(&parent.join(name), false);
                for source in sources {
                    changes.entry(source, true);
                }
            }
            // The input's parent also discovers a unique duplicate's name.
            OpRequest::Duplicate { paths } => changes.paths.extend(paths.iter().cloned()),
            OpRequest::Restore { info_files } | OpRequest::Purge { info_files } => {
                changes.trash_entries(info_files, trash)
            }
            OpRequest::SetAccess { path, .. }
            | OpRequest::ToggleExec { path }
            | OpRequest::ApplyAccessRecursive { root: path, .. }
            | OpRequest::RetargetSymlink { path, .. } => changes.entry(path, true),
            OpRequest::Compress { dest, .. } => changes.entry(dest, true),
            OpRequest::Extract { dest_dir, .. } | OpRequest::ExtractSelected { dest_dir, .. } => changes.entry(dest_dir, false),
            // The dedicated queue also reports each completed job below.
            OpRequest::Action { inputs, .. } => changes.paths.extend(inputs.iter().cloned()),
        }
        changes
    }

    pub fn undo(&mut self, actions: &[UndoAction], trash: &TrashDirs) {
        for action in actions {
            match action {
                UndoAction::RemoveCreated(path)
                | UndoAction::RemoveCreatedDir(path)
                | UndoAction::TrashCreated(path) => {
                    self.entry(path, true);
                    if matches!(action, UndoAction::TrashCreated(_) | UndoAction::RemoveCreated(_)) {
                        self.invalidate_trash(trash);
                    }
                }
                UndoAction::MoveBack { from, to } => {
                    self.entry(from, true);
                    self.entry(to, true);
                }
                UndoAction::RestoreTrash(info) => {
                    self.trash_entries(std::slice::from_ref(info), trash)
                }
                UndoAction::SetMode { path, .. } => self.entry(path, true),
                UndoAction::RenameMany(pairs) => {
                    for (from, to) in pairs { self.entry(from, true); self.entry(to, true); }
                }
            }
        }
    }
}

/// Resolve aliases on a reader, never on UI/coordinator. A removed entry still
/// has a resolvable parent; preserve its final OsStr without following links.
pub(super) fn resolve(mut changes: Changes, identities: &[(PathBuf, PathBuf)]) -> Changes {
    fn expand(paths: &mut Vec<PathBuf>, identities: &[(PathBuf, PathBuf)], replaced: bool) {
        let mut expanded = std::collections::HashSet::new();
        for path in paths.drain(..) {
            let mut physical = vec![path.clone()];
            if let Some(parent) = path.parent().and_then(|p| p.canonicalize().ok()) {
                if let Some(name) = path.file_name() {
                    physical.push(parent.join(name));
                }
            }
            // chmod and explicitly requested link roots also affect the target.
            physical.extend(path.canonicalize().ok());
            for actual in physical {
                for (alias, target) in identities {
                    if let Ok(relative) = actual.strip_prefix(target) {
                        expanded.insert(alias.join(relative));
                    } else if replaced && target.starts_with(&actual) {
                        // A replacement enclosing an independently measured root.
                        expanded.insert(alias.clone());
                    }
                }
                expanded.insert(actual);
            }
            expanded.insert(path);
        }
        paths.extend(expanded);
    }
    let mut current = identities.to_vec();
    // A root's FIRST read can still be in flight: no accepted result has
    // supplied its identity yet. Resolve wanted aliases here as well, retaining
    // the old identity in case a link/disk changed during that read.
    for (alias, _) in identities {
        if let Ok(target) = alias.canonicalize() {
            current.push((alias.clone(), target));
        }
    }
    expand(&mut changes.paths, &current, false);
    expand(&mut changes.replaced, &current, true);
    changes
}
