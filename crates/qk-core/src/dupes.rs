//! Files with the same contents under one folder.
//!
//! Only files of the same size are read: first their first 64 KiB, then the
//! whole file for those still equal (blake3). Empty files, links and a
//! second name of the same file (a hard link) are not copies.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DupeGroup {
    /// Each copy's size.
    pub size: u64,
    /// Oldest first: the one to keep.
    pub files: Vec<(PathBuf, Option<SystemTime>)>,
}

impl DupeGroup {
    /// What the copies past the first take.
    pub fn wasted(&self) -> u64 {
        self.size.saturating_mul((self.files.len() as u64).saturating_sub(1))
    }
}

const HEAD: u64 = 64 * 1024;

/// The groups under `root`, the most copies first, then the most space. `progress` gets the
/// files seen and the bytes read so far. Hidden files and folders are skipped, and so are
/// other disks mounted below `root`.
// shortcut: hidden folders (.cache, .git) are skipped wholesale; a setting if they are ever wanted.
pub fn find(root: &Path, cancelled: &dyn Fn() -> bool, progress: &dyn Fn(u64, u64)) -> Vec<DupeGroup> {
    let mut by_size: HashMap<u64, Vec<(PathBuf, Option<SystemTime>)>> = HashMap::new();
    let mut seen_inodes = HashSet::new();
    let mut seen = 0u64;
    let walk = walkdir::WalkDir::new(root)
        .follow_links(false)
        .same_file_system(true)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_name().as_encoded_bytes().starts_with(b"."));
    for entry in walk.flatten() {
        if cancelled() {
            return Vec::new();
        }
        // Links are walked as themselves (not followed), so only real files count.
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        seen += 1;
        if seen.is_multiple_of(512) {
            progress(seen, 0);
        }
        // A second name for the same file (a hard link, a bind mount) is not a copy.
        if meta.len() == 0 || !seen_inodes.insert((meta.dev(), meta.ino())) {
            continue;
        }
        by_size.entry(meta.len()).or_default().push((entry.into_path(), meta.modified().ok()));
    }
    progress(seen, 0);
    let read = std::cell::Cell::new(0u64);
    let buffer = std::cell::RefCell::new(vec![0u8; 1024 * 1024]);
    let digest = |path: &Path, size: u64, limit: Option<u64>| {
        let mut buffer = buffer.borrow_mut();
        digest(path, size, limit, &mut buffer, cancelled, &|n| {
            read.set(read.get() + n);
            progress(seen, read.get());
        })
    };

    let mut groups = Vec::new();
    for (size, files) in by_size.into_iter().filter(|(_, files)| files.len() > 1) {
        let mut heads = split(files, |path| digest(path, size, Some(HEAD)));
        if size >= HEAD {
            heads = heads.into_iter().flat_map(|files| split(files, |path| digest(path, size, None))).collect();
        }
        if cancelled() {
            return Vec::new();
        }
        for mut files in heads {
            files.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            groups.push(DupeGroup { size, files });
        }
    }
    groups.sort_by(|a, b| {
        (b.files.len(), b.wasted()).cmp(&(a.files.len(), a.wasted())).then_with(|| a.files[0].0.cmp(&b.files[0].0))
    });
    groups
}

/// The files with the same key, in groups of two or more; unreadable ones drop out.
fn split<T>(
    files: Vec<(PathBuf, Option<SystemTime>)>,
    key: impl Fn(&Path) -> io::Result<T>,
) -> Vec<Vec<(PathBuf, Option<SystemTime>)>>
where
    T: std::hash::Hash + Eq,
{
    let mut by_key: HashMap<T, Vec<_>> = HashMap::new();
    for file in files {
        if let Ok(key) = key(&file.0) {
            by_key.entry(key).or_default().push(file);
        }
    }
    by_key.into_values().filter(|files| files.len() > 1).collect()
}

/// blake3 of the first `limit` bytes (or all of them), stopping when cancelled.
// Like fsutil::hash_file, plus the limit, the cancel and the shared buffer a search over many files needs.
fn digest(
    path: &Path,
    expected_size: u64,
    limit: Option<u64>,
    buffer: &mut [u8],
    cancelled: &dyn Fn() -> bool,
    read_bytes: &dyn Fn(u64),
) -> io::Result<blake3::Hash> {
    let file = crate::fsutil::open_regular_nofollow(path)?;
    if file.metadata()?.len() != expected_size {
        return Err(io::Error::new(io::ErrorKind::InvalidData, tr!("the size changed", "tamanho mudou")));
    }
    let mut reader = file.take(limit.unwrap_or(u64::MAX));
    let mut hasher = blake3::Hasher::new();
    let mut total = 0u64;
    loop {
        if cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        let read = reader.read(buffer)?;
        if read == 0 {
            if limit.is_none() && total != expected_size {
                return Err(io::Error::new(io::ErrorKind::InvalidData, tr!("the size changed", "tamanho mudou")));
            }
            return Ok(hasher.finalize());
        }
        total = total.saturating_add(read as u64);
        read_bytes(read as u64);
        hasher.update(&buffer[..read]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    #[test]
    fn copies_group_oldest_first_and_links_empties_and_hidden_do_not_count() {
        let root = std::env::temp_dir().join(format!("quack-dupes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(root.join(".escondida")).unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut other = big.clone();
        *other.last_mut().unwrap() ^= 1; // same size and head, other tail
        fs::write(root.join("a/novo.bin"), &big).unwrap();
        fs::write(root.join("velho.bin"), &big).unwrap();
        fs::write(root.join("a/b/quase.bin"), &other).unwrap();
        fs::write(root.join(".escondida/copia.bin"), &big).unwrap();
        fs::hard_link(root.join("velho.bin"), root.join("a/b/mesmo-arquivo.bin")).unwrap();
        std::os::unix::fs::symlink(root.join("velho.bin"), root.join("link.bin")).unwrap();
        fs::write(root.join("vazio1"), b"").unwrap();
        fs::write(root.join("vazio2"), b"").unwrap();
        fs::write(root.join("x.txt"), b"igual").unwrap();
        fs::write(root.join("a/y.txt"), b"igual").unwrap();
        let old = SystemTime::now() - Duration::from_secs(86_400);
        fs::File::options().write(true).open(root.join("velho.bin")).unwrap().set_modified(old).unwrap();

        let groups = find(&root, &|| false, &|_, _| {});
        let names: Vec<Vec<String>> = groups
            .iter()
            .map(|g| g.files.iter().map(|f| f.0.strip_prefix(&root).unwrap().display().to_string()).collect())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        // Two copies each: the bigger waste comes first.
        // The hard link is either name of velho.bin, never a third copy.
        assert_eq!(names[0].len(), 2, "{names:?}");
        assert!(names[0][0] == "velho.bin" || names[0][0] == "a/b/mesmo-arquivo.bin", "{names:?}");
        assert_eq!(names[0][1], "a/novo.bin");
        assert_eq!(groups[0].wasted(), 200_000);
        let mut small = names[1].clone();
        small.sort();
        assert_eq!(small, ["a/y.txt", "x.txt"]);

        // Cancelled, nothing comes back.
        assert!(find(&root, &|| true, &|_, _| {}).is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
