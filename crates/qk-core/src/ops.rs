//! The operations engine: copy, move, trash, delete, rename, mkdir.
//!
//! Synchronous by design; the app runs it on a worker thread. Conflict decisions
//! are not guessed: with [`ConflictPolicy::Ask`] the engine refuses to touch
//! anything and reports what it found, so the UI can ask.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::fsutil::{
    copy_file_with_progress, hash_file, is_cross_device, path_size, path_taken, remove_tree,
    rename_noreplace, sync_dir, unique_path, unique_path_os,
};
use crate::trash::{self, TrashDirs};

/// Password held in memory and zeroed on drop. Never prints its contents.
#[derive(Clone, Default)]
pub struct SecretString(Vec<u8>);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into().into_bytes())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: mutable reference to owned Vec buffer.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<secret>")
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for SecretString {}

/// Supported output formats for compression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArchiveFormat {
    #[default]
    Zip,
    TarZst,
    TarGz,
    TarXz,
    SevenZip,
}

impl ArchiveFormat {
    pub const ALL: [ArchiveFormat; 5] = [
        Self::Zip,
        Self::TarZst,
        Self::TarGz,
        Self::TarXz,
        Self::SevenZip,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::TarZst => ".tar.zst",
            Self::TarGz => ".tar.gz",
            Self::TarXz => ".tar.xz",
            Self::SevenZip => ".7z",
        }
    }

    pub fn extension(self) -> &'static str {
        self.label()
    }

    pub fn supports_password(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZip)
    }
}

/// Format, level (`0..=9`) and optional password for [`OpRequest::Compress`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompressOptions {
    pub format: ArchiveFormat,
    pub level: u8,
    pub password: Option<SecretString>,
}

