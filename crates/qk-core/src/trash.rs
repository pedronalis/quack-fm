//! FreeDesktop trash: send to trash, list, and restore.
//!
//! Implemented here instead of using a crate because restore matters for undo and
//! the available crates only implement "send".

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Local;

use crate::fsutil::{copy_tree, is_cross_device, remove_tree, rename_noreplace, sync_dir, unique_path_os};
use crate::paths::{percent_decode_bytes, percent_encode_bytes};
use crate::places::trash_dir;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashEntry {
    /// Where the item lives inside the trash.
    pub trashed: PathBuf,
    /// Where it came from, as recorded in the `.trashinfo`.
    pub original: PathBuf,
    pub info_file: PathBuf,
    pub deleted_at: Option<String>,
    pub size: u64,
    pub is_dir: bool,
    /// Modification time of the trashed item itself (for its thumbnail).
    pub mtime: Option<std::time::SystemTime>,
}

impl TrashEntry {
    /// The `DeletionDate`, read as local time.
    pub fn deleted_time(&self) -> Option<std::time::SystemTime> {
        let text = self.deleted_at.as_deref()?;
        let naive = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").ok()?;
        let local = naive.and_local_timezone(Local).earliest()?;
        Some(local.into())
    }
}

/// Trash locations. Tests build one under a temporary root so they never touch
/// the real trash; the app uses [`TrashDirs::user`].
#[derive(Clone, Debug)]
pub struct TrashDirs {
    pub files: PathBuf,
    pub info: PathBuf,
    /// When true, trashing resolves the FreeDesktop per-volume trash directory
    /// (`.Trash/$uid` or `.Trash-$uid`) and listing aggregates mounted volumes.
    pub per_volume: bool,
}

