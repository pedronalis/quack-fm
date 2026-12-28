//! Transactional archives, called only by the serial operations worker.
use crate::ops::{ArchiveFormat, CompressOptions, OpOutcome, OpProgress, OpRequest, SecretString, UndoAction};
use crate::{archive_kind, ArchiveKind, Compression};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// Safety ceilings against decompression bombs.
pub(super) const MAX_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub(super) const MAX_ARCHIVE_FILES: usize = 200_000;

pub fn password_required() -> &'static str {
    tr!("Password-protected archive", "Compactado com senha")
}

pub fn password_wrong() -> &'static str {
    tr!("Wrong password", "Senha incorreta")
}

pub fn is_password_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    message.contains(password_required())
        || message.contains(password_wrong())
        || lower.contains("wrong password")
        || lower.contains("encrypted")
        || lower.contains("password")
}

pub(super) fn bomb_error() -> io::Error {
    io::Error::other(tr!("The archive exceeds the safety limit", "Compactado excede o limite de segurança"))
}

pub(super) fn invalid() -> io::Error {
    io::Error::other(tr!("Unsafe path or invalid entry in the archive", "Caminho perigoso ou entrada inválida no compactado"))
}
pub(super) fn check(cancel: &dyn Fn() -> bool) -> io::Result<()> {
    if cancel() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            tr!("Operation canceled", "Operação cancelada"),
        ))
    } else {
        Ok(())
    }
}

/// Only formats we can extract; a disc image opens as a disk instead.
pub fn can_extract(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        matches!(
            archive_kind(name),
            Some(ArchiveKind::Zip | ArchiveKind::Tar(_) | ArchiveKind::Single)
        ) || path.extension().is_some_and(|ext| {
            ["7z", "rar", "cbr"]
                .iter()
                .any(|s| ext.eq_ignore_ascii_case(s))
        })
    })
}

pub fn archive_name(sources: &[PathBuf], format: ArchiveFormat) -> OsString {
    let mut name = if sources.len() == 1 {
        sources[0]
            .file_name()
            .unwrap_or(OsStr::new(tr!("Archive", "Arquivo")))
            .to_os_string()
    } else {
        OsString::from(tr!("Archive", "Arquivos"))
    };
    name.push(format.extension());
    name
}

pub fn zip_name(sources: &[PathBuf]) -> OsString {
    archive_name(sources, ArchiveFormat::Zip)
}

/// Where `.partN` starts in a `X.partN.rar` name.
fn part_at(name: &[u8]) -> Option<usize> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(b".rar")?;
    let at = stem.windows(5).rposition(|w| w == b".part")?;
    let digits = &stem[at + 5..];
    (!digits.is_empty() && digits.iter().all(u8::is_ascii_digit)).then_some(at)
}

/// `X.part3.rar` gives `X.part1.rar`, with the same digit width; by name only.
pub fn first_part(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.as_bytes();
    let at = part_at(name)?;
    let width = name.len() - ".rar".len() - (at + ".part".len());
    let mut first = name[..at + ".part".len()].to_vec();
    first.extend(std::iter::repeat_n(b'0', width - 1));
    first.push(b'1');
    first.extend_from_slice(&name[name.len() - ".rar".len()..]);
    Some(path.with_file_name(OsStr::from_bytes(&first)))
}

fn folder_name(archive: &Path) -> OsString {
    let name = archive.file_name().unwrap_or(OsStr::new(tr!("Archive", "Arquivo")));
    let bytes = name.as_bytes();
    if let Some(at) = part_at(bytes).filter(|&at| at > 0) {
        return OsStr::from_bytes(&bytes[..at]).to_os_string();
    }
    let lower = bytes.to_ascii_lowercase();
    for suffix in [
        ".tar.bz2", ".tar.zst", ".tar.gz", ".tar.xz", ".tar.lzma", ".tar.lz", ".tlz", ".tbz2", ".tzst", ".tgz", ".txz", ".tbz",
        ".tar", ".zip", ".cbz", ".7z", ".rar", ".cbr",
    ] {
        if lower.ends_with(suffix.as_bytes()) && bytes.len() > suffix.len() {
            return OsStr::from_bytes(&bytes[..bytes.len() - suffix.len()]).to_os_string();
        }
    }
    name.to_os_string()
}