impl Default for CompressOptions {
    fn default() -> Self {
        Self {
            format: ArchiveFormat::Zip,
            level: 6,
            password: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpRequest {
    Compress { sources: Vec<PathBuf>, dest: PathBuf, options: CompressOptions },
    Extract { archive: PathBuf, dest_dir: PathBuf, password: Option<SecretString> },
    ExtractSelected { archive: PathBuf, dest_dir: PathBuf, entries: Vec<PathBuf>, password: Option<SecretString> },
    Copy { sources: Vec<PathBuf>, dest_dir: PathBuf },
    Move { sources: Vec<PathBuf>, dest_dir: PathBuf },
    Trash { paths: Vec<PathBuf> },
    Delete { paths: Vec<PathBuf> },
    Rename { from: PathBuf, to: PathBuf },
    CreateDir { parent: PathBuf, name: String },
    /// A new folder in `parent` with `sources` moved into it.
    CreateDirWith { parent: PathBuf, name: String, sources: Vec<PathBuf> },
    /// A copy of each item next to it, "nome 2.ext".
    Duplicate { paths: Vec<PathBuf> },
    /// Puts trashed items back, named by their `.trashinfo`.
    Restore { info_files: Vec<PathBuf> },
    /// Deletes trashed items for good.
    Purge { info_files: Vec<PathBuf> },
    /// Sets what one class of users may do with one item (`chmod`), from
    /// the bits the item has when the operation runs.
    SetAccess { path: PathBuf, class: crate::perms::Class, access: crate::perms::Access },
    /// Flips the owner execute bit (`0o100`) on a regular file (symlink-safe).
    ToggleExec { path: PathBuf },
    /// Applies class access recursively under `root`, skipping symlinks.
    ApplyAccessRecursive { root: PathBuf, mode: u32 },
    /// Atomically replaces a symlink's target without touching the target itself.
    RetargetSymlink { path: PathBuf, target: PathBuf },
    /// Writes a disk image (`.iso`, `.img`) over the whole of `device`. The
    /// disk service opens the device and runs [`write_image`]; [`execute`]
    /// refuses it.
    WriteImage { image: PathBuf, device: PathBuf, expected_size: u64 },
    /// A new file in `parent` under a free name, empty or a copy of `template`.
    CreateFile { parent: PathBuf, name: OsString, template: Option<PathBuf> },
    /// A link to each target in `dir`, "nome (atalho).ext".
    Symlink { targets: Vec<PathBuf>, dir: PathBuf },
    /// Many renames as one: all happen or none; items may trade names.
    RenameMany { pairs: Vec<(PathBuf, PathBuf)> },
    /// A quick action (convert, compress…) on each input, or on all of them
    /// at once when it merges; its results land beside the inputs.
    Action { action: crate::actions::Action, inputs: Vec<PathBuf> },
}

impl OpRequest {
    /// Short description used in the UI ("Copying 3 items...").
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Compress { .. } => tr!("Compressing", "Compactando"),
            Self::Extract { .. } | Self::ExtractSelected { .. } => tr!("Extracting", "Extraindo"),
            Self::Copy { .. } => tr!("Copying", "Copiando"),
            Self::Move { .. } => tr!("Moving", "Movendo"),
            Self::Trash { .. } => tr!("Moving to Trash", "Movendo para a lixeira"),
            Self::Delete { .. } => tr!("Deleting", "Apagando"),
            Self::Rename { .. } => tr!("Renaming", "Renomeando"),
            Self::CreateDir { .. } => tr!("Creating folder", "Criando pasta"),
            Self::CreateDirWith { .. } => tr!("Grouping", "Agrupando"),
            Self::Duplicate { .. } => tr!("Duplicating", "Duplicando"),
            Self::Restore { .. } => tr!("Restoring", "Restaurando"),
            Self::Purge { .. } => tr!("Deleting", "Apagando"),
            Self::SetAccess { .. } | Self::ToggleExec { .. } | Self::ApplyAccessRecursive { .. } => tr!("Changing permissions", "Alterando permissões"),
            Self::RetargetSymlink { .. } => tr!("Editing link", "Editando link"),
            Self::WriteImage { .. } => tr!("Writing", "Gravando"),
            Self::CreateFile { .. } => tr!("Creating file", "Criando arquivo"),
            Self::Symlink { .. } => tr!("Creating link", "Criando atalho"),
            Self::RenameMany { .. } => tr!("Renaming", "Renomeando"),
            Self::Action { action, .. } => action.verb(),
        }
    }

    pub fn item_count(&self) -> usize {
        match self {
            Self::Compress { sources, .. } | Self::Copy { sources, .. } | Self::Move { sources, .. } | Self::CreateDirWith { sources, .. } => {
                sources.len()
            }
            Self::Trash { paths } | Self::Delete { paths } | Self::Duplicate { paths } => paths.len(),
            Self::Symlink { targets, .. } => targets.len(),
            Self::RenameMany { pairs } => pairs.len(),
            Self::Action { inputs, .. } => inputs.len(),
            Self::Restore { info_files } | Self::Purge { info_files } => info_files.len(),
            Self::Extract { .. }
            | Self::ExtractSelected { .. }
            | Self::Rename { .. }
            | Self::CreateDir { .. }
            | Self::SetAccess { .. }
            | Self::ToggleExec { .. }
            | Self::ApplyAccessRecursive { .. }
            | Self::RetargetSymlink { .. }
            | Self::WriteImage { .. }
            | Self::CreateFile { .. } => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    /// Report the conflicts and do nothing.
    #[default]
    Ask,
    Replace,
    /// Combines folder contents instead of wiping the target directory.
    /// For files, behaves like [`Self::Replace`].
    Merge,
    KeepBoth,
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub source: PathBuf,
    pub target: PathBuf,
    pub target_is_dir: bool,
    pub source_is_dir: bool,
    pub source_size: u64,
    pub target_size: u64,
    pub source_mtime: Option<std::time::SystemTime>,
    pub target_mtime: Option<std::time::SystemTime>,
}

impl Conflict {
    /// Describes `source` landing on the existing `target` without following symlinks.
    pub fn between(source: &Path, target: &Path) -> Self {
        let src_meta = std::fs::symlink_metadata(source).ok();
        let dst_meta = std::fs::symlink_metadata(target).ok();
        Conflict {
            source: source.to_path_buf(),
            target: target.to_path_buf(),
            target_is_dir: dst_meta.as_ref().is_some_and(|m| m.file_type().is_dir()),
            source_is_dir: src_meta.as_ref().is_some_and(|m| m.file_type().is_dir()),
            source_size: path_size(source),
            target_size: path_size(target),
            source_mtime: src_meta.and_then(|m| m.modified().ok()),
            target_mtime: dst_meta.and_then(|m| m.modified().ok()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpProgress {
    pub item: usize,
    pub items: usize,
    pub current: PathBuf,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum UndoAction {
    /// Remove something this operation created (sent to trash; links unlinked).
    RemoveCreated(#[serde(with = "native_path")] PathBuf),
    /// Archives are recoverable when undone, rather than deleted permanently.
    TrashCreated(#[serde(with = "native_path")] PathBuf),
    /// Remove a folder this operation created, only if it is empty again:
    /// whatever was put in it meanwhile stays, and so does the folder.
    RemoveCreatedDir(#[serde(with = "native_path")] PathBuf),
    /// Move something back (move or rename).
    MoveBack {
        #[serde(with = "native_path")]
        from: PathBuf,
        #[serde(with = "native_path")]
        to: PathBuf,
    },
    /// Restore a trashed item from its `.trashinfo`.
    RestoreTrash(#[serde(with = "native_path")] PathBuf),
    /// Put the permission bits back.
    SetMode {
        #[serde(with = "native_path")]
        path: PathBuf,
        mode: u32,
    },
    /// Many renames back, as one (they may trade names).
    RenameMany(#[serde(with = "native_pairs")] Vec<(PathBuf, PathBuf)>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpOutcome {
    pub completed: usize,
    pub skipped: usize,
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
    pub undo: Vec<UndoAction>,
    /// Copies that failed the optional hash check.
    pub corrupted: Vec<PathBuf>,
    /// What "Copy text" read, every input's in order, for the clipboard.
    pub text: Option<String>,
}

#[derive(Debug)]
pub enum OpFailure {
    NeedsDecision(Vec<Conflict>),
    Failed(String),
}

impl std::fmt::Display for OpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsDecision(conflicts) => write!(f, "{} conflicts", conflicts.len()),
            Self::Failed(message) => write!(f, "{message}"),
        }
    }
}

fn same_entry(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    use std::os::unix::fs::MetadataExt;
    match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
        _ => false,
    }
}

pub fn conflicts_for(request: &OpRequest) -> Vec<Conflict> {
    let mut conflicts = Vec::new();
    let mut seen_names: std::collections::HashSet<OsString> = std::collections::HashSet::new();

    match request {
        OpRequest::Copy { sources, dest_dir } | OpRequest::Move { sources, dest_dir } => {
            for source in sources {
                if let Some(name) = source.file_name() {
                    let target = dest_dir.join(name);
                    // Copying/moving a file onto itself (including via symlink) is a no-op.
                    if same_entry(source, &target) {
                        continue;
                    }
                    if !seen_names.insert(name.to_os_string()) || path_taken(&target) {
                        conflicts.push(Conflict::between(source, &target));
                    }
                }
            }
        }
        OpRequest::Rename { from, to } if !same_entry(from, to) => {
            if path_taken(to) {
                conflicts.push(Conflict::between(from, to));
            }
        }
        OpRequest::Action { action, inputs } => return crate::actions::conflicts(action, inputs),
        _ => {}
    }

    conflicts
}

enum Target {
    Use(PathBuf),
    Replace(PathBuf),
    Merge(PathBuf),
    Skip,
}

fn resolve_target(source: &Path, dest_dir: &Path, policy: ConflictPolicy) -> Result<Target, OpFailure> {
    let name = source
        .file_name()
        .ok_or_else(|| OpFailure::Failed(trf!("invalid path: {}", "caminho inválido: {}", source.display())))?;
    let target = dest_dir.join(name);

    if same_entry(source, &target) {
        return Ok(Target::Use(source.to_path_buf()));
    }
    if !path_taken(&target) {
        return Ok(Target::Use(target));
    }

    match policy {
        ConflictPolicy::Ask => Err(OpFailure::NeedsDecision(vec![Conflict::between(source, &target)])),
        ConflictPolicy::Skip => Ok(Target::Skip),
        ConflictPolicy::KeepBoth => Ok(Target::Use(unique_path_os(dest_dir, name))),
        ConflictPolicy::Replace => Ok(Target::Replace(target)),
        ConflictPolicy::Merge => {
            let both_dirs = std::fs::symlink_metadata(source).is_ok_and(|m| m.file_type().is_dir())
                && std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_dir());
            if both_dirs {
                Ok(Target::Merge(target))
            } else {
                Ok(Target::Replace(target))
            }
        }
    }
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn staging_sibling(target: &Path, tag: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!(".quack-{tag}-{}-{seq}", std::process::id()))
}

/// Replaces `target` with `source` using a staged copy/rename so a failure
/// never destroys the existing destination. Returns `Ok(corrupted)` for files.
fn replace_item_staged(
    source: &Path,
    target: &Path,
    moving: bool,
    verify: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
) -> io::Result<bool> {
    if moving {
        let src_is_dir = std::fs::symlink_metadata(source).is_ok_and(|m| m.file_type().is_dir());
        let dst_is_dir = std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_dir());
        if !src_is_dir && !dst_is_dir {
            match std::fs::rename(source, target) {
                Ok(()) => return Ok(false),
                Err(err) if is_cross_device(&err) => {}
                Err(err) => return Err(err),
            }
        }
    }
    let stage = staging_sibling(target, "stage");
    let check = is_regular_file(source) && verify();
    let mut bad_files = Vec::new();
    let corrupted = match copy_item(source, &stage, verify, report, cancelled, &mut bad_files) {
        Ok(()) => {
            if !bad_files.is_empty() || (check && !verify_file_pair(source, &stage)) {
                if moving {
                    let _ = remove_tree(&stage);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        tr!("BLAKE3 verification failed; source and destination kept", "falha na verificação BLAKE3; origem e destino mantidos"),
                    ));
                }
                true
            } else {
                false
            }
        }
        Err(err) => {
            let _ = remove_tree(&stage);
            return Err(err);
        }
    };
    let swapped = swap_into_target(&stage, target);
    if let Err(err) = swapped {
        let _ = remove_tree(&stage);
        return Err(err);
    }
    if moving {
        remove_tree(source)?;
    }
    Ok(corrupted)
}

/// Moves `stage` onto `target`. If direct rename cannot replace (e.g. dir),
/// parks `target` aside, renames `stage` into place, rolls back on error, and
/// only deletes the parked old target once the new one is safely in place.
fn swap_into_target(stage: &Path, target: &Path) -> io::Result<()> {
    match std::fs::rename(stage, target) {
        Ok(()) => {
            if let Some(parent) = target.parent() {
                sync_dir(parent);
            }
            return Ok(());
        }
        Err(_) if path_taken(target) => {}
        Err(err) => return Err(err),
    }
    let backup = staging_sibling(target, "old");
    std::fs::rename(target, &backup)?;
    if let Err(err) = std::fs::rename(stage, target) {
        let _ = std::fs::rename(&backup, target);
        return Err(err);
    }
    if let Some(parent) = target.parent() {
        sync_dir(parent);
    }
    let _ = remove_tree(&backup);
    Ok(())
}

/// Recursively merges directory `source` into existing directory `target`.
fn merge_dir_recursive(
    source: &Path,
    target: &Path,
    moving: bool,
    verify: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
    corrupted: &mut Vec<PathBuf>,
) -> io::Result<()> {
    std::fs::create_dir_all(target)?;
    let mut had_error: Option<io::Error> = None;
    for entry in std::fs::read_dir(source)? {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("canceled", "cancelado")));
        }
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let src_meta = std::fs::symlink_metadata(&from)?;
        let dst_meta = std::fs::symlink_metadata(&to).ok();
        let res = match (&src_meta, &dst_meta) {
            (s, Some(d)) if s.file_type().is_dir() && d.file_type().is_dir() => {
                merge_dir_recursive(&from, &to, moving, verify, report, cancelled, corrupted)
            }
            (_, Some(_)) => {
                replace_item_staged(&from, &to, moving, verify, report, cancelled).map(|bad| {
                    if bad {
                        corrupted.push(to.clone());
                    }
                })
            }
            (_, None) if moving => match move_item(&from, &to, verify, report, cancelled) {
                Ok(MoveResult::Done(bad)) => {
                    if bad {
                        corrupted.push(to.clone());
                    }
                    Ok(())
                }
                Ok(MoveResult::SourceRemoveFailed(err)) => Err(err),
                Err(err) => Err(err),
            },
            (_, None) => copy_item(&from, &to, verify, report, cancelled, corrupted).map(|()| {
                if s_is_regular(&src_meta) && verify() && !verify_file_pair(&from, &to) {
                    corrupted.push(to.clone());
                }
            }),
        };
        if let Err(err) = res {
            if err.kind() == io::ErrorKind::Interrupted {
                return Err(err);
            }
            had_error.get_or_insert(err);
        }
    }
    if moving && had_error.is_none() {
        let _ = std::fs::remove_dir(source);
    }
    if let Ok(metadata) = std::fs::metadata(source) {
        let _ = std::fs::set_permissions(target, metadata.permissions());
    }
    had_error.map_or(Ok(()), Err)
}

fn s_is_regular(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_file()
}

/// `verify` is asked before each copied file is checked with BLAKE3: it can
/// turn false halfway, when the user skips the check.
pub fn execute(
    request: &OpRequest,
    policy: ConflictPolicy,
    verify: &dyn Fn() -> bool,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> Result<OpOutcome, OpFailure> {
    execute_in(request, policy, verify, cancelled, &TrashDirs::user(), progress)
}

/// Explicit trash root keeps service operations and undo in the same namespace.
pub fn execute_in(
    request: &OpRequest,
    policy: ConflictPolicy,
    verify: &dyn Fn() -> bool,
    cancelled: &dyn Fn() -> bool,
    trash: &TrashDirs,
    progress: &mut dyn FnMut(OpProgress),
) -> Result<OpOutcome, OpFailure> {
    if policy == ConflictPolicy::Ask {
        let conflicts = conflicts_for(request);
        if !conflicts.is_empty() {
            return Err(OpFailure::NeedsDecision(conflicts));
        }
    }

    match request {
        OpRequest::Compress { .. } | OpRequest::Extract { .. } | OpRequest::ExtractSelected { .. } => {
            Ok(crate::archives::execute(request, cancelled, progress))
        }
        OpRequest::Copy { sources, dest_dir } => {
            copy_or_move(sources, dest_dir, false, policy, verify, cancelled, progress)
        }
        OpRequest::Move { sources, dest_dir } => {
            copy_or_move(sources, dest_dir, true, policy, verify, cancelled, progress)
        }
        OpRequest::Trash { paths } => Ok(trash_paths(paths, trash, cancelled, progress)),
        OpRequest::Delete { paths } => Ok(delete_paths(paths, cancelled, progress)),
        OpRequest::Rename { from, to } => rename(from, to, policy),
        OpRequest::CreateDir { parent, name } => create_dir(parent, name),
        OpRequest::CreateDirWith { parent, name, sources } => create_dir_with(parent, name, sources, cancelled, progress),
        OpRequest::Duplicate { paths } => Ok(duplicate(paths, verify, cancelled, progress)),
        OpRequest::Restore { info_files } => Ok(from_trash(trash, info_files, false, cancelled)),
        OpRequest::Purge { info_files } => Ok(from_trash(trash, info_files, true, cancelled)),
        OpRequest::SetAccess { path, class, access } => set_access(path, *class, *access),
        OpRequest::ToggleExec { path } => toggle_exec(path),
        OpRequest::ApplyAccessRecursive { root, mode } => {
            Ok(apply_access_recursive(root, *mode, cancelled, progress))
        }
        OpRequest::RetargetSymlink { path, target } => retarget_symlink(path, target),
        OpRequest::WriteImage { .. } => Err(OpFailure::Failed(tr!("Only the disk service writes images", "Só o serviço de discos grava imagem").to_string())),
        OpRequest::CreateFile { parent, name, template } => create_file(parent, name, template.as_deref()),
        OpRequest::Symlink { targets, dir } => Ok(symlink_all(targets, dir)),
        OpRequest::RenameMany { pairs } => rename_many(pairs, progress).map_err(OpFailure::Failed),
        OpRequest::Action { action, inputs } => crate::actions::execute(
            action,
            inputs,
            policy,
            &crate::actions::Tools::system(),
            trash,
            cancelled,
            progress,
        ),
    }
}

/// Copies `image` onto the start of `dest` (a whole disk, opened by the
/// caller), reporting bytes as it goes, and waits for the disk to hold it.
pub fn write_image(
    image: &Path,
    dest: &mut std::fs::File,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> OpOutcome {
    use std::io::{Read, Write};
    let mut outcome = OpOutcome::default();
    let fail = |outcome: &mut OpOutcome, error: io::Error| outcome.failed.push((image.to_path_buf(), error.to_string()));
    let mut source = match std::fs::File::open(image) {
        Ok(file) => file,
        Err(error) => {
            fail(&mut outcome, error);
            return outcome;
        }
    };
    let total = source.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buffer = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        if cancelled() {
            outcome.cancelled = true;
            return outcome;
        }
        let read = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                fail(&mut outcome, error);
                return outcome;
            }
        };
        if let Err(error) = dest.write_all(&buffer[..read]) {
            fail(&mut outcome, error);
            return outcome;
        }
        done += read as u64;
        progress(OpProgress { item: 0, items: 1, current: image.to_path_buf(), bytes_done: done, bytes_total: total });
    }
    match dest.sync_all() {
        Ok(()) => outcome.completed = 1,
        Err(error) => fail(&mut outcome, error),
    }
    outcome
}

/// `chmod` of one class, worked out from the bits on disk now (not from what
/// the pane showed: an earlier change may still have been queued), and
/// remembering the bits it replaced so undo can put them back.
fn set_access(
    path: &Path,
    class: crate::perms::Class,
    access: crate::perms::Access,
) -> Result<OpOutcome, OpFailure> {
    use std::os::unix::fs::PermissionsExt;
    let mut outcome = OpOutcome::default();
    // Through a link, like chmod: the bits read are the ones replaced.
    let (before, is_dir) = match std::fs::metadata(path) {
        Ok(metadata) => (metadata.permissions().mode() & 0o7777, metadata.is_dir()),
        Err(err) => {
            outcome.failed.push((path.to_path_buf(), err.to_string()));
            return Ok(outcome);
        }
    };
    let mode = crate::perms::with_access(before, class, access, is_dir);
    match std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        Ok(()) => {
            outcome.completed = 1;
            outcome.undo.push(UndoAction::SetMode { path: path.to_path_buf(), mode: before });
        }
        Err(err) => outcome.failed.push((path.to_path_buf(), err.to_string())),
    }
    Ok(outcome)
}

