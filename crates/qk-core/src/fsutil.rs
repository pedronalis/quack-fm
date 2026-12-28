//! Filesystem helpers shared by the operations engine and the trash.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Linux `EXDEV`: rename across devices.
pub const EXDEV: i32 = 18;

/// `rename_noreplace` for disks that refuse its flag.
// shortcut: a name taken between the check and the rename is replaced; use
// link + unlink for files if another program ever writes to the same folder.
fn rename_if_free(from: &Path, to: &Path) -> io::Result<()> {
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from_raw_os_error(libc::EEXIST)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(err) => Err(err),
    }
}

/// Moves `from` to `to` only when nothing is at `to` (not even a dangling
/// link): `AlreadyExists` otherwise. Both on the same disk. Atomic, except where `rename_if_free` steps in.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let invalid = |_| io::Error::new(io::ErrorKind::InvalidInput, tr!("the path has a NUL byte", "caminho com byte nulo"));
    let c_from = CString::new(from.as_os_str().as_bytes()).map_err(invalid)?;
    let c_to = CString::new(to.as_os_str().as_bytes()).map_err(invalid)?;
    // SAFETY: both are valid NUL-terminated paths for the duration of the call.
    // SAFETY: `c_from` and `c_to` are valid NUL-terminated C strings live for this call.
    let result =
        unsafe { libc::renameat2(libc::AT_FDCWD, c_from.as_ptr(), libc::AT_FDCWD, c_to.as_ptr(), libc::RENAME_NOREPLACE) };
    if result == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // ntfs-3g, like most FUSE disks and NFS, refuses the flag, not the move.
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => rename_if_free(from, to),
        _ => Err(err),
    }
}

pub fn is_cross_device(err: &io::Error) -> bool {
    err.raw_os_error() == Some(EXDEV)
}

/// A name is taken by anything there, a link that leads nowhere included.
pub fn path_taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn taken(path: &Path) -> bool {
    path_taken(path)
}

/// Flushes directory metadata after a create/rename (best effort on FS that refuse).
pub fn sync_dir(path: &Path) {
    let _ = fs::File::open(path).and_then(|dir| dir.sync_all());
}

/// `nome.txt` -> `nome 2.txt`, `nome 3.txt`, ... until free in `dir`.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !taken(&candidate) {
        return candidate;
    }

    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };

    for counter in 2..10_000 {
        let file_name = match extension {
            Some(ext) => format!("{stem} {counter}.{ext}"),
            None => format!("{stem} {counter}"),
        };
        let candidate = dir.join(file_name);
        if !taken(&candidate) {
            return candidate;
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let fallback = match extension {
        Some(ext) => format!("{stem} {stamp}.{ext}"),
        None => format!("{stem} {stamp}"),
    };
    dir.join(fallback)
}

/// [`unique_path`] for any name: one that is not UTF-8 keeps its bytes and
/// gets the counter at the end.
pub fn unique_path_os(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    if let Some(name) = name.to_str() {
        return unique_path(dir, name);
    }
    let candidate = dir.join(name);
    if !taken(&candidate) {
        return candidate;
    }
    for counter in 2..10_000 {
        let mut file_name = name.to_os_string();
        file_name.push(format!(" {counter}"));
        let candidate = dir.join(file_name);
        if !taken(&candidate) {
            return candidate;
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut file_name = name.to_os_string();
    file_name.push(format!(" {stamp}"));
    dir.join(file_name)
}

/// Opens a regular file without following symlinks or blocking on FIFOs.
pub fn open_regular_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, tr!("not a regular file", "não é um arquivo regular")));
    }
    Ok(file)
}