/// Linux no-replace rename closes the race after unique_path, including dangling links.
pub(crate) fn publish(from: &Path, dir: &Path, name: &OsStr) -> io::Result<PathBuf> {
    for counter in 0..10_000 {
        let target = if counter == 0 {
            crate::fsutil::unique_path_os(dir, name)
        } else {
            let mut next = name.to_os_string();
            next.push(format!(" {}", counter + 1));
            dir.join(next)
        };
        match crate::fsutil::rename_noreplace(from, &target) {
            Ok(()) => return Ok(target),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other(tr!("No free name for the result", "Não há nome livre para o resultado")))
}

pub(crate) fn execute(
    request: &OpRequest,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> OpOutcome {
    let result = (|| {
        check(cancel)?;
        match request {
            OpRequest::Compress { sources, dest, options } => {
                compress(sources, dest, options, cancel, progress)
            }
            OpRequest::Extract { archive, dest_dir, password } => {
                extract(archive, dest_dir, None, password.as_ref(), cancel, progress)
            }
            OpRequest::ExtractSelected { archive, dest_dir, entries, password } => {
                extract(archive, dest_dir, Some(entries.as_slice()), password.as_ref(), cancel, progress)
            }
            _ => unreachable!(),
        }
    })();
    let mut out = OpOutcome::default();
    match result {
        Ok(path) => {
            out.completed = 1;
            out.undo.push(UndoAction::TrashCreated(path));
        }
        Err(e) if e.kind() == io::ErrorKind::Interrupted => out.cancelled = true,
        Err(e) => {
            let path = match request {
                OpRequest::Compress { dest, .. } => dest,
                OpRequest::Extract { archive, .. } | OpRequest::ExtractSelected { archive, .. } => archive,
                _ => unreachable!(),
            };
            out.failed.push((path.clone(), e.to_string()));
        }
    }
    out
}

struct Meter<'a, R> {
    reader: R,
    cancel: &'a dyn Fn() -> bool,
    report: &'a mut dyn FnMut(OpProgress),
    path: &'a Path,
    done: u64,
    total: u64,
}
impl<R: Read> Read for Meter<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        check(self.cancel)?;
        let n = self.reader.read(buf)?;
        self.done = self.done.saturating_add(n as u64);
        (self.report)(OpProgress {
            item: 0,
            items: 1,
            current: self.path.to_path_buf(),
            bytes_done: self.done,
            bytes_total: self.total,
        });
        Ok(n)
    }
}
fn copy(
    reader: &mut impl Read,
    writer: &mut impl Write,
    cancel: &dyn Fn() -> bool,
) -> io::Result<u64> {
    copy_limited(reader, writer, u64::MAX, cancel)
}

fn copy_limited(
    reader: &mut impl Read,
    writer: &mut impl Write,
    limit: u64,
    cancel: &dyn Fn() -> bool,
) -> io::Result<u64> {
    let mut buf = [0; 64 * 1024];
    let mut total = 0u64;
    loop {
        check(cancel)?;
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > limit {
            return Err(bomb_error());
        }
        writer.write_all(&buf[..n])?;
    }
    Ok(total)
}