/// Flips the owner execute bit (`0o100`) on a regular file without following symlinks.
fn toggle_exec(path: &Path) -> Result<OpOutcome, OpFailure> {
    use std::os::unix::fs::PermissionsExt;
    let mut outcome = OpOutcome::default();
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) => {
            outcome.failed.push((path.to_path_buf(), err.to_string()));
            return Ok(outcome);
        }
    };
    if !meta.file_type().is_file() {
        outcome.failed.push((path.to_path_buf(), tr!("Only regular files can be made executable", "Apenas arquivos comuns podem alternar execução").to_string()));
        return Ok(outcome);
    }
    let before = meta.permissions().mode() & 0o7777;
    let after = before ^ 0o100;
    match std::fs::set_permissions(path, std::fs::Permissions::from_mode(after)) {
        Ok(()) => {
            outcome.completed = 1;
            outcome.undo.push(UndoAction::SetMode { path: path.to_path_buf(), mode: before });
        }
        Err(err) => outcome.failed.push((path.to_path_buf(), err.to_string())),
    }
    Ok(outcome)
}

/// Recursively applies all 3 permission classes (`mode & 0o777`) under `root`,
/// walking contents first and never following symlinks.
fn apply_access_recursive(
    root: &Path,
    mode: u32,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> OpOutcome {
    use crate::perms::{self, Class};
    use std::os::unix::fs::PermissionsExt;
    let mut outcome = OpOutcome::default();
    let owner = perms::access(mode, Class::Owner);
    let group = perms::access(mode, Class::Group);
    let others = perms::access(mode, Class::Others);
    for result in walkdir::WalkDir::new(root).follow_links(false).contents_first(true) {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        let entry = match result {
            Ok(e) => e,
            Err(err) => {
                let p = err.path().map(Path::to_path_buf).unwrap_or_else(|| root.to_path_buf());
                outcome.failed.push((p, err.to_string()));
                continue;
            }
        };
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err) => {
                outcome.failed.push((path.to_path_buf(), err.to_string()));
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            outcome.skipped += 1;
            continue;
        }
        let is_dir = meta.file_type().is_dir();
        if !is_dir && !meta.file_type().is_file() {
            continue;
        }
        let before = meta.permissions().mode() & 0o7777;
        let mut after = perms::with_access(before, Class::Owner, owner, is_dir);
        after = perms::with_access(after, Class::Group, group, is_dir);
        after = perms::with_access(after, Class::Others, others, is_dir);
        if after == before {
            outcome.completed += 1;
            continue;
        }
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(after)) {
            Ok(()) => {
                outcome.completed += 1;
                outcome.undo.push(UndoAction::SetMode { path: path.to_path_buf(), mode: before });
            }
            Err(err) => outcome.failed.push((path.to_path_buf(), err.to_string())),
        }
        progress(OpProgress {
            item: outcome.completed,
            items: 0,
            current: path.to_path_buf(),
            bytes_done: 0,
            bytes_total: 0,
        });
    }
    outcome
}

/// Atomically replaces a symlink to point at `target` via temp symlink + rename.
fn retarget_symlink(path: &Path, target: &Path) -> Result<OpOutcome, OpFailure> {
    let mut outcome = OpOutcome::default();
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) => {
            outcome.failed.push((path.to_path_buf(), err.to_string()));
            return Ok(outcome);
        }
    };
    if !meta.file_type().is_symlink() {
        outcome.failed.push((path.to_path_buf(), tr!("The selected item is not a symbolic link", "O item selecionado não é um link simbólico").to_string()));
        return Ok(outcome);
    }
    if path.parent().is_none() {
        outcome.failed.push((path.to_path_buf(), tr!("Invalid parent folder", "Pasta pai inválida").to_string()));
        return Ok(outcome);
    }
    let tmp = staging_sibling(path, "retarget");
    if let Err(err) = std::os::unix::fs::symlink(target, &tmp) {
        outcome.failed.push((path.to_path_buf(), err.to_string()));
        return Ok(outcome);
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => outcome.completed = 1,
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            outcome.failed.push((path.to_path_buf(), err.to_string()));
        }
    }
    Ok(outcome)
}

/// Restores (or, with `purge`, deletes for good) the trashed items named by
/// their `.trashinfo`. Neither is undone: a restored item is back in place,
/// and a purged one is gone.
fn from_trash(dirs: &TrashDirs, info_files: &[PathBuf], purge: bool, cancelled: &dyn Fn() -> bool) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    let found = trash::find_in(dirs, info_files);
    outcome.skipped = info_files.len().saturating_sub(found.len());
    for entry in found {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        let result = if purge { trash::purge(&entry) } else { trash::restore(&entry).map(|_| ()) };
        match result {
            Ok(()) => outcome.completed += 1,
            Err(err) => outcome.failed.push((entry.original.clone(), err.to_string())),
        }
    }
    if purge {
        trash::remove_orphans_in(dirs);
    }
    outcome
}

struct TransferStep<'a> {
    source: &'a Path,
    target: &'a Path,
    moving: bool,
    skip_transfer: bool,
    item: usize,
    items: usize,
    cleanup_target_on_fail: bool,
}

fn verify_file_pair(source: &Path, target: &Path) -> bool {
    matches!((hash_file(source), hash_file(target)), (Ok(from), Ok(to)) if from == to)
}

/// Shared transfer, progress reporting, BLAKE3 verification, cancellation and rollback loop
/// used by `copy_or_move` and `duplicate`. Returns `true` when cancelled.
enum MoveResult {
    Done(bool),
    /// Copy completed and verified, but removing `source` failed; never delete `target`!
    SourceRemoveFailed(io::Error),
}

fn run_transfer_item(
    step: TransferStep<'_>,
    verify: &dyn Fn() -> bool,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
    outcome: &mut OpOutcome,
) -> bool {
    let bytes_total = if step.skip_transfer { 0 } else { path_size(step.source) };
    let mut bytes_done = 0u64;
    let mut report = |bytes: u64| {
        bytes_done += bytes;
        progress(OpProgress {
            item: step.item,
            items: step.items,
            current: step.source.to_path_buf(),
            bytes_done,
            bytes_total,
        });
    };

    let verify_copy = |bad: &[PathBuf]| {
        !bad.is_empty() || (is_regular_file(step.source) && verify() && !verify_file_pair(step.source, step.target))
    };
    let result: io::Result<MoveResult> = if step.moving {
        move_item(step.source, step.target, verify, &mut report, cancelled)
    } else if step.skip_transfer {
        Ok(MoveResult::Done(false))
    } else {
        let mut bad = Vec::new();
        copy_item(step.source, step.target, verify, &mut report, cancelled, &mut bad)
            .map(|()| MoveResult::Done(verify_copy(&bad)))
    };

    match result {
        Ok(MoveResult::Done(corrupted)) => {
            if corrupted {
                outcome.corrupted.push(step.target.to_path_buf());
            }
            outcome.completed += 1;
            outcome.undo.push(if step.moving {
                UndoAction::MoveBack {
                    from: step.target.to_path_buf(),
                    to: step.source.to_path_buf(),
                }
            } else {
                UndoAction::RemoveCreated(step.target.to_path_buf())
            });
            false
        }
        Ok(MoveResult::SourceRemoveFailed(err)) => {
            // Destination holds the full verified copy: never clean it up.
            outcome.failed.push((
                step.source.to_path_buf(),
                trf!("copied, but the source could not be removed: {err}", "cópia concluída, mas falha ao remover origem: {err}"),
            ));
            false
        }
        Err(err) if err.kind() == io::ErrorKind::Interrupted => {
            if step.cleanup_target_on_fail {
                let _ = remove_tree(step.target);
            }
            outcome.cancelled = true;
            true
        }
        Err(err) => {
            if step.cleanup_target_on_fail {
                let _ = remove_tree(step.target);
            }
            outcome.failed.push((step.source.to_path_buf(), err.to_string()));
            false
        }
    }
}