impl TrashDirs {
    pub fn user() -> Self {
        let mut dirs = Self::at(trash_dir().parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp")));
        dirs.per_volume = true;
        dirs
    }

    pub fn at(trash_root: PathBuf) -> Self {
        Self { files: trash_root.join("files"), info: trash_root.join("info"), per_volume: false }
    }

    /// All existing FreeDesktop trash locations visible to the current user
    /// (home trash first, then mounted real volumes from `/proc/mounts`).
    pub fn all_user() -> Vec<Self> {
        let mut out = vec![Self::user()];
        let uid = current_uid();
        let mounts: Vec<PathBuf> = fs::read("/proc/self/mounts")
            .ok()
            .map(|bytes| {
                bytes
                    .split(|&b| b == b'\n')
                    .filter_map(|line| {
                        let mut fields = line.split(|&b| b == b' ' || b == b'\t').filter(|f| !f.is_empty());
                        let _src = fields.next()?;
                        let mp_raw = fields.next()?;
                        let fstype = fields.next()?;
                        if std::str::from_utf8(fstype).is_ok_and(crate::places::is_ignored_fs) {
                            return None;
                        }
                        let mp = crate::disks::unescape_mount(mp_raw);
                        Some(PathBuf::from(OsString::from_vec(mp)))
                    })
                    .collect()
            })
            .unwrap_or_else(|| crate::places::mounts().into_iter().map(|p| p.path).collect());
        for mount in mounts {
            if mount == Path::new("/") {
                continue;
            }
            if let Some(vol) = existing_volume_trash(&mount, uid) {
                if !out.iter().any(|d| d.info == vol.info) {
                    out.push(vol);
                }
            }
        }
        out
    }
}

fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Checks if `<topdir>/.Trash` is a real (non-symlink) sticky directory.
fn valid_shared_trash(topdir: &Path) -> Option<PathBuf> {
    let shared = topdir.join(".Trash");
    let meta = fs::symlink_metadata(&shared).ok()?;
    if meta.file_type().is_dir() && (meta.permissions().mode() & 0o1000 != 0) {
        Some(shared)
    } else {
        None
    }
}

fn existing_volume_trash(topdir: &Path, uid: u32) -> Option<TrashDirs> {
    let is_real_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if let Some(shared) = valid_shared_trash(topdir) {
        let root = shared.join(uid.to_string());
        if is_real_dir(&root.join("info")) {
            return Some(TrashDirs::at(root));
        }
    }
    let root = topdir.join(format!(".Trash-{uid}"));
    if is_real_dir(&root.join("info")) {
        return Some(TrashDirs::at(root));
    }
    None
}

/// Finds the device's mount topdir for `path` by walking ancestors until `st_dev` changes.
fn volume_topdir(path: &Path, dev: u64) -> Option<PathBuf> {
    let mut current = path.parent().unwrap_or(path);
    if fs::symlink_metadata(current).ok()?.dev() != dev {
        return None;
    }
    while let Some(parent) = current.parent() {
        if parent == current {
            break;
        }
        match fs::symlink_metadata(parent) {
            Ok(meta) if meta.dev() == dev => current = parent,
            _ => break,
        }
    }
    (current != Path::new("/")).then(|| current.to_path_buf())
}

fn device_of_existing(path: &Path) -> Option<u64> {
    path.ancestors().find_map(|p| fs::symlink_metadata(p).ok().map(|m| m.dev()))
}

fn volume_trash_for(home_trash: &TrashDirs, path: &Path) -> Option<TrashDirs> {
    let path_dev = fs::symlink_metadata(path).ok()?.dev();
    let home_dev = device_of_existing(&home_trash.files)?;
    if path_dev == home_dev {
        return None;
    }
    let topdir = volume_topdir(path, path_dev)?;
    let uid = current_uid();
    let root = match valid_shared_trash(&topdir) {
        Some(shared) => shared.join(uid.to_string()),
        None => topdir.join(format!(".Trash-{uid}")),
    };
    Some(TrashDirs::at(root))
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    let existed = path.exists();
    fs::create_dir_all(path)?;
    if !existed {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn trash_one(path: &Path) -> io::Result<TrashEntry> {
    trash_one_in(&TrashDirs::user(), path)
}

pub fn trash_one_in(dirs: &TrashDirs, path: &Path) -> io::Result<TrashEntry> {
    if dirs.per_volume {
        if let Some(vol) = volume_trash_for(dirs, path) {
            let root = vol.files.parent().unwrap_or(&vol.files);
            if ensure_private_dir(root).is_ok()
                && ensure_private_dir(&vol.files).is_ok()
                && ensure_private_dir(&vol.info).is_ok()
            {
                if let Ok(entry) = trash_one_exact(&vol, path) {
                    return Ok(entry);
                }
            }
        }
    }
    trash_one_exact(dirs, path)
}

/// Allocates a unique `(trashed_path, info_file, open_info_file)` pair without
/// overwriting any existing `.trashinfo` (`O_CREAT | O_EXCL`).
fn claim_trash_slot(dirs: &TrashDirs, name: &OsStr) -> io::Result<(PathBuf, PathBuf, fs::File)> {
    let (stem, ext) = match name.to_str().and_then(|s| s.rsplit_once('.')) {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (Some(s.to_string()), Some(e.to_string())),
        _ => (None, None),
    };
    for counter in 1..10_000u32 {
        let candidate_name = if counter == 1 {
            name.to_os_string()
        } else if let (Some(s), Some(e)) = (&stem, &ext) {
            OsString::from(format!("{s} {counter}.{e}"))
        } else {
            let mut n = name.to_os_string();
            n.push(format!(" {counter}"));
            n
        };
        let trashed = dirs.files.join(&candidate_name);
        if fs::symlink_metadata(&trashed).is_ok() {
            continue;
        }
        let mut info_name = candidate_name;
        info_name.push(".trashinfo");
        let info_file = dirs.info.join(info_name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&info_file) {
            Ok(file) => return Ok((trashed, info_file, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("no free name in the Trash", "sem nome livre na lixeira")))
}

fn trash_one_exact(dirs: &TrashDirs, path: &Path) -> io::Result<TrashEntry> {
    let files_dir = dirs.files.clone();
    let info_dir = dirs.info.clone();
    ensure_private_dir(&files_dir)?;
    ensure_private_dir(&info_dir)?;

    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, tr!("the path has no name", "caminho sem nome")))?;
    let (trashed, info_file, mut file) = claim_trash_slot(dirs, name)?;

    let deleted_at = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    // Per FreeDesktop Trash spec, per-volume trash stores `Path=` relative to `$topdir`.
    let recorded_path = if dirs.per_volume {
        dirs.info
            .parent()
            .and_then(|root| root.parent())
            .and_then(|maybe_shared| {
                let topdir = if maybe_shared.file_name() == Some(OsStr::new(".Trash")) {
                    maybe_shared.parent()?
                } else {
                    maybe_shared
                };
                path.strip_prefix(topdir).ok()
            })
            .unwrap_or(path)
    } else {
        path
    };
    let payload = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_bytes(recorded_path.as_os_str().as_bytes()),
        deleted_at
    );
    if let Err(err) = file.write_all(payload.as_bytes()).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&info_file);
        return Err(err);
    }
    drop(file);