fn compress(
    sources: &[PathBuf],
    dest: &Path,
    options: &CompressOptions,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> io::Result<PathBuf> {
    if sources.is_empty() {
        return Err(io::Error::other(tr!("Select a file", "Selecione um arquivo")));
    }
    let has_password = options.password.as_ref().is_some_and(|p| !p.is_empty());
    match options.format {
        ArchiveFormat::Zip if !has_password => compress_zip(sources, dest, options.level, cancel, progress),
        ArchiveFormat::Zip | ArchiveFormat::SevenZip => {
            crate::archives_seven::compress_7z(sources, dest, options, cancel, progress)
        }
        ArchiveFormat::TarZst => compress_tar(sources, dest, Compression::Zstd, options.level, cancel, progress),
        ArchiveFormat::TarGz => compress_tar(sources, dest, Compression::Gzip, options.level, cancel, progress),
        ArchiveFormat::TarXz => compress_tar(sources, dest, Compression::Xz, options.level, cancel, progress),
    }
}

fn compress_zip(
    sources: &[PathBuf],
    dest: &Path,
    level: u8,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> io::Result<PathBuf> {
    let dir = dest.parent().ok_or_else(invalid)?;
    let mut entries = Vec::new();
    for source in sources {
        collect(
            source,
            Path::new(source.file_name().ok_or_else(invalid)?),
            &mut entries,
            cancel,
        )?;
    }
    let total = entries
        .iter()
        .fold(0u64, |sum, (_, _, size)| sum.saturating_add(*size));
    // Staging starts after traversal: a selected ancestor can never include its own output.
    let stage = tempfile::Builder::new()
        .prefix(".quack-zip-")
        .tempdir_in(dir)?;
    let file = File::create(stage.path().join("result"))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(i64::from(level.min(9))));
    let mut done = 0;
    for (source, relative, size) in entries {
        check(cancel)?;
        // zip's writer requires UTF-8. Refuse rather than silently change a native filename.
        let name = relative
            .to_str()
            .ok_or_else(|| io::Error::other(tr!("The zip format needs UTF-8 names", "O formato zip exige nomes em UTF-8")))?;
        let md = fs::symlink_metadata(&source)?;
        let opts = options.unix_permissions(md.permissions().mode() & 0o777);
        if md.is_dir() {
            zip.add_directory(name, opts)?;
        } else if md.file_type().is_symlink() {
            let target = fs::read_link(&source)?;
            let target = target.to_str().ok_or_else(invalid)?;
            safe_link(&relative, Path::new(target), Path::new(""))?;
            zip.add_symlink(name, target, opts)?;
        } else {
            zip.start_file(name, opts)?;
            // O_NOFOLLOW also refuses a file replaced with a symlink after traversal.
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&source)?;
            if !file.metadata()?.is_file() {
                return Err(invalid());
            }
            let mut meter = Meter {
                reader: file,
                cancel,
                report: progress,
                path: &source,
                done,
                total,
            };
            copy(&mut meter, &mut zip, cancel)?;
            done = meter.done;
        }
        if size == 0 {
            progress(OpProgress {
                item: 0,
                items: 1,
                current: source,
                bytes_done: done,
                bytes_total: total,
            });
        }
    }
    zip.finish()?.sync_all()?;
    check(cancel)?;
    publish(
        &stage.path().join("result"),
        dir,
        dest.file_name().ok_or_else(invalid)?,
    )
}

fn compress_tar(
    sources: &[PathBuf],
    dest: &Path,
    kind: Compression,
    level: u8,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> io::Result<PathBuf> {
    let dir = dest.parent().ok_or_else(invalid)?;
    let mut entries = Vec::new();
    for source in sources {
        collect(
            source,
            Path::new(source.file_name().ok_or_else(invalid)?),
            &mut entries,
            cancel,
        )?;
    }
    let total = entries
        .iter()
        .fold(0u64, |sum, (_, _, size)| sum.saturating_add(*size));
    let stage = tempfile::Builder::new()
        .prefix(".quack-tar-")
        .tempdir_in(dir)?;
    let staged = stage.path().join("result");
    let file = File::create(&staged)?;
    match kind {
        Compression::Zstd => {
            let zlevel = match level {
                0..=2 => 1,
                3..=6 => 3,
                _ => 12,
            };
            let enc = zstd::Encoder::new(file, zlevel)?;
            let mut tar = tar::Builder::new(enc);
            write_tar_entries(&mut tar, entries, total, cancel, progress)?;
            let enc = tar.into_inner()?;
            enc.finish()?.sync_all()?;
        }
        Compression::Gzip => {
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::new(u32::from(level.min(9))));
            let mut tar = tar::Builder::new(enc);
            write_tar_entries(&mut tar, entries, total, cancel, progress)?;
            let enc = tar.into_inner()?;
            enc.finish()?.sync_all()?;
        }
        Compression::Xz => {
            let opts = lzma_rust2::XzOptions::with_preset(u32::from(level.min(9)));
            let enc = lzma_rust2::XzWriter::new(file, opts)?;
            let mut tar = tar::Builder::new(enc);
            write_tar_entries(&mut tar, entries, total, cancel, progress)?;
            let enc = tar.into_inner()?;
            enc.finish()?.sync_all()?;
        }
        _ => return Err(invalid()),
    }
    check(cancel)?;
    publish(&staged, dir, dest.file_name().ok_or_else(invalid)?)
}