fn copy_or_move(
    sources: &[PathBuf],
    dest_dir: &Path,
    moving: bool,
    policy: ConflictPolicy,
    verify: &dyn Fn() -> bool,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> Result<OpOutcome, OpFailure> {
    let mut outcome = OpOutcome::default();
    let items = sources.len();
    // Links resolved once: a folder never goes inside itself, also not through a link to it.
    let real_dest = std::fs::canonicalize(dest_dir).unwrap_or_else(|_| dest_dir.to_path_buf());

    for (item, source) in sources.iter().enumerate() {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        // Every caller (paste, drop, compare). A link to a folder is copied as a link.
        if source.symlink_metadata().is_ok_and(|m| m.is_dir())
            && (dest_dir.starts_with(source)
                || std::fs::canonicalize(source).is_ok_and(|real| real_dest.starts_with(real)))
        {
            outcome.failed.push((source.clone(), tr!("a folder can't go inside itself", "uma pasta não entra nela mesma").into()));
            progress(OpProgress { item, items, current: source.clone(), bytes_done: 0, bytes_total: 0 });
            continue;
        }

        let target = match resolve_target(source, dest_dir, policy) {
            Ok(Target::Use(target)) => {
                if same_entry(source, &target) {
                    outcome.skipped += 1;
                    continue;
                }
                let step = TransferStep {
                    source,
                    target: &target,
                    moving,
                    skip_transfer: false,
                    item,
                    items,
                    cleanup_target_on_fail: true,
                };
                if run_transfer_item(step, verify, cancelled, progress, &mut outcome) {
                    break;
                }
                continue;
            }
            Ok(Target::Replace(target)) => target,
            Ok(Target::Merge(target)) => {
                let bytes_total = path_size(source);
                let mut bytes_done = 0u64;
                let mut report = |bytes: u64| {
                    bytes_done += bytes;
                    progress(OpProgress { item, items, current: source.clone(), bytes_done, bytes_total });
                };
                let mut bad = Vec::new();
                match merge_dir_recursive(source, &target, moving, verify, &mut report, cancelled, &mut bad) {
                    Ok(()) => {
                        outcome.corrupted.extend(bad);
                        outcome.completed += 1;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                        outcome.cancelled = true;
                        break;
                    }
                    Err(err) => {
                        outcome.corrupted.extend(bad);
                        outcome.failed.push((source.clone(), err.to_string()));
                    }
                }
                continue;
            }
            Ok(Target::Skip) => {
                outcome.skipped += 1;
                continue;
            }
            Err(failure) => return Err(failure),
        };

        let bytes_total = path_size(source);
        let mut bytes_done = 0u64;
        let mut report = |bytes: u64| {
            bytes_done += bytes;
            progress(OpProgress { item, items, current: source.clone(), bytes_done, bytes_total });
        };
        match replace_item_staged(source, &target, moving, verify, &mut report, cancelled) {
            Ok(corrupted) => {
                if corrupted {
                    outcome.corrupted.push(target.clone());
                }
                outcome.completed += 1;
                if moving {
                    outcome.undo.push(UndoAction::MoveBack { from: target, to: source.clone() });
                } else {
                    outcome.undo.push(UndoAction::RemoveCreated(target));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                outcome.cancelled = true;
                break;
            }
            Err(err) => outcome.failed.push((source.clone(), err.to_string())),
        }
    }

    Ok(outcome)
}

fn copy_item(
    source: &Path,
    target: &Path,
    verify: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
    corrupted: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(source)?;
    if meta.file_type().is_symlink() {
        let link = std::fs::read_link(source)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(link, target)?;
        Ok(())
    } else if meta.is_dir() {
        copy_dir_recursive(source, target, verify, report, cancelled, corrupted)
    } else if meta.file_type().is_file() {
        copy_file_with_progress(source, target, &mut *report, cancelled)
    } else {
        Err(io::Error::new(io::ErrorKind::Unsupported, tr!("special files are not supported", "tipo de arquivo especial não suportado")))
    }
}

fn copy_dir_recursive(
    source: &Path,
    target: &Path,
    verify: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
    corrupted: &mut Vec<PathBuf>,
) -> io::Result<()> {
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("canceled", "cancelado")));
        }
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let metadata = std::fs::symlink_metadata(&from)?;
        if metadata.file_type().is_symlink() {
            let link = std::fs::read_link(&from)?;
            std::os::unix::fs::symlink(link, &to)?;
        } else if metadata.is_dir() {
            copy_dir_recursive(&from, &to, verify, report, cancelled, corrupted)?;
        } else if metadata.file_type().is_file() {
            copy_file_with_progress(&from, &to, &mut *report, cancelled)?;
            if verify() && !verify_file_pair(&from, &to) {
                corrupted.push(to);
            }
        } else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, tr!("special files are not supported", "tipo de arquivo especial não suportado")));
        }
    }
    crate::fsutil::keep_attributes(source, target, false);
    if let Ok(metadata) = std::fs::metadata(source) {
        let _ = std::fs::set_permissions(target, metadata.permissions());
    }
    Ok(())
}

fn move_item(
    source: &Path,
    target: &Path,
    verify: &dyn Fn() -> bool,
    report: &mut dyn FnMut(u64),
    cancelled: &dyn Fn() -> bool,
) -> io::Result<MoveResult> {
    match std::fs::rename(source, target) {
        Ok(()) => Ok(MoveResult::Done(false)),
        Err(err) if is_cross_device(&err) => {
            let check = is_regular_file(source) && verify();
            let mut bad = Vec::new();
            copy_item(source, target, verify, report, cancelled, &mut bad)?;
            if !bad.is_empty() || (check && !verify_file_pair(source, target)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    tr!("BLAKE3 verification failed; source kept", "falha na verificação BLAKE3; origem mantida"),
                ));
            }
            match remove_tree(source) {
                Ok(()) => Ok(MoveResult::Done(false)),
                Err(err) => Ok(MoveResult::SourceRemoveFailed(err)),
            }
        }
        Err(err) => Err(err),
    }
}

/// Copies each item next to itself under a free numbered name; undo removes
/// the copies.
fn duplicate(
    paths: &[PathBuf],
    verify: &dyn Fn() -> bool,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    let items = paths.len();
    for (item, source) in paths.iter().enumerate() {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        let (Some(parent), Some(name)) = (source.parent(), source.file_name()) else {
            outcome.failed.push((source.clone(), tr!("invalid path", "caminho inválido").into()));
            continue;
        };
        let target = unique_path_os(parent, name);
        // The name is claimed before anything is written: one that showed up
        // meanwhile (or no free name at all) is never written over or removed.
        let is_link = std::fs::symlink_metadata(source).map(|m| m.file_type().is_symlink()).unwrap_or(false);
        let claimed = if target == *source {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("no free name", "sem nome livre")))
        } else if is_link {
            // A link is duplicated as a link, never as what it points to.
            std::fs::read_link(source).and_then(|to| std::os::unix::fs::symlink(to, &target))
        } else if source.is_dir() {
            std::fs::create_dir(&target)
        } else {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&target).map(|_| ())
        };
        if let Err(err) = claimed {
            outcome.failed.push((source.clone(), err.to_string()));
            continue;
        }
        let step = TransferStep {
            source,
            target: &target,
            moving: false,
            skip_transfer: is_link,
            item,
            items,
            cleanup_target_on_fail: true,
        };
        if run_transfer_item(step, verify, cancelled, progress, &mut outcome) {
            break;
        }
    }
    outcome
}

fn trash_paths(
    paths: &[PathBuf],
    dirs: &TrashDirs,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    let items = paths.len();

    for (item, path) in paths.iter().enumerate() {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        progress(OpProgress {
            item,
            items,
            current: path.clone(),
            bytes_done: 0,
            bytes_total: path_size(path),
        });

        match trash::trash_one_in(dirs, path) {
            Ok(entry) => {
                outcome.completed += 1;
                outcome.undo.push(UndoAction::RestoreTrash(entry.info_file));
            }
            Err(err) => outcome.failed.push((path.clone(), err.to_string())),
        }
    }

    outcome
}

fn delete_paths(
    paths: &[PathBuf],
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    let items = paths.len();

    for (item, path) in paths.iter().enumerate() {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        progress(OpProgress {
            item,
            items,
            current: path.clone(),
            bytes_done: 0,
            bytes_total: path_size(path),
        });

        match remove_tree(path) {
            Ok(()) => outcome.completed += 1,
            Err(err) => outcome.failed.push((path.clone(), err.to_string())),
        }
    }

    outcome
}

fn rename(from: &Path, to: &Path, policy: ConflictPolicy) -> Result<OpOutcome, OpFailure> {
    let replacing = path_taken(to) && from != to;
    if replacing {
        match policy {
            ConflictPolicy::Ask => {
                return Err(OpFailure::NeedsDecision(vec![Conflict::between(from, to)]));
            }
            ConflictPolicy::Skip => {
                return Ok(OpOutcome { skipped: 1, ..OpOutcome::default() });
            }
            ConflictPolicy::Replace => {}
            ConflictPolicy::Merge => {
                return Err(OpFailure::Failed(tr!("merging on rename is not supported", "mesclar ao renomear não é suportado").into()));
            }
            ConflictPolicy::KeepBoth => {
                return Err(OpFailure::Failed(tr!("picking another name on rename is up to the UI", "renomear com outro nome é decisão da UI").into()));
            }
        }
    }

    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|err| OpFailure::Failed(err.to_string()))?;
    }
    let result = if replacing {
        swap_into_target(from, to)
    } else {
        rename_noreplace(from, to)
    };
    result.map_err(|err| OpFailure::Failed(err.to_string()))?;

    Ok(OpOutcome {
        completed: 1,
        undo: vec![UndoAction::MoveBack { from: to.to_path_buf(), to: from.to_path_buf() }],
        ..OpOutcome::default()
    })
}

/// A folder name as typed, trimmed, or why it cannot be one.
fn folder_name(name: &str) -> Result<&str, OpFailure> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(OpFailure::Failed(tr!("empty name", "nome vazio").into()));
    }
    if trimmed.contains('/') {
        return Err(OpFailure::Failed(tr!("the name can't contain /", "o nome não pode conter /").into()));
    }
    Ok(trimmed)
}

fn create_dir(parent: &Path, name: &str) -> Result<OpOutcome, OpFailure> {
    let path = unique_path(parent, folder_name(name)?);
    std::fs::create_dir(&path).map_err(|err| OpFailure::Failed(err.to_string()))?;

    Ok(OpOutcome {
        completed: 1,
        undo: vec![UndoAction::RemoveCreated(path)],
        ..OpOutcome::default()
    })
}

/// A new file under a free name, claimed with `create_new` so nothing that
/// showed up meanwhile is written over. Undo sends it to the trash: it may
/// hold what was typed into it since.
fn create_file(parent: &Path, name: &OsStr, template: Option<&Path>) -> Result<OpOutcome, OpFailure> {
    let typed = name.as_bytes();
    if typed.is_empty() || typed == b"." || typed == b".." || typed.contains(&b'/') {
        return Err(OpFailure::Failed(tr!("invalid name", "nome inválido").into()));
    }
    let path = unique_path_os(parent, name);
    let failed = |err: io::Error| OpFailure::Failed(err.to_string());
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(failed)?;
    if let Some(template) = template {
        let copied = std::fs::File::open(template).and_then(|mut from| io::copy(&mut from, &mut file));
        if let Err(err) = copied {
            // Only the file this run claimed above.
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(failed(err));
        }
    }
    Ok(OpOutcome { completed: 1, undo: vec![UndoAction::TrashCreated(path)], ..OpOutcome::default() })
}

/// "nome (atalho).ext": the mark goes before the extension of a file, at the
/// end of a folder's or a dotfile's name.
pub fn shortcut_name(name: &OsStr, is_dir: bool) -> OsString {
    let (stem, ext) = crate::batch_rename::split_ext(name.as_bytes(), is_dir);
    OsString::from_vec([stem, tr!(" (link)", " (atalho)").as_bytes(), ext].concat())
}

/// A symbolic link to each target in `dir`; undo removes the links only.
fn symlink_all(targets: &[PathBuf], dir: &Path) -> OpOutcome {
    let mut outcome = OpOutcome::default();
    for target in targets {
        let Some(name) = target.file_name() else {
            outcome.failed.push((target.clone(), tr!("invalid path", "caminho inválido").into()));
            continue;
        };
        let link = unique_path_os(dir, &shortcut_name(name, target.is_dir()));
        match std::os::unix::fs::symlink(target, &link) {
            Ok(()) => {
                outcome.completed += 1;
                outcome.undo.push(UndoAction::RemoveCreated(link));
            }
            Err(err) => outcome.failed.push((target.clone(), err.to_string())),
        }
    }
    outcome
}