/// Creates/truncates a regular file without following an existing symlink at `path`.
fn create_nofollow(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn best_effort_permissions(path: &Path, perms: fs::Permissions) {
    let _ = fs::set_permissions(path, perms);
}

pub fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(from)?;
        let _ = fs::remove_file(to);
        return std::os::unix::fs::symlink(target, to);
    }
    if metadata.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        keep_attributes(from, to, false);
        best_effort_permissions(to, metadata.permissions());
        return Ok(());
    }
    if !metadata.file_type().is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, tr!("special files can't be copied", "tipo de arquivo especial não pode ser copiado")));
    }
    {
        use std::io::Write;
        let mut src = open_regular_nofollow(from)?;
        let mut dst = create_nofollow(to)?;
        io::copy(&mut src, &mut dst)?;
        dst.flush()?;
        dst.sync_all()?;
    }
    keep_attributes(from, to, false);
    let _ = fs::set_permissions(to, metadata.permissions());
    keep_mtime(to, &metadata);
    Ok(())
}

/// What a copy keeps of the original besides its content: the `user.*`
/// attributes (Quack's tags and what other programs left there), or only the
/// tags when `tags_only`. Call it before the mode is set, a read-only file
/// takes no attribute. Best effort: FAT and exFAT have nowhere to put them.
pub fn keep_attributes(from: &Path, to: &Path, tags_only: bool) {
    let Ok(names) = xattr::list(from) else { return };
    let kept = |name: &std::ffi::OsStr| {
        if tags_only { name == crate::tags::ATTRIBUTE } else { name.as_encoded_bytes().starts_with(b"user.") }
    };
    for name in names.filter(|name| kept(name)) {
        if let Ok(Some(value)) = xattr::get(from, &name) {
            let _ = xattr::set(to, &name, &value);
        }
    }
}

/// A copy keeps the original's modification date, as the Finder does:
/// comparing two folders after a copy then finds them equal.
fn keep_mtime(to: &Path, from: &fs::Metadata) {
    if let Ok(mtime) = from.modified() {
        // Read-only is enough to set the times of a file one owns (and the
        // copy already carries a read-only original's mode).
        let _ = fs::File::open(to).and_then(|file| file.set_modified(mtime));
    }
}

pub fn remove_tree(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Size used for progress and for "how much is left". Directories are walked.
pub fn path_size(path: &Path) -> u64 {
    let Ok(metadata) = fs::symlink_metadata(path) else { return 0 };
    if !metadata.is_dir() {
        return metadata.len();
    }
    let mut total = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            total += path_size(&entry.path());
        }
    }
    total
}

/// Copies with progress reporting and cancellation, in 1 MiB chunks.
pub fn copy_file_with_progress<F>(
    from: &Path,
    to: &Path,
    mut on_chunk: F,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()>
where
    F: FnMut(u64),
{
    use std::io::{Read, Write};

    let mut source = open_regular_nofollow(from)?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut target = create_nofollow(to)?;
    let mut buffer = vec![0u8; 1024 * 1024];

    loop {
        if cancelled() {
            drop(target);
            let _ = fs::remove_file(to);
            return Err(io::Error::new(io::ErrorKind::Interrupted, tr!("canceled", "cancelado")));
        }
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read])?;
        on_chunk(read as u64);
    }

    target.flush()?;
    target.sync_all()?;
    keep_attributes(from, to, false);
    if let Ok(metadata) = fs::metadata(from) {
        let _ = fs::set_permissions(to, metadata.permissions());
        if let Ok(mtime) = metadata.modified() {
            let _ = target.set_modified(mtime);
        }
    }
    Ok(())
}

/// blake3 of a file, streamed.
pub fn hash_file(path: &Path) -> io::Result<blake3::Hash> {
    use std::io::Read;

    let mut file = open_regular_nofollow(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize())
}

/// Computes both BLAKE3 and SHA-256 hex digests in a single streaming read.
pub fn hash_file_blake3_and_sha256(path: &Path) -> io::Result<(String, String)> {
    use std::io::Read;

    let mut file = open_regular_nofollow(path)?;
    let mut blake = blake3::Hasher::new();
    let mut sha = crate::digest::Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        blake.update(&buffer[..read]);
        sha.update(&buffer[..read]);
    }
    Ok((blake.finalize().to_hex().to_string(), crate::digest::hex(&sha.finalize())))
}