fn write_tar_entries<W: Write>(
    tar: &mut tar::Builder<W>,
    entries: Vec<(PathBuf, PathBuf, u64)>,
    total: u64,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> io::Result<()> {
    let mut done = 0u64;
    for (source, relative, size) in entries {
        check(cancel)?;
        let md = fs::symlink_metadata(&source)?;
        let mut header = tar::Header::new_gnu();
        header.set_mode(md.permissions().mode() & 0o777);
        header.set_mtime(
            md.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs()),
        );
        if md.is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_cksum();
            tar.append_data(&mut header, &relative, io::empty())?;
        } else if md.file_type().is_symlink() {
            let target = fs::read_link(&source)?;
            safe_link(&relative, &target, Path::new(""))?;
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            tar.append_link(&mut header, &relative, &target)?;
        } else {
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&source)?;
            if !file.metadata()?.is_file() {
                return Err(invalid());
            }
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(file.metadata()?.len());
            header.set_cksum();
            let meter = Meter {
                reader: file,
                cancel,
                report: progress,
                path: &source,
                done,
                total,
            };
            tar.append_data(&mut header, &relative, meter)?;
            done = done.saturating_add(size);
        }
    }
    Ok(())
}
fn collect(
    source: &Path,
    relative: &Path,
    entries: &mut Vec<(PathBuf, PathBuf, u64)>,
    cancel: &dyn Fn() -> bool,
) -> io::Result<()> {
    check(cancel)?;
    safe_path(relative)?;
    let md = fs::symlink_metadata(source)?;
    if !md.is_dir() && !md.is_file() && !md.file_type().is_symlink() {
        return Err(invalid());
    }
    entries.push((
        source.to_path_buf(),
        relative.to_path_buf(),
        if md.is_file() { md.len() } else { 0 },
    ));
    if md.is_dir() {
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            collect(
                &entry.path(),
                &relative.join(entry.file_name()),
                entries,
                cancel,
            )?;
        }
    }
    Ok(())
}

