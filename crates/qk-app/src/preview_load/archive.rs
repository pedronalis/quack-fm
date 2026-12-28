//! What an archive holds, read from its headers: zip directly, tar through
//! its decompressor within a budget, the rest through `7z l -slt`.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use qk_core::{ArchiveKind, Compression, archive_kind};
use qk_ui::{ArchiveEntry, ArchiveTree, PreviewBody};

/// Entries listed at most; the count and total still cover the rest.
pub const MAX_ENTRIES: usize = 5000;
/// A compressed tar is read through, so it stops after this much…
const TAR_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// …or this long.
const TAR_TIME: Duration = Duration::from_secs(3);
const SEVEN_ZIP_SECS: u64 = 10;

pub fn load(path: &Path) -> PreviewBody {
    let read = match path.file_name().and_then(archive_kind) {
        Some(ArchiveKind::Zip) => zip(path),
        Some(ArchiveKind::Tar(compression)) => tar(path, compression),
        Some(ArchiveKind::SevenZip) => seven_zip(path),
        Some(ArchiveKind::Single) => {
            let inside = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            return PreviewBody::Nothing(trf!("Holds a single file: {inside}", "Guarda um só arquivo: {inside}"));
        }
        None => return PreviewBody::Nothing(String::new()),
    };
    match read {
        Ok(mut tree) => {
            tree.entries = arrange(std::mem::take(&mut tree.entries));
            PreviewBody::Archive(std::sync::Arc::new(tree))
        }
        Err(err) => PreviewBody::Nothing(trf!("Could not read the archive: {err}", "Não foi possível ler o arquivo compactado: {err}")),
    }
}

const MAX_PATH_DEPTH: usize = 64;

/// In tree order, each folder before what it holds, with the folders an
/// archive leaves implied (most zips list only files) put in.
pub fn arrange(entries: Vec<ArchiveEntry>) -> Vec<ArchiveEntry> {
    let mut tree: std::collections::BTreeMap<String, ArchiveEntry> = std::collections::BTreeMap::new();
    let mut real = 0usize;
    let mut synth = 0usize;
    for entry in entries {
        if real >= MAX_ENTRIES {
            break;
        }
        // "/etc/hosts" and "a//b" have no nameless folders.
        let mut parts: Vec<&str> = entry.path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        if parts.len() > MAX_PATH_DEPTH {
            parts.truncate(MAX_PATH_DEPTH);
        }
        let mut prefix = String::with_capacity(entry.path.len());
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                prefix.push('/');
            }
            prefix.push_str(part);
            if i + 1 < parts.len() {
                if !tree.contains_key(&prefix) {
                    if synth >= MAX_ENTRIES {
                        break;
                    }
                    synth += 1;
                    tree.insert(
                        prefix.clone(),
                        ArchiveEntry { path: prefix.clone(), size: 0, dir: true },
                    );
                }
            } else {
                if !tree.contains_key(&prefix) {
                    real += 1;
                }
                tree.insert(prefix.clone(), ArchiveEntry { path: prefix.clone(), ..entry });
            }
        }
    }
    tree.into_values().collect()
}

/// Adds one entry, keeping the first `MAX_ENTRIES`.
fn push(tree: &mut ArchiveTree, path: String, size: u64, dir: bool) {
    let path = path.trim_start_matches("./").trim_end_matches('/').to_string();
    if path.is_empty() {
        return;
    }
    tree.count += 1;
    // Sizes are the archive's word: a made-up one must not overflow.
    tree.total = tree.total.saturating_add(size);
    if tree.entries.len() < MAX_ENTRIES {
        tree.entries.push(ArchiveEntry { path, size, dir });
    } else {
        tree.truncated = true;
    }
}

fn zip(path: &Path) -> io::Result<ArchiveTree> {
    let mut archive = ::zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
    let mut tree = ArchiveTree::default();
    for index in 0..archive.len() {
        // Only the central directory: nothing is decompressed.
        let file = archive.by_index_raw(index).map_err(io::Error::other)?;
        let name = String::from_utf8_lossy(file.name_raw()).into_owned();
        push(&mut tree, name, file.size(), file.is_dir());
    }
    Ok(tree)
}