#[cfg(test)]
mod hash_pair_tests {
    use super::*;

    #[test]
    fn hash_file_blake3_and_sha256_matches_single_shot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.bin");
        let data = b"quack aaa dual digest payload";
        fs::write(&path, data).unwrap();
        let (b3, s256) = hash_file_blake3_and_sha256(&path).unwrap();
        assert_eq!(b3, blake3::hash(data).to_hex().to_string());
        assert_eq!(s256, crate::digest::hex(&crate::digest::sha256(data)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quack-fsutil-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn unique_path_appends_counters_keeping_the_extension() {
        let dir = temp("unique");
        fs::write(dir.join("nota.txt"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "nota.txt"), dir.join("nota 2.txt"));
        fs::write(dir.join("nota 2.txt"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "nota.txt"), dir.join("nota 3.txt"));
        assert_eq!(unique_path(&dir, "outro.txt"), dir.join("outro.txt"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_disk_without_the_noreplace_flag_still_moves_and_never_overwrites() {
        let dir = temp("noreplace");
        let at = |name: &str| dir.join(name);
        fs::write(at("a.txt"), b"a").unwrap();
        fs::create_dir(at("pasta")).unwrap();
        fs::write(at("pasta/b.txt"), b"b").unwrap();

        rename_if_free(&at("a.txt"), &at("livre.txt")).unwrap();
        rename_if_free(&at("pasta"), &at("livre")).unwrap();
        assert_eq!(fs::read(at("livre.txt")).unwrap(), b"a");
        assert_eq!(fs::read(at("livre/b.txt")).unwrap(), b"b");

        // A plain rename replaces each of these without a word.
        fs::write(at("ocupado.txt"), b"fica").unwrap();
        fs::create_dir(at("vazia")).unwrap();
        std::os::unix::fs::symlink("nada", at("solto")).unwrap();
        for (from, to) in [("livre.txt", "ocupado.txt"), ("livre", "vazia"), ("livre.txt", "solto")] {
            let err = rename_if_free(&at(from), &at(to)).expect_err(to);
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{to}");
            assert!(path_taken(&at(from)), "{from}");
        }
        assert_eq!(fs::read(at("ocupado.txt")).unwrap(), b"fica");
        assert_eq!(fs::read_link(at("solto")).unwrap(), Path::new("nada"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copies_and_removes_trees() {
        let dir = temp("tree");
        let from = dir.join("origem");
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("a.txt"), b"conteudo").unwrap();
        fs::write(from.join("sub/b.txt"), b"mais").unwrap();

        let to = dir.join("destino");
        copy_tree(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("a.txt")).unwrap(), "conteudo");
        assert_eq!(fs::read_to_string(to.join("sub/b.txt")).unwrap(), "mais");
        assert_eq!(path_size(&from), 12); // "conteudo" (8) + "mais" (4)

        remove_tree(&to).unwrap();
        assert!(!to.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hashes_are_stable_and_content_based() {
        let dir = temp("hash");
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        fs::write(&a, vec![7u8; 100_000]).unwrap();
        fs::write(&b, vec![7u8; 100_000]).unwrap();
        assert_eq!(hash_file(&a).unwrap(), hash_file(&b).unwrap());
        fs::write(&b, vec![8u8; 100_000]).unwrap();
        assert_ne!(hash_file(&a).unwrap(), hash_file(&b).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelled_copy_leaves_no_partial_file() {
        let dir = temp("cancel");
        let from = dir.join("grande.bin");
        fs::write(&from, vec![1u8; 3 * 1024 * 1024]).unwrap();
        let to = dir.join("copia.bin");

        let result = copy_file_with_progress(&from, &to, |_| {}, &|| true);
        assert!(result.is_err());
        assert!(!to.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