pub(super) fn safe_path(path: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => {
                // Backslashes, NUL and Windows drive prefixes (e.g. `C:`) must not acquire special meaning.
                // Plain Unix colons like `14:30:00.png` stay valid.
                let bytes = name.as_bytes();
                let win_drive = out.as_os_str().is_empty()
                    && bytes.len() >= 2
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':';
                if bytes.contains(&b'\\') || bytes.contains(&0) || win_drive {
                    return Err(invalid());
                }
                out.push(name);
            }
            Component::CurDir => {}
            _ => return Err(invalid()),
        }
    }
    Ok(out)
}
fn safe_link(path: &Path, target: &Path, boundary: &Path) -> io::Result<PathBuf> {
    let mut resolved = path.parent().unwrap_or(Path::new("")).to_path_buf();
    for part in target.components() {
        match part {
            Component::Normal(n) => {
                safe_path(Path::new(n))?;
                resolved.push(n);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
    }
    if !resolved.starts_with(boundary) {
        return Err(invalid());
    }
    Ok(resolved)
}

pub(super) struct Output<'a> {
    root: &'a Path,
    links: Vec<(PathBuf, PathBuf, bool)>,
    seen: HashSet<PathBuf>,
}
impl Output<'_> {
    pub(super) fn root(&self) -> &Path {
        self.root
    }
    pub(super) fn add(&mut self, path: &Path, dir: bool) -> io::Result<PathBuf> {
        let relative = safe_path(path)?;
        if relative.as_os_str().is_empty() {
            return if dir {
                Ok(self.root.to_path_buf())
            } else {
                Err(invalid())
            };
        }
        let full = self.root.join(&relative);
        if !self.seen.insert(relative) {
            return Err(invalid());
        }
        if dir {
            fs::create_dir_all(&full)?;
        } else if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(full)
    }
    /// A symbolic link, made by `finish_links` once every file is written.
    pub(super) fn link(&mut self, path: &Path, target: PathBuf) -> io::Result<()> {
        self.add(path, false)?;
        self.links.push((safe_path(path)?, target, false));
        Ok(())
    }
    pub(super) fn file(&self, path: &Path) -> io::Result<File> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }
    fn finish_links(&self, boundary: &Path) -> io::Result<()> {
        let link_paths: HashSet<&Path> = self.links.iter().map(|(p, _, _)| p.as_path()).collect();
        for (path, target, hard) in &self.links {
            if target.as_os_str().is_empty() || target.as_os_str().as_bytes().contains(&0) {
                return Err(invalid());
            }
            let resolved = if *hard {
                safe_path(target)?
            } else {
                safe_link(path, target, boundary)?
            };
            if !resolved.starts_with(boundary)
                || resolved.ancestors().any(|a| !a.as_os_str().is_empty() && link_paths.contains(a))
            {
                return Err(invalid());
            }
            let full = self.root.join(path);
            // No archive link may ever be an ancestor of a written entry.
            if self.seen.iter().any(|p| p != path && p.starts_with(path)) {
                return Err(invalid());
            }
            if *hard {
                if !fs::symlink_metadata(self.root.join(&resolved))?.is_file() {
                    return Err(invalid());
                }
                fs::hard_link(self.root.join(resolved), full)?;
            } else {
                std::os::unix::fs::symlink(target, full)?;
            }
        }
        Ok(())
    }
}

pub(super) fn entry_selected(relative: &Path, selected: Option<&[PathBuf]>) -> bool {
    let Some(list) = selected else { return true };
    list.iter().any(|wanted| relative == wanted || relative.starts_with(wanted))
}