/// Stops a read once it has gone past its budget of bytes or time, and
/// says so in `spent`, which the reader's owner keeps a handle to.
struct Budget<R> {
    inner: R,
    read: u64,
    started: Instant,
    spent: std::rc::Rc<std::cell::Cell<bool>>,
}

impl<R: Read> Read for Budget<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.read > TAR_BYTES || self.started.elapsed() > TAR_TIME {
            self.spent.set(true);
            return Err(io::Error::new(io::ErrorKind::TimedOut, tr!("read limit", "limite de leitura")));
        }
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        Ok(n)
    }
}

fn tar(path: &Path, compression: Compression) -> io::Result<ArchiveTree> {
    let file = BufReader::new(File::open(path)?);
    let reader = qk_core::archives::decoder(compression, file)?;
    let spent = std::rc::Rc::new(std::cell::Cell::new(false));
    tar_from(Budget { inner: reader, read: 0, started: Instant::now(), spent: spent.clone() }, &spent)
}

fn tar_from<R: Read>(reader: Budget<R>, spent: &std::cell::Cell<bool>) -> io::Result<ArchiveTree> {
    let mut archive = ::tar::Archive::new(reader);
    let mut tree = ArchiveTree::default();
    let entries = archive.entries()?;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            // Out of budget: what was read so far stands, marked partial.
            Err(_) if spent.get() => {
                tree.partial = true;
                break;
            }
            // Anything else is a broken archive, not a short list.
            Err(err) => return Err(err),
        };
        let header = entry.header();
        let dir = header.entry_type().is_dir();
        let size = if dir { 0 } else { header.size().unwrap_or(0) };
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        push(&mut tree, name, size, dir);
    }
    Ok(tree)
}

fn seven_zip(path: &Path) -> io::Result<ArchiveTree> {
    // Fedora's 7z has no RAR codec.
    if super::starts_with(path, b"Rar!") {
        return rar(path);
    }
    let mut command = Command::new("7z");
    command.args(["l", "-slt", "-ba", "-sccUTF-8", "-p-", "--"]).arg(path);
    let out = super::run_with_timeout(command, SEVEN_ZIP_SECS).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => io::Error::other(tr!("install p7zip to see this format", "instale o p7zip para ver este formato")),
        _ => err,
    })?;
    let mut tree = parse_slt(&String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        if tree.count == 0 {
            return Err(io::Error::other(String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or(tr!("7z failed", "7z falhou")).to_string()));
        }
        tree.partial = true;
    }
    Ok(tree)
}

fn rar(path: &Path) -> io::Result<ArchiveTree> {
    let mut command = Command::new("unrar");
    command.args(["lt", "-p-", "-c-", "--"]).arg(path);
    let out = super::run_with_timeout(command, SEVEN_ZIP_SECS).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => io::Error::other(tr!("install unrar to see this format", "instale o unrar para ver este formato")),
        _ => err,
    })?;
    let mut tree = parse_unrar(&String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        if tree.count == 0 {
            return Err(io::Error::other(tr!("unrar failed", "unrar falhou")));
        }
        tree.partial = true;
    }
    Ok(tree)
}

/// `unrar lt` lists each entry as indented `Key: value` lines, starting at `Name`.
fn parse_unrar(text: &str) -> ArchiveTree {
    let mut tree = ArchiveTree::default();
    let mut entry: Option<(String, u64, bool)> = None;
    for line in text.lines() {
        let Some((key, value)) = line.trim_start().split_once(": ") else { continue };
        match key {
            "Name" => {
                if let Some((path, size, dir)) = entry.take() {
                    push(&mut tree, path, size, dir);
                }
                entry = Some((value.to_string(), 0, false));
            }
            "Size" => {
                if let Some(e) = entry.as_mut() {
                    e.1 = value.trim().parse().unwrap_or(0);
                }
            }
            "Type" => {
                if let Some(e) = entry.as_mut() {
                    e.2 = value.trim() == "Directory";
                }
            }
            _ => {}
        }
    }
    if let Some((path, size, dir)) = entry {
        push(&mut tree, path, size, dir);
    }
    tree
}