    let moved = match fs::rename(path, &trashed) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device(&err) => {
            let copied = copy_tree(path, &trashed);
            match copied {
                Ok(()) => remove_tree(path),
                Err(copy_err) => {
                    let _ = remove_tree(&trashed);
                    Err(copy_err)
                }
            }
        }
        Err(err) => Err(err),
    };

    if let Err(err) = moved {
        // Do not leave an orphan .trashinfo or partial trashed copy behind.
        let _ = fs::remove_file(&info_file);
        return Err(err);
    }

    sync_dir(&info_dir);
    sync_dir(&files_dir);

    Ok(TrashEntry {
        trashed,
        original: path.to_path_buf(),
        info_file,
        deleted_at: Some(deleted_at),
        size: 0,
        is_dir: false,
        mtime: None,
    })
}

pub fn list_trash() -> Vec<TrashEntry> {
    let mut entries = Vec::new();
    for dirs in TrashDirs::all_user() {
        entries.extend(list_trash_in(&dirs));
    }
    entries.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at));
    entries
}

pub fn list_trash_in(dirs: &TrashDirs) -> Vec<TrashEntry> {
    let mut entries = Vec::new();
    let Ok(read) = fs::read_dir(&dirs.info) else { return entries };
    for item in read.flatten() {
        entries.extend(read_entry(dirs, &item.path(), true));
    }
    entries.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at));
    entries
}

/// One item of the trash from its `.trashinfo`; `None` when the info file is
/// not one, or its item is gone. `with_size` walks a folder to add it up.
fn read_entry(dirs: &TrashDirs, info_file: &Path, with_size: bool) -> Option<TrashEntry> {
    if info_file.extension().is_none_or(|e| e != "trashinfo") || info_file.parent() != Some(dirs.info.as_path()) {
        return None;
    }
    let text = fs::read_to_string(info_file).ok()?;
    let mut original = PathBuf::new();
    let mut deleted_at = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("Path=") {
            let decoded = PathBuf::from(OsString::from_vec(percent_decode_bytes(value.trim())));
            if decoded.is_relative() {
                // Reject traversal (`..`) and resolve relative to the volume's `$topdir`.
                if decoded.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                    return None;
                }
                let topdir = dirs.info.parent().and_then(|root| root.parent()).and_then(|p| {
                    if p.file_name() == Some(OsStr::new(".Trash")) { p.parent() } else { Some(p) }
                })?;
                original = topdir.join(decoded);
            } else {
                original = decoded;
            }
        } else if let Some(value) = line.strip_prefix("DeletionDate=") {
            deleted_at = Some(value.trim().to_string());
        }
    }
    let file_name = info_file.file_stem()?.to_os_string();
    // The item's name comes from the info file's name: it must be one plain
    // name inside `files`, never "..", or deleting it could reach outside.
    let plain = Path::new(&file_name).components().count() == 1
        && matches!(Path::new(&file_name).components().next(), Some(std::path::Component::Normal(_)));
    if !plain {
        return None;
    }
    let trashed = dirs.files.join(&file_name);
    let metadata = fs::symlink_metadata(&trashed).ok()?;
    let size = if with_size { crate::fsutil::path_size(&trashed) } else { metadata.len() };
    Some(TrashEntry {
        trashed,
        original,
        info_file: info_file.to_path_buf(),
        deleted_at,
        size,
        is_dir: metadata.is_dir(),
        mtime: metadata.modified().ok(),
    })
}