fn extract(
    archive: &Path,
    dest_dir: &Path,
    selected: Option<&[PathBuf]>,
    password: Option<&SecretString>,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> io::Result<PathBuf> {
    if !can_extract(archive) {
        return Err(io::Error::other(tr!("This format can't be extracted", "Formato não suportado para extração")));
    }
    let stage = tempfile::Builder::new()
        .prefix(".quack-extract-")
        .tempdir_in(dest_dir)?;
    let root = stage.path().join("content");
    fs::create_dir(&root)?;
    let mut output = Output {
        root: &root,
        links: Vec::new(),
        seen: HashSet::new(),
    };
    let file = File::open(archive)?;
    let total = file.metadata()?.len();
    let meter = Meter {
        reader: file,
        cancel,
        report: progress,
        path: archive,
        done: 0,
        total,
    };
    match archive_kind(archive.file_name().ok_or_else(invalid)?) {
        Some(ArchiveKind::Zip) => {
            if password.is_some_and(|p| !p.is_empty()) {
                crate::archives_seven::extract(archive, &mut output, selected, password, cancel, meter.report)?;
            } else {
                unzip(archive, &mut output, selected, cancel, meter.report)?;
            }
        }
        Some(ArchiveKind::Tar(kind)) => {
            untar(decoder(kind, BufReader::new(meter))?, &mut output, selected, cancel)?
        }
        Some(ArchiveKind::Single) => {
            let name = archive.file_name().ok_or_else(invalid)?.as_bytes();
            let dot = name.iter().rposition(|&b| b == b'.').ok_or_else(invalid)?;
            let input = BufReader::new(meter);
            let kind = match name[dot + 1..].to_ascii_lowercase().as_slice() {
                b"gz" => Compression::Gzip,
                b"xz" => Compression::Xz,
                b"zst" => Compression::Zstd,
                b"bz2" => Compression::Bzip2,
                b"lz" => Compression::Lzip,
                b"lzma" => Compression::Lzma,
                _ => return Err(invalid()),
            };
            let mut reader = decoder(kind, input)?;
            // `notas.txt.gz` decodes to `notas.txt`, next to it.
            let stem = match &name[..dot] {
                b"" | b"." | b".." => OsStr::new(tr!("Archive", "Arquivo")),
                stem => OsStr::from_bytes(stem),
            };
            let full = root.join(stem);
            let mut copied = 0u64;
            let mut buf = [0u8; 64 * 1024];
            let mut dst = output.file(&full)?;
            loop {
                check(cancel)?;
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                copied = copied.saturating_add(n as u64);
                if copied > MAX_ARCHIVE_BYTES {
                    return Err(bomb_error());
                }
                dst.write_all(&buf[..n])?;
            }
            let mode = fs::metadata(archive)?.permissions().mode() & 0o777;
            fs::set_permissions(&full, fs::Permissions::from_mode(mode))?;
            check(cancel)?;
            return publish(&full, dest_dir, stem);
        }
        Some(ArchiveKind::SevenZip) if is_rar(archive)? => {
            crate::archives_seven::extract_rar(archive, &mut output, selected, password, cancel, meter.report)?
        }
        Some(ArchiveKind::SevenZip) => {
            crate::archives_seven::extract(archive, &mut output, selected, password, cancel, meter.report)?
        }
        _ => return Err(invalid()),
    }
    check(cancel)?;
    let children: Vec<_> = fs::read_dir(&root)?.collect::<io::Result<_>>()?;
    // Deferred links must count too; otherwise a top-level link would be left
    // in staging and silently discarded when the sole physical folder is moved.
    let single = children.len() == 1 && children[0].file_type()?.is_dir()
        && output.seen.iter().all(|p| p.starts_with(Path::new(&children[0].file_name())));
    let boundary = if single {
        PathBuf::from(children[0].file_name())
    } else {
        PathBuf::new()
    };
    output.finish_links(&boundary)?;
    let (from, name) = if single {
        (children[0].path(), children[0].file_name())
    } else {
        (root, folder_name(archive))
    };
    check(cancel)?;
    publish(&from, dest_dir, &name)
}
/// Maximum LZMA2 dictionary accepted in an `.xz` header before allocation.
const MAX_XZ_DICT_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum trailing bytes drained after a tar EOF to verify decompressor CRC.
const MAX_TAR_TRAILER_BYTES: u64 = 4 * 1024 * 1024;

/// Reads a multibyte integer from an XZ header slice.
fn read_xz_vli(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    for shift in (0..63).step_by(7) {
        let &b = buf.get(*pos)?;
        *pos += 1;
        val |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Some(val);
        }
    }
    None
}