/// Renames every pair or none. An item whose new name another item still
/// holds (a swap), or that only changes case on a disk that ignores case,
/// first moves to a hidden name next to it; the rest go straight to their new
/// names. A name taken by anything outside the batch stops it before anything
/// moves, and a failure halfway puts back what already moved.
fn rename_many(pairs: &[(PathBuf, PathBuf)], progress: &mut dyn FnMut(OpProgress)) -> Result<OpOutcome, String> {
    use crate::fsutil::rename_noreplace;
    use std::os::unix::fs::MetadataExt;
    let pairs: Vec<&(PathBuf, PathBuf)> = pairs.iter().filter(|(from, to)| from != to).collect();
    let targets: std::collections::HashSet<&Path> = pairs.iter().map(|(_, to)| to.as_path()).collect();
    let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let file_id = |p: &Path| std::fs::symlink_metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let moving_ids: std::collections::HashSet<(u64, u64)> = pairs.iter().filter_map(|(from, _)| file_id(from)).collect();
    let mut park = Vec::with_capacity(pairs.len());
    for (from, to) in &pairs {
        let from_id = file_id(from);
        let to_id = file_id(to);
        let case_only = from_id.is_some() && from_id == to_id;
        let held_by_batch = to_id.is_some_and(|id| moving_ids.contains(&id));
        if to_id.is_some() && !held_by_batch && !case_only {
            return Err(trf!("“{}” already exists", "Já existe “{}”", name(to)));
        }
        park.push(case_only || targets.contains(from.as_path()));
    }
    // Where each item sits now: its old name, or the hidden one.
    let mut at: Vec<PathBuf> = pairs.iter().map(|(from, _)| from.clone()).collect();
    // Puts every item back under its old name (`now` is where each one sits),
    // looping until a pass makes no progress so arbitrary cycles unwind.
    let undo = |now: &[PathBuf]| -> String {
        let mut pending: Vec<usize> = (0..pairs.len())
            .rev()
            .filter(|&i| now[i] != pairs[i].0)
            .collect();
        loop {
            let mut next = Vec::new();
            let mut moved = false;
            for index in pending {
                if rename_noreplace(&now[index], &pairs[index].0).is_ok() {
                    moved = true;
                } else {
                    next.push(index);
                }
            }
            if !moved || next.is_empty() {
                let still: Vec<String> = next.into_iter().map(|i| name(&now[i])).collect();
                return if still.is_empty() {
                    String::new()
                } else {
                    trf!(" (kept as {})", " (ficaram como {})", still.join(", "))
                };
            }
            pending = next;
        }
    };
    for (index, (from, _)) in pairs.iter().enumerate().filter(|(index, _)| park[*index]) {
        let hidden = from.parent().unwrap_or(Path::new(".")).join(format!(".quack-renomeando-{}-{index}", std::process::id()));
        if let Err(err) = rename_noreplace(from, &hidden) {
            return Err(format!("{}: {err}{}", name(from), undo(&at)));
        }
        at[index] = hidden;
    }
    let items = pairs.len();
    // Straight moves first: a parked item's name may wait on one of them.
    let order: Vec<usize> = (0..items).filter(|i| !park[*i]).chain((0..items).filter(|i| park[*i])).collect();
    for (done, &index) in order.iter().enumerate() {
        let to = &pairs[index].1;
        if let Err(err) = rename_noreplace(&at[index], to) {
            let mut now = at.clone();
            for &placed in &order[..done] {
                now[placed] = pairs[placed].1.clone();
            }
            return Err(format!("{}: {err}{}", name(to), undo(&now)));
        }
        progress(OpProgress { item: done, items, current: to.clone(), bytes_done: 0, bytes_total: 0 });
    }
    let back = pairs.iter().rev().map(|(from, to)| (to.clone(), from.clone())).collect();
    Ok(OpOutcome { completed: items, undo: vec![UndoAction::RenameMany(back)], ..OpOutcome::default() })
}