/// `7z l -slt` lists each entry as `Key = value` lines, a blank line apart.
pub fn parse_slt(text: &str) -> ArchiveTree {
    let mut tree = ArchiveTree::default();
    let mut entry: Option<(String, u64, bool)> = None;
    let flush = |entry: &mut Option<(String, u64, bool)>, tree: &mut ArchiveTree| {
        if let Some((path, size, dir)) = entry.take() {
            push(tree, path, size, dir);
        }
    };
    for line in text.lines() {
        let Some((key, value)) = line.split_once(" = ") else {
            if line.trim().is_empty() {
                flush(&mut entry, &mut tree);
            }
            continue;
        };
        match key {
            "Path" => {
                flush(&mut entry, &mut tree);
                entry = Some((value.to_string(), 0, false));
            }
            "Size" => {
                if let Some(e) = entry.as_mut() {
                    e.1 = value.trim().parse().unwrap_or(0);
                }
            }
            "Folder" => {
                if let Some(e) = entry.as_mut() {
                    e.2 |= value.trim() == "+";
                }
            }
            "Attributes" => {
                if let Some(e) = entry.as_mut() {
                    e.2 |= value.trim().starts_with('D');
                }
            }
            _ => {}
        }
    }
    flush(&mut entry, &mut tree);
    tree
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("quack-archive-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tree(body: PreviewBody) -> std::sync::Arc<ArchiveTree> {
        match body {
            PreviewBody::Archive(tree) => tree,
            other => panic!("not an archive: {other:?}"),
        }
    }

    #[test]
    fn formats_by_the_whole_name() {
        use std::ffi::OsStr;
        let kind = |name: &str| archive_kind(OsStr::new(name));
        assert_eq!(kind("a.tar.gz"), Some(ArchiveKind::Tar(Compression::Gzip)));
        assert_eq!(kind("A.TGZ"), Some(ArchiveKind::Tar(Compression::Gzip)));
        assert_eq!(kind("b.tar.zst"), Some(ArchiveKind::Tar(Compression::Zstd)));
        assert_eq!(kind("c.zip"), Some(ArchiveKind::Zip));
        assert_eq!(kind("d.iso"), Some(ArchiveKind::SevenZip));
        assert_eq!(kind("notas.gz"), Some(ArchiveKind::Single));
        assert_eq!(kind("notas.txt"), None);
        assert!(qk_core::is_archive(OsStr::new("x.tar.xz")) && !qk_core::is_archive(OsStr::new("d.ISO")));
        let odd = std::os::unix::ffi::OsStrExt::from_bytes(b"\xff.tar.gz");
        assert_eq!(archive_kind(odd), Some(ArchiveKind::Tar(Compression::Gzip)));
    }

    #[test]
    fn lists_a_zip_with_a_name_that_is_not_utf8() {
        let dir = scratch("zip");
        let path = dir.join("fotos.zip");
        let mut zip = ::zip::ZipWriter::new(File::create(&path).unwrap());
        let options = ::zip::write::SimpleFileOptions::default();
        zip.add_directory("fotos/", options).unwrap();
        zip.start_file("fotos/praia.jpg", options).unwrap();
        zip.write_all(&[7; 300]).unwrap();
        zip.start_file("fotos/caf\u{e9}.txt", options).unwrap();
        zip.write_all(b"oi").unwrap();
        zip.finish().unwrap();
        let tree = tree(load(&path));
        assert_eq!(tree.count, 3);
        assert_eq!(tree.total, 302);
        assert!(tree.entries.iter().any(|e| e.path == "fotos" && e.dir));
        assert!(tree.entries.iter().any(|e| e.path == "fotos/café.txt" && e.size == 2));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lists_a_tar_gz_and_stops_at_the_most_entries() {
        let dir = scratch("tgz");
        let path = dir.join("projeto.tar.gz");
        let gz = flate2::write::GzEncoder::new(File::create(&path).unwrap(), flate2::Compression::fast());
        let mut builder = ::tar::Builder::new(gz);
        for i in 0..MAX_ENTRIES + 10 {
            let mut header = ::tar::Header::new_gnu();
            header.set_size(3);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, format!("src/{i}.rs"), &b"abc"[..]).unwrap();
        }
        let mut header = ::tar::Header::new_gnu();
        header.set_size(1);
        header.set_cksum();
        builder.append_data(&mut header, std::path::Path::new("odd"), &b"x"[..]).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let tree = tree(load(&path));
        assert_eq!(tree.count, MAX_ENTRIES + 11);
        // The first entries, and the folder "src" they imply.
        assert_eq!(tree.entries.len(), MAX_ENTRIES + 1);
        assert_eq!(tree.entries[0].path, "src");
        assert!(tree.truncated);
        assert_eq!(tree.total, 3 * (MAX_ENTRIES as u64 + 10) + 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_broken_archive_says_so() {
        let dir = scratch("broken");
        let path = dir.join("quebrado.zip");
        std::fs::write(&path, b"isto nao e um zip").unwrap();
        assert!(matches!(load(&path), PreviewBody::Nothing(m) if m.contains("archive")));
        let tgz = dir.join("quebrado.tar.gz");
        std::fs::write(&tgz, b"tambem nao").unwrap();
        assert!(matches!(load(&tgz), PreviewBody::Nothing(m) if !m.is_empty()));
        // Cut off halfway: an error, not a short list.
        let good = dir.join("bom.tar");
        let mut builder = ::tar::Builder::new(File::create(&good).unwrap());
        for i in 0..20 {
            let mut header = ::tar::Header::new_gnu();
            header.set_size(600);
            header.set_cksum();
            builder.append_data(&mut header, format!("f{i}"), &[0u8; 600][..]).unwrap();
        }
        builder.into_inner().unwrap();
        let bytes = std::fs::read(&good).unwrap();
        let cut = dir.join("cortado.tar");
        let mut broken = bytes[..bytes.len() / 2].to_vec();
        broken.extend_from_slice(&[0xab; 700]);
        std::fs::write(&cut, broken).unwrap();
        assert!(matches!(load(&cut), PreviewBody::Nothing(m) if m.contains("archive")));
        assert!(matches!(load(&dir.join("notas.txt.gz")), PreviewBody::Nothing(m) if m.contains("notas.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn puts_folders_before_what_they_hold() {
        let file = |path: &str| ArchiveEntry { path: path.into(), size: 1, dir: false };
        let paths: Vec<String> =
            arrange(vec![file("b/z.txt"), file("a.txt"), file("b/c/d.txt")]).into_iter().map(|e| e.path).collect();
        assert_eq!(paths, ["a.txt", "b", "b/c", "b/c/d.txt", "b/z.txt"]);
        let paths: Vec<String> = arrange(vec![file("/etc/hosts"), file("a//b")]).into_iter().map(|e| e.path).collect();
        assert_eq!(paths, ["a", "a/b", "etc", "etc/hosts"]);
    }

    #[test]
    fn reads_what_unrar_lists() {
        let text = "\nArchive: a.rar\nDetails: RAR 5\n\n        Name: capa.jpg\n        Type: File\n        Size: 402080\n Packed size: 1\n\n        Name: extras\n        Type: Directory\n\n        Name: extras/p 2.jpg\n        Type: File\n        Size: 7\n";
        let tree = parse_unrar(text);
        assert_eq!((tree.count, tree.total), (3, 402087));
        assert!(tree.entries[1].dir && tree.entries[2].path == "extras/p 2.jpg");
    }

    #[test]
    fn reads_what_7z_lists() {
        let text = "Path = docs\nFolder = +\nSize = 0\n\nPath = docs/leia.txt\nSize = 120\nAttributes = A\n\nPath = img.iso.bin\nSize = 4096\nAttributes = D_\n";
        let tree = parse_slt(text);
        assert_eq!(tree.count, 3);
        assert_eq!(tree.total, 4216);
        assert!(tree.entries[0].dir && !tree.entries[1].dir && tree.entries[2].dir);
    }

    #[test]
    fn arrange_caps_depth_and_entries() {
        let deep = (0..120).map(|i| format!("d{i}")).collect::<Vec<_>>().join("/");
        let arranged = arrange(vec![ArchiveEntry { path: deep, size: 1, dir: false }]);
        assert!(arranged.iter().all(|e| e.path.split('/').count() <= MAX_PATH_DEPTH));
        let many: Vec<_> = (0..(MAX_ENTRIES + 500))
            .map(|i| ArchiveEntry { path: format!("f{i}.txt"), size: 1, dir: false })
            .collect();
        assert!(arrange(many).len() <= MAX_ENTRIES);
    }
}