/// Rejects `.xz` streams whose first block header declares a dictionary above
/// [`MAX_XZ_DICT_BYTES`] before `lzma-rust2` allocates it.
fn check_xz_dict(buf: &[u8]) -> io::Result<()> {
    // Stream header (12 bytes): magic (6) + flags (2) + CRC32 (4).
    if buf.len() < 14 || &buf[..6] != b"\xfd7zXZ\x00" {
        return Ok(());
    }
    let header_len_byte = buf[12];
    if header_len_byte == 0 {
        return Ok(());
    }
    let header_len = (usize::from(header_len_byte) + 1) * 4;
    if buf.len() < 12 + header_len {
        return Ok(());
    }
    let hdr = &buf[12..12 + header_len - 4];
    let mut pos = 1; // skip header_len_byte
    let &flags = match hdr.get(pos) {
        Some(f) => f,
        None => return Ok(()),
    };
    pos += 1;
    let filter_count = usize::from(flags & 0x03) + 1;
    if flags & 0x40 != 0 && read_xz_vli(hdr, &mut pos).is_none() {
        return Err(invalid());
    }
    if flags & 0x80 != 0 && read_xz_vli(hdr, &mut pos).is_none() {
        return Err(invalid());
    }
    for _ in 0..filter_count {
        let id = read_xz_vli(hdr, &mut pos).ok_or_else(invalid)?;
        let props_len = usize::try_from(read_xz_vli(hdr, &mut pos).ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let props = hdr.get(pos..pos.checked_add(props_len).ok_or_else(invalid)?).ok_or_else(invalid)?;
        pos += props_len;
        if id == 0x21 && props_len == 1 {
            let p = props[0] & 0x3f;
            let dict = if p > 40 {
                return Err(invalid());
            } else if p == 40 {
                u64::from(u32::MAX)
            } else {
                (2u64 | u64::from(p & 1)) << (p / 2 + 11)
            };
            if dict > MAX_XZ_DICT_BYTES {
                return Err(bomb_error());
            }
        }
    }
    Ok(())
}

/// The reader that undoes `kind`; the preview reads tars through it too.
pub fn decoder<'a>(kind: Compression, mut input: impl io::BufRead + 'a) -> io::Result<Box<dyn Read + 'a>> {
    Ok(match kind {
        Compression::None => Box::new(input),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(input)),
        Compression::Xz => {
            check_xz_dict(input.fill_buf()?)?;
            Box::new(lzma_rust2::XzReader::new(input, true))
        }
        Compression::Zstd => Box::new(zstd::Decoder::with_buffer(input)?),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(input)),
        Compression::Lzip => Box::new(lzma_rust2::LzipReader::new(input)),
        // The header names the dictionary: a forged one must not ask for 4 GiB.
        Compression::Lzma => Box::new(lzma_rust2::LzmaReader::new_mem_limit(input, 1536 * 1024, None)?),
    })
}
/// By content: many a `.cbr` is a zip, which 7z reads.
fn is_rar(path: &Path) -> io::Result<bool> {
    let mut magic = [0; 6];
    let n = File::open(path)?.read(&mut magic)?;
    Ok(n == magic.len() && &magic == b"Rar!\x1a\x07")
}
fn unzip(
    archive: &Path,
    output: &mut Output<'_>,
    selected: Option<&[PathBuf]>,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(BufReader::new(File::open(archive)?))?;
    if zip.len() > MAX_ARCHIVE_FILES {
        return Err(bomb_error());
    }
    let mut total = 0u64;
    for i in 0..zip.len() {
        check(cancel)?;
        let raw = zip.by_index_raw(i)?;
        if raw.encrypted() {
            return Err(io::Error::other(password_required()));
        }
        let rel = safe_path(Path::new(OsStr::from_bytes(raw.name_raw())))?;
        if !entry_selected(&rel, selected) {
            continue;
        }
        total = total.saturating_add(raw.size());
        if total > MAX_ARCHIVE_BYTES {
            return Err(bomb_error());
        }
    }
    let mut done = 0u64;
    let mut written = 0u64;
    for i in 0..zip.len() {
        check(cancel)?;
        let mut entry = zip.by_index(i).map_err(|e| {
            let msg = e.to_string();
            if msg.to_lowercase().contains("password") || msg.to_lowercase().contains("encrypted") {
                io::Error::other(password_required())
            } else {
                io::Error::from(e)
            }
        })?;
        let relative = safe_path(Path::new(OsStr::from_bytes(entry.name_raw())))?;
        if !entry_selected(&relative, selected) {
            continue;
        }
        let mode = entry.unix_mode().unwrap_or(0) & libc::S_IFMT;
        let full = output.add(&relative, entry.is_dir())?;
        if entry.is_dir() {
            continue;
        }
        if mode == libc::S_IFLNK {
            let mut bytes = Vec::new();
            (&mut entry).take(65537).read_to_end(&mut bytes)?;
            if bytes.len() > 65536 {
                return Err(invalid());
            }
            output
                .links
                .push((relative, PathBuf::from(OsStr::from_bytes(&bytes)), false));
        } else {
            if mode != 0 && mode != libc::S_IFREG {
                return Err(invalid());
            }
            let mut file = output.file(&full)?;
            let mut meter = Meter {
                reader: &mut entry,
                cancel,
                report: progress,
                path: &relative,
                done,
                total,
            };
            let remaining = MAX_ARCHIVE_BYTES.saturating_sub(written);
            written = written.saturating_add(copy_limited(&mut meter, &mut file, remaining, cancel)?);
            done = meter.done;
            let mode = entry.unix_mode().unwrap_or(0o644) & 0o777;
            if let Err(err) = fs::set_permissions(full, fs::Permissions::from_mode(mode)) {
                if !matches!(err.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported) {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}
fn untar(
    reader: impl Read,
    output: &mut Output<'_>,
    selected: Option<&[PathBuf]>,
    cancel: &dyn Fn() -> bool,
) -> io::Result<()> {
    let mut tar = tar::Archive::new(reader);
    let mut files = 0usize;
    let mut total = 0u64;
    for entry in tar.entries()? {
        check(cancel)?;
        files += 1;
        if files > MAX_ARCHIVE_FILES {
            return Err(bomb_error());
        }
        let mut entry = entry?;
        let relative = safe_path(&entry.path()?)?;
        if !entry_selected(&relative, selected) {
            continue;
        }
        let kind = entry.header().entry_type();
        let full = output.add(&relative, kind.is_dir())?;
        if kind.is_dir() {
            continue;
        }
        if kind.is_symlink() || kind.is_hard_link() {
            let target = entry.link_name()?.ok_or_else(invalid)?.into_owned();
            output.links.push((relative, target, kind.is_hard_link()));
        } else if kind.is_file() {
            total = total.saturating_add(entry.header().size()?);
            if total > MAX_ARCHIVE_BYTES {
                return Err(bomb_error());
            }
            let mut file = output.file(&full)?;
            copy(&mut entry, &mut file, cancel)?;
            if let Err(err) = fs::set_permissions(
                full,
                fs::Permissions::from_mode(entry.header().mode()? & 0o777),
            ) {
                if !matches!(err.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported) {
                    return Err(err);
                }
            }
        } else {
            return Err(invalid());
        }
    }
    // Drain decompressor trailers as well: CRC/truncation errors must roll back.
    // Cap trailer drain so trailing junk cannot spin indefinitely.
    copy_limited(&mut tar.into_inner(), &mut io::sink(), MAX_TAR_TRAILER_BYTES, cancel)?;
    Ok(())
}

#[cfg(test)]
mod wave1_tests {
    use super::*;

    #[test]
    fn xz_dict_limit_rejects_forged_4gib_header() {
        // Stream header (12 B) + block header: len=2 (12 B total), flags=0 (1 filter), id=0x21 (LZMA2), props_len=1, prop=40 (4 GiB), pad(3), crc(4).
        let mut buf = Vec::new();
        buf.extend_from_slice(b"\xfd7zXZ\x00\x00\x01\x69\x22\xde\x36");
        buf.extend_from_slice(&[0x02, 0x00, 0x21, 0x01, 40, 0, 0, 0, 0, 0, 0, 0]);
        assert!(check_xz_dict(&buf).is_err());
        // Valid 8 MiB dict (prop=22).
        buf[16] = 22;
        assert!(check_xz_dict(&buf).is_ok());
    }

    #[test]
    fn finish_links_rejects_empty_nul_and_symlink_chains() {
        let dir = tempfile::tempdir().unwrap();
        let mut out = Output { root: dir.path(), links: Vec::new(), seen: HashSet::new() };
        out.links.push((PathBuf::from("a"), PathBuf::new(), false));
        assert!(out.finish_links(Path::new("")).is_err());

        out.links.clear();
        out.links.push((PathBuf::from("a"), PathBuf::from(OsStr::from_bytes(b"foo\0bar")), false));
        assert!(out.finish_links(Path::new("")).is_err());

        out.links.clear();
        out.add(Path::new("b"), false).unwrap();
        out.add(Path::new("a"), false).unwrap();
        out.links.push((PathBuf::from("b"), PathBuf::from("real"), false));
        out.links.push((PathBuf::from("a"), PathBuf::from("b/sub"), false));
        assert!(out.finish_links(Path::new("")).is_err());
    }

    #[test]
    fn copy_limited_enforces_exact_budget() {
        let data = [b'x'; 100];
        let mut dst = Vec::new();
        assert!(copy_limited(&mut &data[..], &mut dst, 100, &|| false).is_ok());
        assert!(copy_limited(&mut &data[..], &mut Vec::new(), 99, &|| false).is_err());
    }
}