/// Makes a folder under a free name and moves `sources` into it. Undo
/// moves them back first, then removes the folder only if it is empty.
fn create_dir_with(
    parent: &Path,
    name: &str,
    sources: &[PathBuf],
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> Result<OpOutcome, OpFailure> {
    let name = folder_name(name)?;
    let mut names = std::collections::HashSet::new();
    for source in sources {
        // Only items of `parent` itself: one from elsewhere would leave its folder unseen.
        if source.parent() != Some(parent) {
            return Err(OpFailure::Failed(trf!("{} is not in this folder", "{} não está nesta pasta", source.display())));
        }
        let Some(file_name) = source.file_name() else {
            return Err(OpFailure::Failed(trf!("invalid path: {}", "caminho inválido: {}", source.display())));
        };
        if !names.insert(file_name) {
            return Err(OpFailure::Failed(trf!("two items named {}", "dois itens com o nome {}", file_name.to_string_lossy())));
        }
    }
    let dir = unique_path(parent, name);
    std::fs::create_dir(&dir).map_err(|err| OpFailure::Failed(err.to_string()))?;

    let mut outcome = OpOutcome { undo: vec![UndoAction::RemoveCreatedDir(dir.clone())], ..OpOutcome::default() };
    let items = sources.len();
    for (item, source) in sources.iter().enumerate() {
        if cancelled() {
            outcome.cancelled = true;
            break;
        }
        // Checked above: every source has a name, and they all differ.
        let target = dir.join(source.file_name().unwrap_or_default());
        // Only a move across disks copies and reports; a rename never does,
        // so the tree is measured only then.
        let mut bytes_total = None;
        let mut bytes_done = 0u64;
        let mut report = |bytes: u64| {
            bytes_done += bytes;
            let bytes_total = *bytes_total.get_or_insert_with(|| path_size(source));
            progress(OpProgress { item, items, current: source.clone(), bytes_done, bytes_total });
        };
        match move_item(source, &target, &|| false, &mut report, cancelled) {
            Ok(MoveResult::Done(_)) => {
                outcome.completed += 1;
                outcome.undo.push(UndoAction::MoveBack { from: target, to: source.clone() });
            }
            Ok(MoveResult::SourceRemoveFailed(err)) => {
                outcome.failed.push((source.clone(), err.to_string()));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                outcome.cancelled = true;
                break;
            }
            Err(err) => outcome.failed.push((source.clone(), err.to_string())),
        }
    }
    // Nothing went in: the folder goes too, rather than stay behind empty.
    if outcome.completed == 0 && std::fs::remove_dir(&dir).is_ok() {
        outcome.undo.clear();
    }
    Ok(outcome)
}

/// Replays undo actions in reverse order. Returns the ones that failed.
pub fn apply_undo(actions: &[UndoAction]) -> Vec<(usize, String)> {
    apply_undo_in(actions, &TrashDirs::user())
}

/// Explicit trash root for isolated callers and archive regression tests.
pub fn apply_undo_in(actions: &[UndoAction], dirs: &TrashDirs) -> Vec<(usize, String)> {
    let mut failures = Vec::new();

    for (index, action) in actions.iter().enumerate().rev() {
        let result = match action {
            UndoAction::RemoveCreated(path) => match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_symlink() => std::fs::remove_file(path),
                Ok(_) => trash::trash_one_in(dirs, path).map(|_| ()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err),
            },
            UndoAction::TrashCreated(path) => trash::trash_one_in(dirs, path).map(|_| ()),
            UndoAction::RemoveCreatedDir(path) => std::fs::remove_dir(path),
            UndoAction::MoveBack { from, to } => match rename_noreplace(from, to) {
                Ok(()) => Ok(()),
                Err(err) if is_cross_device(&err) => {
                    if path_taken(to) {
                        Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("the destination already exists", "destino já existe")))
                    } else {
                        crate::fsutil::copy_tree(from, to).and_then(|()| remove_tree(from))
                    }
                }
                Err(err) => Err(err),
            },
            UndoAction::RestoreTrash(info_file) => {
                match trash::find_in(dirs, std::slice::from_ref(info_file)).pop() {
                    Some(entry) => trash::restore(&entry).map(|_| ()),
                    None => Err(io::Error::new(io::ErrorKind::NotFound, tr!("the item is no longer in the Trash", "item não está mais na lixeira"))),
                }
            }
            UndoAction::RenameMany(pairs) => rename_many(pairs, &mut |_| {}).map(|_| ()).map_err(io::Error::other),
            UndoAction::SetMode { path, mode } => {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode))
            }
        };

        if let Err(err) = result {
            failures.push((index, err.to_string()));
        }
    }

    failures
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn an_image_lands_byte_for_byte_and_cancelling_stops_it() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("a.iso");
        let bytes: Vec<u8> = (0..(9u32 << 20)).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        fs::write(&image, &bytes).unwrap();
        // The disk is bigger than the image: only its start is written.
        let disk = root.path().join("disk");
        fs::write(&disk, vec![0xAAu8; 12 << 20]).unwrap();
        let mut dest = fs::OpenOptions::new().write(true).open(&disk).unwrap();
        let mut seen = Vec::new();
        let outcome = write_image(&image, &mut dest, &|| false, &mut |p| seen.push(p.bytes_done));
        assert_eq!((outcome.completed, outcome.cancelled), (1, false));
        assert_eq!(seen.last(), Some(&(9u64 << 20)));
        let written = fs::read(&disk).unwrap();
        assert_eq!(blake3::hash(&written[..bytes.len()]), blake3::hash(&bytes));
        assert!(written[bytes.len()..].iter().all(|b| *b == 0xAA));

        let mut dest = fs::OpenOptions::new().write(true).open(&disk).unwrap();
        let calls = std::cell::Cell::new(0);
        let outcome = write_image(&image, &mut dest, &|| { calls.set(calls.get() + 1); calls.get() > 1 }, &mut |_| {});
        assert!(outcome.cancelled && outcome.completed == 0);
        assert!(!write_image(&root.path().join("nada.iso"), &mut dest, &|| false, &mut |_| {}).failed.is_empty());
    }

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("quack-ops-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn file(&self, relative: &str, contents: &[u8]) -> PathBuf {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, contents).unwrap();
            path
        }

        fn dir(&self, relative: &str) -> PathBuf {
            let path = self.root.join(relative);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn run(request: &OpRequest, policy: ConflictPolicy) -> Result<OpOutcome, OpFailure> {
        execute(request, policy, &|| false, &|| false, &mut |_| {})
    }

    #[test]
    fn a_new_file_takes_a_free_name_copies_its_template_and_undo_trashes_it() {
        let fixture = Fixture::new("create-file");
        fixture.file("Untitled.txt", b"ja existe");
        let template = fixture.file("Modelos/Proposta.odt", b"modelo");
        let request = |name: &str, template: Option<PathBuf>| OpRequest::CreateFile {
            parent: fixture.root.clone(),
            name: name.into(),
            template,
        };
        let outcome = run(&request("Untitled.txt", None), ConflictPolicy::Ask).unwrap();
        let created = fixture.root.join("Untitled 2.txt");
        assert_eq!(outcome.undo, vec![UndoAction::TrashCreated(created.clone())]);
        assert_eq!(fs::read(&created).unwrap(), b"");
        assert_eq!(fs::read(fixture.root.join("Untitled.txt")).unwrap(), b"ja existe");

        run(&request("Proposta.odt", Some(template)), ConflictPolicy::Ask).unwrap();
        assert_eq!(fs::read(fixture.root.join("Proposta.odt")).unwrap(), b"modelo");
        // A template that is gone leaves no empty file behind.
        assert!(run(&request("Contrato.docx", Some(fixture.root.join("nada"))), ConflictPolicy::Ask).is_err());
        assert!(!fixture.root.join("Contrato.docx").exists());
        for bad in ["", "..", "a/b"] {
            assert!(run(&request(bad, None), ConflictPolicy::Ask).is_err(), "{bad:?}");
        }

        let trash = TrashDirs::at(fixture.root.join("lixeira"));
        assert!(apply_undo_in(&outcome.undo, &trash).is_empty());
        assert!(!created.exists());
        assert_eq!(fs::read_dir(&trash.files).unwrap().count(), 1);
    }

    #[test]
    fn a_shortcut_links_to_its_target_and_undo_removes_only_the_link() {
        use std::os::unix::ffi::OsStrExt;
        let fixture = Fixture::new("symlink");
        let file = fixture.file("notas.txt", b"texto");
        let dir = fixture.dir("Fotos");
        fixture.file("Fotos/a.jpg", b"jpg");
        let odd_name = PathBuf::from(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        fs::write(fixture.root.join(&odd_name), b"").unwrap();
        let outcome = run(
            &OpRequest::Symlink { targets: vec![file.clone(), dir.clone(), fixture.root.join(&odd_name)], dir: fixture.root.clone() },
            ConflictPolicy::Ask,
        )
        .unwrap();
        assert_eq!(outcome.completed, 3);
        let link = fixture.root.join("notas (link).txt");
        assert_eq!(fs::read_link(&link).unwrap(), file);
        assert_eq!(fs::read_link(fixture.root.join("Fotos (link)")).unwrap(), dir);
        assert!(fixture.root.join(std::ffi::OsStr::from_bytes(b"caf\xe9 (link)")).is_symlink());
        assert_eq!(shortcut_name(".bashrc".as_ref(), false), ".bashrc (link)");
        assert_eq!(shortcut_name("fotos.tar.gz".as_ref(), false), "fotos (link).tar.gz");
        // A second one takes a free name instead of failing, past a link that leads nowhere too.
        std::os::unix::fs::symlink(fixture.root.join("sumiu"), fixture.root.join("notas (link) 2.txt")).unwrap();
        run(&OpRequest::Symlink { targets: vec![file.clone()], dir: fixture.root.clone() }, ConflictPolicy::Ask).unwrap();
        assert_eq!(fs::read_link(fixture.root.join("notas (link) 3.txt")).unwrap(), file);

        assert!(apply_undo(&outcome.undo).is_empty());
        assert!(!link.exists() && !fixture.root.join("Fotos (link)").exists());
        assert_eq!(fs::read(&file).unwrap(), b"texto");
        assert!(fixture.root.join("Fotos/a.jpg").exists());
    }

    #[test]
    fn many_renames_trade_names_undo_as_one_and_roll_back_on_failure() {
        let fixture = Fixture::new("rename-many");
        let a = fixture.file("a.txt", b"A");
        let b = fixture.file("b.txt", b"B");
        let c = fixture.file("c.txt", b"C");
        let pairs = vec![(a.clone(), b.clone()), (b.clone(), a.clone()), (c.clone(), fixture.root.join("d.txt"))];
        let outcome = run(&OpRequest::RenameMany { pairs }, ConflictPolicy::Ask).unwrap();
        assert_eq!(outcome.completed, 3);
        assert_eq!((fs::read(&a).unwrap(), fs::read(&b).unwrap()), (b"B".to_vec(), b"A".to_vec()));
        assert!(!c.exists() && fixture.root.join("d.txt").exists());
        // The journal keeps it as bytes, so a name that is not UTF-8 survives.
        let line = serde_json::to_string(&outcome.undo).unwrap();
        assert_eq!(serde_json::from_str::<Vec<UndoAction>>(&line).unwrap(), outcome.undo);
        assert!(apply_undo(&outcome.undo).is_empty());
        assert_eq!((fs::read(&a).unwrap(), fs::read(&c).unwrap()), (b"A".to_vec(), b"C".to_vec()));

        // A name taken outside the batch: nothing moves.
        let taken = vec![(a.clone(), fixture.root.join("x.txt")), (c.clone(), b.clone())];
        assert!(run(&OpRequest::RenameMany { pairs: taken }, ConflictPolicy::Ask).is_err());
        // Halfway (a folder that is not there): what moved comes back.
        let halfway = vec![(a.clone(), fixture.root.join("y.txt")), (c.clone(), fixture.root.join("nada/z.txt"))];
        assert!(run(&OpRequest::RenameMany { pairs: halfway }, ConflictPolicy::Ask).is_err());
        let mut left: Vec<_> = fs::read_dir(&fixture.root).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["a.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn copies_a_file_into_a_directory() {
        let fixture = Fixture::new("copy-file");
        let source = fixture.file("a.txt", b"conteudo");
        let dest = fixture.dir("destino");

        let outcome = run(
            &OpRequest::Copy { sources: vec![source.clone()], dest_dir: dest.clone() },
            ConflictPolicy::Ask,
        )
        .unwrap();

        assert_eq!(outcome.completed, 1);
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "conteudo");
        assert!(source.exists(), "copy must not remove the source");
        assert_eq!(outcome.undo, vec![UndoAction::RemoveCreated(dest.join("a.txt"))]);
    }

    #[test]
    fn a_copy_carries_the_tags_of_files_and_folders() {
        use crate::tags;
        use std::os::unix::fs::PermissionsExt;
        // Not the temp dir: some tmpfs refuse `user.*` attributes.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/tag-tests/copy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let fixture = Fixture { root };
        let folder = fixture.dir("album");
        let photo = fixture.file("album/photo.jpg", b"x");
        tags::write(&folder, &["blue".into()]).unwrap();
        tags::write(&photo, &["red".into(), "unknown".into()]).unwrap();
        // A read-only original too: its copy gets the tags before the mode.
        fs::set_permissions(&photo, fs::Permissions::from_mode(0o444)).unwrap();

        // Copying, and what moving to another disk, the trash of another
        // disk and undoing either of them use.
        let copied = fixture.dir("copied");
        run(&OpRequest::Copy { sources: vec![folder.clone()], dest_dir: copied.clone() }, ConflictPolicy::Ask).unwrap();
        let treed = fixture.root.join("treed");
        crate::fsutil::copy_tree(&folder, &treed).unwrap();

        for copy in [copied.join("album"), treed] {
            assert_eq!(tags::read(&copy), ["blue"], "{}", copy.display());
            assert_eq!(tags::read(&copy.join("photo.jpg")), ["red", "unknown"], "{}", copy.display());
        }
    }

    #[test]
    fn copies_directories_recursively_with_progress() {
        let fixture = Fixture::new("copy-dir");
        fixture.file("projeto/a.txt", b"aaa");
        fixture.file("projeto/sub/b.txt", b"bbbb");
        let source = fixture.dir("projeto");
        let dest = fixture.dir("destino");

        let mut last_progress = None;
        let outcome = execute(
            &OpRequest::Copy { sources: vec![source], dest_dir: dest.clone() },
            ConflictPolicy::Ask,
            &|| false,
            &|| false,
            &mut |progress| last_progress = Some(progress),
        )
        .unwrap();

        assert_eq!(outcome.completed, 1);
        assert_eq!(fs::read_to_string(dest.join("projeto/a.txt")).unwrap(), "aaa");
        assert_eq!(fs::read_to_string(dest.join("projeto/sub/b.txt")).unwrap(), "bbbb");
        let progress = last_progress.expect("progress is reported");
        assert_eq!(progress.bytes_total, 7);
        assert_eq!(progress.bytes_done, 7);
    }

    #[test]
    fn ask_policy_refuses_and_reports_conflicts_without_touching_anything() {
        let fixture = Fixture::new("conflict-ask");
        let source = fixture.file("a.txt", b"novo");
        let dest = fixture.dir("destino");
        fixture.file("destino/a.txt", b"antigo");

        let failure = run(
            &OpRequest::Copy { sources: vec![source], dest_dir: dest },
            ConflictPolicy::Ask,
        )
        .unwrap_err();

        match failure {
            OpFailure::NeedsDecision(conflicts) => {
                assert_eq!(conflicts.len(), 1);
                assert_eq!(conflicts[0].target_size, 6);
                assert_eq!(conflicts[0].source_size, 4);
            }
            other => panic!("esperava NeedsDecision, veio {other:?}"),
        }
        assert_eq!(fs::read_to_string(fixture.root.join("destino/a.txt")).unwrap(), "antigo");
    }

    #[test]
    fn keep_both_writes_a_numbered_copy() {
        let fixture = Fixture::new("conflict-both");
        let source = fixture.file("a.txt", b"novo");
        let dest = fixture.dir("destino");
        fixture.file("destino/a.txt", b"antigo");

        run(
            &OpRequest::Copy { sources: vec![source], dest_dir: dest.clone() },
            ConflictPolicy::KeepBoth,
        )
        .unwrap();

        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "antigo");
        assert_eq!(fs::read_to_string(dest.join("a 2.txt")).unwrap(), "novo");
    }

    #[test]
    fn replace_overwrites_and_skip_leaves_the_target() {
        let fixture = Fixture::new("conflict-replace");
        let source = fixture.file("a.txt", b"novo");
        let dest = fixture.dir("destino");
        fixture.file("destino/a.txt", b"antigo");

        run(
            &OpRequest::Copy { sources: vec![source.clone()], dest_dir: dest.clone() },
            ConflictPolicy::Replace,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "novo");

        fixture.file("destino/a.txt", b"antigo");
        let outcome = run(
            &OpRequest::Copy { sources: vec![source], dest_dir: dest },
            ConflictPolicy::Skip,
        )
        .unwrap();
        assert_eq!(outcome.skipped, 1);
        assert_eq!(fs::read_to_string(fixture.root.join("destino/a.txt")).unwrap(), "antigo");
    }

    #[test]
    fn a_folder_pasted_into_itself_or_below_is_refused_and_nothing_is_made() {
        let fx = Fixture::new("into-itself");
        let dir = fx.dir("Pasta");
        fx.file("Pasta/a.txt", b"a");
        let below = fx.dir("Pasta/Sub");
        // The same subfolder reached through a link to the folder.
        let link = fx.root.join("atalho");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let through = link.join("Sub");
        for (dest, moving) in [(&dir, false), (&below, false), (&below, true), (&through, false)] {
            let request = if moving {
                OpRequest::Move { sources: vec![dir.clone()], dest_dir: dest.clone() }
            } else {
                OpRequest::Copy { sources: vec![dir.clone()], dest_dir: dest.clone() }
            };
            let outcome = run(&request, ConflictPolicy::KeepBoth).unwrap();
            assert_eq!(outcome.completed, 0);
            assert_eq!(outcome.failed.len(), 1, "{dest:?} {moving}");
            assert_eq!(outcome.failed[0].1, "a folder can't go inside itself");
        }
        let mut names: Vec<_> = walkdir::WalkDir::new(&dir).into_iter().map(|e| e.unwrap().into_path()).collect();
        names.sort();
        assert_eq!(names, vec![dir.clone(), dir.join("Sub"), dir.join("a.txt")]);
    }

    #[test]
    fn moves_a_file_and_can_be_undone() {
        let fixture = Fixture::new("move");
        let source = fixture.file("a.txt", b"conteudo");
        let dest = fixture.dir("destino");

        let outcome = run(
            &OpRequest::Move { sources: vec![source.clone()], dest_dir: dest.clone() },
            ConflictPolicy::Ask,
        )
        .unwrap();

        assert!(!source.exists());
        assert!(dest.join("a.txt").exists());
        assert_eq!(outcome.undo.len(), 1);

        assert!(apply_undo(&outcome.undo).is_empty());
        assert!(source.exists(), "undo must bring the file back");
        assert!(!dest.join("a.txt").exists());
    }

    #[test]
    fn duplicates_files_and_folders_next_to_themselves() {
        let fixture = Fixture::new("duplicate");
        let file = fixture.file("nota.txt", b"texto");
        fixture.file("nota 2.txt", b"outra");
        fixture.file("pasta/dentro.txt", b"x");
        let dir = fixture.root.join("pasta");

        let outcome = run(&OpRequest::Duplicate { paths: vec![file.clone(), dir.clone()] }, ConflictPolicy::Ask).unwrap();

        assert_eq!(outcome.completed, 2);
        let copy = fixture.root.join("nota 3.txt");
        assert_eq!(fs::read_to_string(&copy).unwrap(), "texto");
        assert_eq!(fs::read_to_string(fixture.root.join("pasta 2/dentro.txt")).unwrap(), "x");
        assert_eq!(fs::read_to_string(&file).unwrap(), "texto");
        assert_eq!(
            outcome.undo,
            vec![UndoAction::RemoveCreated(copy.clone()), UndoAction::RemoveCreated(fixture.root.join("pasta 2"))]
        );

        let trash = TrashDirs::at(fixture.root.join("lixeira"));
        assert!(apply_undo_in(&outcome.undo, &trash).is_empty());
        assert!(!copy.exists());
        assert!(!fixture.root.join("pasta 2").exists());
        assert!(file.exists() && dir.join("dentro.txt").exists());
    }

    #[test]
    fn duplicating_a_link_makes_a_link() {
        let fixture = Fixture::new("duplicate-link");
        fixture.file("alvo/grande.bin", b"conteudo");
        let link = fixture.root.join("atalho");
        std::os::unix::fs::symlink(fixture.root.join("alvo"), &link).unwrap();

        let outcome = run(&OpRequest::Duplicate { paths: vec![link] }, ConflictPolicy::Ask).unwrap();

        assert_eq!(outcome.completed, 1);
        let copy = fixture.root.join("atalho 2");
        assert!(fs::symlink_metadata(&copy).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&copy).unwrap(), fixture.root.join("alvo"));
    }

    #[test]
    fn duplicates_a_name_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let fixture = Fixture::new("duplicate-bytes");
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9.txt");
        let file = fixture.root.join(name);
        fs::write(&file, b"x").unwrap();

        let outcome = run(&OpRequest::Duplicate { paths: vec![file] }, ConflictPolicy::Ask).unwrap();

        assert_eq!(outcome.completed, 1);
        let mut expected = name.to_os_string();
        expected.push(" 2");
        assert!(fixture.root.join(expected).exists());
    }

    #[test]
    fn groups_items_into_a_new_folder_and_undo_puts_them_back() {
        let fx = Fixture::new("group");
        let a = fx.file("IMG_01.jpg", b"a");
        let b = fx.dir("IMG_02");
        fx.file("IMG_02/inner.txt", b"i");
        fx.dir("IMG");
        let request =
            OpRequest::CreateDirWith { parent: fx.root.clone(), name: " IMG ".into(), sources: vec![a.clone(), b.clone()] };
        let outcome = run(&request, ConflictPolicy::Ask).unwrap();
        assert_eq!(outcome.completed, 2);
        let dir = fx.root.join("IMG 2");
        assert!(dir.join("IMG_01.jpg").is_file());
        assert!(dir.join("IMG_02/inner.txt").is_file());
        assert!(!a.exists() && !b.exists());
        assert_eq!(outcome.undo[0], UndoAction::RemoveCreatedDir(dir.clone()));

        assert!(apply_undo(&outcome.undo).is_empty());
        assert!(a.is_file() && b.join("inner.txt").is_file());
        assert!(!dir.exists());
        assert!(fx.root.join("IMG").is_dir());
    }

    #[test]
    fn undo_keeps_the_new_folder_when_something_else_went_in() {
        let fx = Fixture::new("group-extra");
        let a = fx.file("a.txt", b"a");
        let request = OpRequest::CreateDirWith { parent: fx.root.clone(), name: "grupo".into(), sources: vec![a.clone()] };
        let outcome = run(&request, ConflictPolicy::Ask).unwrap();
        let dir = fx.root.join("grupo");
        std::fs::write(dir.join("novo.txt"), b"n").unwrap();
        let failures = apply_undo(&outcome.undo);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].0, 0);
        assert!(a.is_file());
        assert_eq!(std::fs::read(dir.join("novo.txt")).unwrap(), b"n");
    }

    #[test]
    fn grouping_refuses_two_items_with_one_name_and_keeps_what_moved_when_one_fails() {
        let fx = Fixture::new("group-bad");
        let a = fx.file("x/a.txt", b"1");
        let x = fx.root.join("x");
        let twice = OpRequest::CreateDirWith { parent: x.clone(), name: "g".into(), sources: vec![a.clone(), a.clone()] };
        assert!(matches!(run(&twice, ConflictPolicy::Ask), Err(OpFailure::Failed(_))));
        assert!(!x.join("g").exists());

        let gone = x.join("sumiu.txt");
        let partial = OpRequest::CreateDirWith { parent: x.clone(), name: "g".into(), sources: vec![a.clone(), gone.clone()] };
        let outcome = run(&partial, ConflictPolicy::Ask).unwrap();
        assert_eq!(outcome.completed, 1);
        assert_eq!(outcome.failed.len(), 1);
        assert_eq!(outcome.failed[0].0, gone);
        assert!(apply_undo(&outcome.undo).is_empty());
        assert!(a.is_file());
        assert!(!x.join("g").exists());

        let slash = OpRequest::CreateDirWith { parent: x.clone(), name: "a/b".into(), sources: vec![a.clone()] };
        assert!(matches!(run(&slash, ConflictPolicy::Ask), Err(OpFailure::Failed(_))));
        // From another folder: refused, nothing made.
        let elsewhere = OpRequest::CreateDirWith { parent: fx.root.clone(), name: "g".into(), sources: vec![a.clone()] };
        assert!(matches!(run(&elsewhere, ConflictPolicy::Ask), Err(OpFailure::Failed(_))));
        assert!(!fx.root.join("g").exists());
        // Nothing could move: no empty folder is left behind.
        let none = OpRequest::CreateDirWith { parent: x.clone(), name: "g".into(), sources: vec![x.join("nada.txt")] };
        let outcome = run(&none, ConflictPolicy::Ask).unwrap();
        assert_eq!((outcome.completed, outcome.failed.len()), (0, 1));
        assert!(outcome.undo.is_empty());
        assert!(!x.join("g").exists());
    }

    #[test]
    fn creates_a_folder_with_a_free_name() {
        let fixture = Fixture::new("mkdir");
        let parent = fixture.dir("projeto");
        fs::create_dir(parent.join("New folder")).unwrap();

        let outcome = run(
            &OpRequest::CreateDir { parent: parent.clone(), name: "New folder".into() },
            ConflictPolicy::Ask,
        )
        .unwrap();

        assert_eq!(outcome.completed, 1);
        assert!(parent.join("New folder 2").is_dir());
        let trash = TrashDirs::at(fixture.root.join("lixeira"));
        assert!(apply_undo_in(&outcome.undo, &trash).is_empty());
        assert!(!parent.join("New folder 2").exists());
    }

    #[test]
    fn renames_and_rejects_bad_names() {
        let fixture = Fixture::new("rename");
        let from = fixture.file("a.txt", b"x");

        let outcome = run(
            &OpRequest::Rename { from: from.clone(), to: from.with_file_name("b.txt") },
            ConflictPolicy::Ask,
        )
        .unwrap();
        assert_eq!(outcome.completed, 1);
        assert!(fixture.root.join("b.txt").exists());

        let failure = run(
            &OpRequest::CreateDir { parent: fixture.root.clone(), name: "com/barra".into() },
            ConflictPolicy::Ask,
        );
        assert!(failure.is_err());
    }

    #[test]
    fn cancellation_stops_between_items() {
        let fixture = Fixture::new("cancel");
        let a = fixture.file("a.txt", b"a");
        let b = fixture.file("b.txt", b"b");
        let dest = fixture.dir("destino");

        let outcome = execute(
            &OpRequest::Copy { sources: vec![a, b], dest_dir: dest.clone() },
            ConflictPolicy::Ask,
            &|| false,
            &|| true,
            &mut |_| {},
        )
        .unwrap();

        assert!(outcome.cancelled);
        assert_eq!(outcome.completed, 0);
        assert!(!dest.join("a.txt").exists());
    }

    #[test]
    fn verification_flags_nothing_on_a_good_copy() {
        let fixture = Fixture::new("verify");
        let source = fixture.file("a.bin", &vec![3u8; 50_000]);
        let dest = fixture.dir("destino");

        let outcome = execute(
            &OpRequest::Copy { sources: vec![source], dest_dir: dest },
            ConflictPolicy::Ask,
            &|| true,
            &|| false,
            &mut |_| {},
        )
        .unwrap();

        assert!(outcome.corrupted.is_empty());
        assert_eq!(outcome.completed, 1);
    }

    #[test]
    fn copying_a_file_onto_itself_is_a_no_op() {
        let fixture = Fixture::new("self");
        let source = fixture.file("a.txt", b"x");
        let dest = fixture.root.clone();

        let outcome = run(
            &OpRequest::Copy { sources: vec![source.clone()], dest_dir: dest },
            ConflictPolicy::Ask,
        )
        .unwrap();

        assert_eq!(outcome.skipped, 1);
        assert_eq!(fs::read_to_string(source).unwrap(), "x");
    }

    #[test]
    fn restores_and_purges_named_trash_entries() {
        let fixture = Fixture::new("from-trash");
        let dirs = TrashDirs::at(fixture.root.join("Trash"));
        let back = fixture.file("work/volta.txt", b"x");
        let gone = fixture.file("work/sai.txt", b"y");
        let back_info = trash::trash_one_in(&dirs, &back).unwrap().info_file;
        let gone_entry = trash::trash_one_in(&dirs, &gone).unwrap();

        let restored = from_trash(&dirs, &[back_info, fixture.root.join("nao-existe.trashinfo")], false, &|| false);
        assert_eq!((restored.completed, restored.skipped), (1, 1));
        assert!(back.exists());

        let purged = from_trash(&dirs, std::slice::from_ref(&gone_entry.info_file), true, &|| false);
        assert_eq!(purged.completed, 1);
        assert!(!gone.exists() && !gone_entry.trashed.exists());
        assert!(trash::list_trash_in(&dirs).is_empty());
        assert!(purged.undo.is_empty());
    }

    #[test]
    fn sets_the_mode_and_undo_puts_it_back() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new("chmod");
        let file = fixture.file("a.txt", b"x");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;

        use crate::perms::{Access, Class};
        let set = |path: &Path, class, access| {
            run(&OpRequest::SetAccess { path: path.to_path_buf(), class, access }, ConflictPolicy::Ask).unwrap()
        };
        let first = set(&file, Class::Others, Access::None);
        // Two changes in a row: the second starts from the first's result.
        let second = set(&file, Class::Group, Access::None);
        assert_eq!((first.completed, second.completed, mode(&file)), (1, 1, 0o600));
        assert!(apply_undo(&second.undo).is_empty());
        assert!(apply_undo(&first.undo).is_empty());
        assert_eq!(mode(&file), 0o644);

        // A folder, even through a link, gets search with read.
        let dir = fixture.dir("folder");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let link = fixture.root.join("atalho");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        set(&link, Class::Group, Access::Read);
        assert_eq!(mode(&dir), 0o750);

        let gone = run(
            &OpRequest::SetAccess { path: fixture.root.join("nada"), class: Class::Owner, access: Access::Read },
            ConflictPolicy::Ask,
        );
        assert_eq!(gone.unwrap().failed.len(), 1);
    }

    #[test]
    fn verified_copy_move_and_duplicate_succeed_without_false_corruption() {
        let fixture = Fixture::new("verified-ops");
        let _src = fixture.dir("src");
        let dst = fixture.dir("dst");
        let a = fixture.file("src/a.bin", b"blake3-payload");
        let b = fixture.file("src/b.bin", b"move-payload");

        let copy_out = execute(&OpRequest::Copy { sources: vec![a.clone()], dest_dir: dst.clone() }, ConflictPolicy::Ask, &|| true, &|| false, &mut |_| {}).unwrap();
        assert_eq!(copy_out.completed, 1);
        assert!(copy_out.corrupted.is_empty());

        let dup_out = execute(&OpRequest::Duplicate { paths: vec![a.clone()] }, ConflictPolicy::Ask, &|| true, &|| false, &mut |_| {}).unwrap();
        assert_eq!(dup_out.completed, 1);
        assert!(dup_out.corrupted.is_empty());

        let move_out = execute(&OpRequest::Move { sources: vec![b], dest_dir: dst.clone() }, ConflictPolicy::Ask, &|| true, &|| false, &mut |_| {}).unwrap();
        assert_eq!(move_out.completed, 1);
        assert!(move_out.corrupted.is_empty());
        assert_eq!(fs::read(dst.join("b.bin")).unwrap(), b"move-payload");
    }

    #[test]
    fn merge_policy_keeps_existing_folder_files_and_updates_matching_ones() {
        let fx = Fixture::new("merge-folders");
        fx.file("src/proj/new.txt", b"new");
        fx.file("src/proj/shared.txt", b"updated");
        fx.file("dst/proj/old.txt", b"keep");
        fx.file("dst/proj/shared.txt", b"old");

        let out = run(
            &OpRequest::Copy { sources: vec![fx.root.join("src/proj")], dest_dir: fx.root.join("dst") },
            ConflictPolicy::Merge,
        )
        .unwrap();
        assert_eq!(out.completed, 1);
        assert_eq!(fs::read_to_string(fx.root.join("dst/proj/old.txt")).unwrap(), "keep");
        assert_eq!(fs::read_to_string(fx.root.join("dst/proj/new.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(fx.root.join("dst/proj/shared.txt")).unwrap(), "updated");
    }

    #[test]
    fn broken_symlink_is_a_conflict_and_dir_symlink_is_copied_as_link() {
        let fx = Fixture::new("symlink-safety");
        let source = fx.file("a.txt", b"data");
        let dst = fx.dir("dst");
        let broken = dst.join("a.txt");
        std::os::unix::fs::symlink(fx.root.join("missing-target"), &broken).unwrap();
        let conflicts = conflicts_for(&OpRequest::Copy { sources: vec![source], dest_dir: dst.clone() });
        assert_eq!(conflicts.len(), 1);

        let real_dir = fx.dir("real");
        fx.file("real/inside.txt", b"x");
        let link_to_dir = fx.root.join("linkdir");
        std::os::unix::fs::symlink(&real_dir, &link_to_dir).unwrap();
        let out = run(&OpRequest::Copy { sources: vec![link_to_dir], dest_dir: dst.clone() }, ConflictPolicy::Ask).unwrap();
        assert_eq!(out.completed, 1);
        let copied = dst.join("linkdir");
        assert!(fs::symlink_metadata(&copied).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&copied).unwrap(), real_dir);
    }

    #[test]
    fn undo_action_accepts_legacy_strings_and_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let legacy = r#"{"MoveBack":{"from":"/a","to":"/b"}}"#;
        assert_eq!(
            serde_json::from_str::<UndoAction>(legacy).unwrap(),
            UndoAction::MoveBack { from: PathBuf::from("/a"), to: PathBuf::from("/b") }
        );
        let raw = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/caf\xff"));
        for action in [
            UndoAction::RemoveCreated(raw.clone()),
            UndoAction::RemoveCreatedDir(raw.clone()),
            UndoAction::TrashCreated(raw.clone()),
            UndoAction::RestoreTrash(raw.clone()),
            UndoAction::SetMode { path: raw.clone(), mode: 0o644 },
            UndoAction::MoveBack { from: raw.clone(), to: raw.clone() },
        ] {
            let json = serde_json::to_string(&action).unwrap();
            assert_eq!(serde_json::from_str::<UndoAction>(&json).unwrap(), action);
        }
    }

    #[test]
    fn move_back_refuses_to_overwrite_existing_file() {
        let fx = Fixture::new("moveback-noclobber");
        let from = fx.file("moved.txt", b"old");
        let to = fx.file("orig.txt", b"new");
        let failures = apply_undo_in(
            &[UndoAction::MoveBack { from: from.clone(), to: to.clone() }],
            &TrashDirs::at(fx.root.join("Trash")),
        );
        assert_eq!(failures.len(), 1);
        assert_eq!(fs::read_to_string(from).unwrap(), "old");
        assert_eq!(fs::read_to_string(to).unwrap(), "new");
    }

    #[test]
    fn toggle_exec_flips_owner_bit_and_refuses_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new("toggle-exec");
        let file = fx.file("script.sh", b"#!/bin/sh\n");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();

        let out = run(&OpRequest::ToggleExec { path: file.clone() }, ConflictPolicy::Ask).unwrap();
        assert_eq!(out.completed, 1);
        assert_eq!(fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o100, 0o100);
        assert_eq!(out.undo, vec![UndoAction::SetMode { path: file.clone(), mode: 0o644 }]);

        let out2 = run(&OpRequest::ToggleExec { path: file.clone() }, ConflictPolicy::Ask).unwrap();
        assert_eq!(out2.completed, 1);
        assert_eq!(fs::symlink_metadata(&file).unwrap().permissions().mode() & 0o100, 0);

        let link = fx.root.join("link.sh");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let out_link = run(&OpRequest::ToggleExec { path: link }, ConflictPolicy::Ask).unwrap();
        assert_eq!(out_link.completed, 0);
        assert_eq!(out_link.failed.len(), 1);
    }

    #[test]
    fn apply_access_recursive_updates_tree_and_skips_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new("perms-recursive");
        let sub = fx.dir("tree/sub");
        let f_in = fx.file("tree/sub/a.txt", b"a");
        let outside = fx.file("outside.txt", b"secret");
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        let link = sub.join("outside-link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let root = fx.root.join("tree");
        let out = run(
            &OpRequest::ApplyAccessRecursive { root, mode: 0o754 },
            ConflictPolicy::Ask,
        )
        .unwrap();
        assert!(out.completed >= 3);
        assert_eq!(out.skipped, 1);
        assert_eq!(fs::symlink_metadata(&f_in).unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(fs::symlink_metadata(&sub).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::symlink_metadata(&outside).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn retarget_symlink_replaces_target_atomically() {
        let fx = Fixture::new("retarget-symlink");
        let missing = fx.root.join("missing.txt");
        let real = fx.file("real.txt", b"hello");
        let link = fx.root.join("link.txt");
        std::os::unix::fs::symlink(&missing, &link).unwrap();

        let out = run(
            &OpRequest::RetargetSymlink { path: link.clone(), target: real.clone() },
            ConflictPolicy::Ask,
        )
        .unwrap();
        assert_eq!(out.completed, 1);
        assert_eq!(fs::read_link(&link).unwrap(), real);
        assert_eq!(fs::read_to_string(&link).unwrap(), "hello");

        let not_link = run(
            &OpRequest::RetargetSymlink { path: real.clone(), target: missing },
            ConflictPolicy::Ask,
        )
        .unwrap();
        assert_eq!(not_link.completed, 0);
        assert_eq!(not_link.failed.len(), 1);
    }
}

// JSON has no native path type. New archive actions persist arbitrary Unix bytes.
mod native_pairs {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::{ffi::OsString, os::unix::ffi::{OsStrExt, OsStringExt}, path::PathBuf};
    type Pairs = Vec<(PathBuf, PathBuf)>;
    pub fn serialize<S: Serializer>(pairs: &Pairs, serializer: S) -> Result<S::Ok, S::Error> {
        let bytes: Vec<(&[u8], &[u8])> = pairs.iter().map(|(a, b)| (a.as_os_str().as_bytes(), b.as_os_str().as_bytes())).collect();
        bytes.serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Pairs, D::Error> {
        let path = |bytes: Vec<u8>| PathBuf::from(OsString::from_vec(bytes));
        Vec::<(Vec<u8>, Vec<u8>)>::deserialize(deserializer).map(|v| v.into_iter().map(|(a, b)| (path(a), path(b))).collect())
    }
}

pub(crate) mod native_path {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::{ffi::OsString, os::unix::ffi::{OsStrExt, OsStringExt}, path::{Path, PathBuf}};
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RawPath {
        Bytes(Vec<u8>),
        Text(String),
    }
    pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        path.as_os_str().as_bytes().serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        match RawPath::deserialize(deserializer)? {
            RawPath::Bytes(bytes) => Ok(PathBuf::from(OsString::from_vec(bytes))),
            RawPath::Text(text) => Ok(PathBuf::from(text)),
        }
    }
}