/// How many items the trash holds, without adding up their sizes.
pub fn trash_count() -> usize {
    TrashDirs::all_user()
        .into_iter()
        .map(|dirs| {
            let Ok(read) = fs::read_dir(&dirs.info) else { return 0 };
            read.flatten().filter(|item| read_entry(&dirs, &item.path(), false).is_some()).count()
        })
        .sum()
}

/// Changes whenever an item enters or leaves the trash; cheap enough to
/// ask every few seconds (names and times only, nothing is read or summed).
pub fn trash_stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for dirs in TrashDirs::all_user() {
        dirs.info.hash(&mut hasher);
        trash_stamp_in(&dirs).hash(&mut hasher);
    }
    hasher.finish()
}

pub fn trash_stamp_in(dirs: &TrashDirs) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut seen: Vec<(OsString, Option<SystemTime>)> = fs::read_dir(&dirs.info)
        .into_iter()
        .flatten()
        .flatten()
        .map(|item| (item.file_name(), item.metadata().and_then(|m| m.modified()).ok()))
        .collect();
    seen.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seen.hash(&mut hasher);
    hasher.finish()
}

/// Removes `.trashinfo` files whose item is gone. Young ones are left alone:
/// another program writes the info before it moves the item in.
pub fn remove_orphans_in(dirs: &TrashDirs) {
    let Ok(read) = fs::read_dir(&dirs.info) else { return };
    let settled = SystemTime::now().checked_sub(Duration::from_secs(60));
    for item in read.flatten() {
        let info_file = item.path();
        if info_file.extension().is_none_or(|e| e != "trashinfo") {
            continue;
        }
        let Some(stem) = info_file.file_stem() else { continue };
        let trashed = dirs.files.join(stem);
        let old = match (item.metadata().and_then(|m| m.modified()), settled) {
            (Ok(modified), Some(settled)) => modified < settled,
            _ => false,
        };
        if old && fs::symlink_metadata(&trashed).is_err() && Path::new(stem).components().count() == 1 {
            let _ = fs::remove_file(&info_file);
        }
    }
}

/// Puts an item back where it came from. Never overwrites: falls back to a
/// unique name in the original directory, using `RENAME_NOREPLACE` to prevent races.
pub fn restore(entry: &TrashEntry) -> io::Result<PathBuf> {
    let parent = entry
        .original
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, tr!("invalid destination", "destino inválido")))?;
    fs::create_dir_all(parent)?;

    let name = entry.original.file_name().unwrap_or(OsStr::new("restaurado"));
    let mut destination = unique_path_os(parent, name);
    for _ in 0..10_000 {
        match rename_noreplace(&entry.trashed, &destination) {
            Ok(()) => {
                sync_dir(parent);
                let _ = fs::remove_file(&entry.info_file);
                return Ok(destination);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                destination = unique_path_os(parent, name);
                continue;
            }
            Err(err) if is_cross_device(&err) => {
                if let Err(copy_err) = copy_tree(&entry.trashed, &destination) {
                    let _ = remove_tree(&destination);
                    return Err(copy_err);
                }
                remove_tree(&entry.trashed)?;
                sync_dir(parent);
                let _ = fs::remove_file(&entry.info_file);
                return Ok(destination);
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("no free name to restore to", "sem nome livre para restaurar")))
}

/// The listed entries whose `.trashinfo` is one of `info_files`.
pub fn find_in(dirs: &TrashDirs, info_files: &[PathBuf]) -> Vec<TrashEntry> {
    if !dirs.per_volume {
        return info_files.iter().filter_map(|info| read_entry(dirs, info, false)).collect();
    }
    let all = TrashDirs::all_user();
    info_files
        .iter()
        .filter_map(|info| all.iter().find_map(|candidate| read_entry(candidate, info, false)))
        .collect()
}

/// Deletes one trashed item for good, with its `.trashinfo`.
pub fn purge(entry: &TrashEntry) -> io::Result<()> {
    remove_tree(&entry.trashed)?;
    let _ = fs::remove_file(&entry.info_file);
    Ok(())
}

pub fn empty_trash() -> io::Result<()> {
    let mut first_err = None;
    for dirs in TrashDirs::all_user() {
        if let Err(err) = empty_trash_in(&dirs) {
            first_err.get_or_insert(err);
        }
    }
    first_err.map_or(Ok(()), Err)
}

pub fn empty_trash_in(dirs: &TrashDirs) -> io::Result<()> {
    for entry in list_trash_in(dirs) {
        purge(&entry)?;
    }
    remove_orphans_in(dirs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        work: PathBuf,
        dirs: TrashDirs,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join(format!("quack-trash-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(base.join("work")).unwrap();
            Self { work: base.join("work"), dirs: TrashDirs::at(base.join("Trash")) }
        }

        fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
            let path = self.work.join(name);
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.work.parent().unwrap());
        }
    }

    #[test]
    fn trashes_and_restores_a_file() {
        let fixture = Fixture::new("roundtrip");
        let file = fixture.file("nota.txt", b"conteudo importante");

        let entry = trash_one_in(&fixture.dirs, &file).unwrap();
        assert!(!file.exists(), "the original must leave its place");
        assert!(entry.trashed.exists(), "the file must be in the trash");
        assert!(entry.info_file.exists(), "the trashinfo exists");
        assert!(entry.info_file.starts_with(&fixture.dirs.info));

        let info = fs::read_to_string(&entry.info_file).unwrap();
        assert!(info.starts_with("[Trash Info]"));
        assert!(info.contains("DeletionDate="));

        let restored = restore(&entry).unwrap();
        assert_eq!(restored, file);
        assert_eq!(fs::read_to_string(&restored).unwrap(), "conteudo importante");
        assert!(!entry.info_file.exists(), "the trashinfo goes away on restore");
    }

    #[test]
    fn restore_does_not_overwrite() {
        let fixture = Fixture::new("noclobber");
        let file = fixture.file("nota.txt", b"antigo");
        let entry = trash_one_in(&fixture.dirs, &file).unwrap();
        fs::write(&file, b"novo").unwrap();

        let restored = restore(&entry).unwrap();
        assert_eq!(restored, fixture.work.join("nota 2.txt"));
        assert_eq!(fs::read_to_string(&restored).unwrap(), "antigo");
        assert_eq!(fs::read_to_string(&file).unwrap(), "novo");
    }

    #[test]
    fn lists_trashed_entries_with_dates() {
        let fixture = Fixture::new("list");
        let file = fixture.file("nota.txt", b"x");
        let entry = trash_one_in(&fixture.dirs, &file).unwrap();

        let listed = list_trash_in(&fixture.dirs);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original, file);
        assert_eq!(listed[0].trashed, entry.trashed);
        assert!(listed[0].deleted_at.is_some());
        assert_eq!(listed[0].size, 1);
    }

    #[test]
    fn an_info_file_named_dot_dot_is_never_listed() {
        let fixture = Fixture::new("dotdot");
        let file = fixture.file("nota.txt", b"x");
        trash_one_in(&fixture.dirs, &file).unwrap();
        fs::write(fixture.dirs.info.join("...trashinfo"), "[Trash Info]\nPath=/x\n").unwrap();
        let listed = list_trash_in(&fixture.dirs);
        assert_eq!(listed.len(), 1);
        empty_trash_in(&fixture.dirs).unwrap();
        assert!(fixture.dirs.files.exists(), "the trash's own folder stays");
    }

    #[test]
    fn purge_and_find_act_on_the_named_entries() {
        let fixture = Fixture::new("purge");
        let keep = trash_one_in(&fixture.dirs, &fixture.file("fica.txt", b"x")).unwrap();
        let gone = trash_one_in(&fixture.dirs, &fixture.file("sai.txt", b"x")).unwrap();
        let found = find_in(&fixture.dirs, std::slice::from_ref(&gone.info_file));
        assert_eq!(found.len(), 1);
        purge(&found[0]).unwrap();
        assert!(!gone.trashed.exists() && !gone.info_file.exists());
        assert!(keep.trashed.exists());
        assert!(list_trash_in(&fixture.dirs)[0].deleted_time().is_some());
    }

    #[test]
    fn empty_trash_removes_everything() {
        let fixture = Fixture::new("empty");
        let file = fixture.file("nota.txt", b"x");
        trash_one_in(&fixture.dirs, &file).unwrap();
        empty_trash_in(&fixture.dirs).unwrap();
        assert!(list_trash_in(&fixture.dirs).is_empty());
    }

    #[test]
    fn trashing_a_directory_works() {
        let fixture = Fixture::new("dir");
        let dir = fixture.work.join("projeto");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/a.txt"), b"x").unwrap();

        let entry = trash_one_in(&fixture.dirs, &dir).unwrap();
        assert!(entry.trashed.join("sub/a.txt").exists());

        let restored = restore(&entry).unwrap();
        assert!(restored.join("sub/a.txt").exists());
    }

    #[test]
    fn a_name_that_is_not_utf8_comes_back_the_same() {
        let fixture = Fixture::new("bytes");
        let name = OsStr::from_bytes(b"relat\xf3rio.txt");
        let file = fixture.work.join(name);
        fs::write(&file, b"x").unwrap();
        let entry = trash_one_in(&fixture.dirs, &file).unwrap();
        assert_eq!(entry.trashed.file_name(), Some(name));
        let listed = list_trash_in(&fixture.dirs);
        assert_eq!(listed[0].original, file);
        assert_eq!(restore(&listed[0]).unwrap(), file);
    }

    #[test]
    fn the_stamp_moves_with_the_trash_and_old_orphans_go() {
        let fixture = Fixture::new("stamp");
        let before = trash_stamp_in(&fixture.dirs);
        let entry = trash_one_in(&fixture.dirs, &fixture.file("a.txt", b"x")).unwrap();
        assert_ne!(trash_stamp_in(&fixture.dirs), before);

        // A young orphan may be another program mid-trash: it stays.
        fs::remove_file(&entry.trashed).unwrap();
        remove_orphans_in(&fixture.dirs);
        assert!(entry.info_file.exists());
        let old = SystemTime::now() - Duration::from_secs(120);
        fs::File::options().write(true).open(&entry.info_file).unwrap().set_modified(old).unwrap();
        remove_orphans_in(&fixture.dirs);
        assert!(!entry.info_file.exists());
    }

    #[test]
    fn trash_slot_never_overwrites_existing_trashinfo() {
        let fixture = Fixture::new("excl");
        fs::create_dir_all(&fixture.dirs.info).unwrap();
        fs::create_dir_all(&fixture.dirs.files).unwrap();
        let sentinel = fixture.dirs.info.join("nota.txt.trashinfo");
        fs::write(&sentinel, "sentinel").unwrap();
        let file = fixture.file("nota.txt", b"abc");
        let entry = trash_one_in(&fixture.dirs, &file).unwrap();
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "sentinel");
        assert_ne!(entry.info_file, sentinel);
    }

    #[test]
    fn per_volume_relative_paths_resolve_against_topdir_and_reject_traversal() {
        let fixture = Fixture::new("relpath");
        let topdir = fixture.dirs.files.parent().unwrap().parent().unwrap().to_path_buf();
        let vol_trash = TrashDirs {
            files: topdir.join(".Trash-1000/files"),
            info: topdir.join(".Trash-1000/info"),
            per_volume: true,
        };
        fs::create_dir_all(&vol_trash.files).unwrap();
        fs::create_dir_all(&vol_trash.info).unwrap();

        fs::write(vol_trash.files.join("foto.jpg"), b"1").unwrap();
        fs::write(
            vol_trash.info.join("foto.jpg.trashinfo"),
            "[Trash Info]\nPath=sub/foto.jpg\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();
        fs::write(vol_trash.files.join("raiz.jpg"), b"2").unwrap();
        fs::write(
            vol_trash.info.join("raiz.jpg.trashinfo"),
            "[Trash Info]\nPath=raiz.jpg\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();
        fs::write(vol_trash.files.join("bad.jpg"), b"3").unwrap();
        fs::write(
            vol_trash.info.join("bad.jpg.trashinfo"),
            "[Trash Info]\nPath=../escape.jpg\nDeletionDate=2026-01-01T00:00:00\n",
        )
        .unwrap();

        let entries = list_trash_in(&vol_trash);
        let paths: Vec<_> = entries.iter().map(|e| e.original.clone()).collect();
        assert!(paths.contains(&topdir.join("sub/foto.jpg")), "{paths:?}");
        assert!(paths.contains(&topdir.join("raiz.jpg")), "{paths:?}");
        assert!(!paths.iter().any(|p| p.ends_with("escape.jpg")), "{paths:?}");
    }
}
