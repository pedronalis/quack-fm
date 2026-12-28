//! 7z and unrar only decode to stdout. They never choose or open an output path.
use crate::archives::{bomb_error, check, entry_selected, invalid, Output, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_FILES, password_required, password_wrong};
use crate::ops::{ArchiveFormat, CompressOptions, SecretString};
use crate::OpProgress;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        // Only our own child, including all error and cancellation paths.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn password_flag(password: Option<&SecretString>, rar: bool) -> Option<OsString> {
    match password.filter(|p| !p.is_empty()) {
        // shortcut: 7-Zip 26.06 requires TTY for interactive stdin prompts in headless runs.
        Some(secret) => {
            let mut arg = OsString::from("-p");
            arg.push(secret.expose());
            Some(arg)
        }
        // `7z` treats `-p-` as the literal password "-"; empty `-p` disables prompting.
        // `unrar` uses `-p-` to disable prompting.
        None if rar => Some(OsString::from("-p-")),
        None => Some(OsString::from("-p")),
    }
}

fn command(archive: &Path, list: bool, password: Option<&SecretString>) -> Command {
    let mut command = Command::new("7z");
    command.args(if list {
        vec!["l", "-slt", "-ba", "-sccUTF-8"]
    } else {
        vec!["x", "-so", "-spd"]
    });
    if let Some(flag) = password_flag(password, false) {
        command.arg(flag);
    }
    command.arg("--").arg(archive);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn set_nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: fcntl F_GETFL/F_SETFL on an owned live pipe fd.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: `fd` is an owned live pipe descriptor; preserves existing flags and adds O_NONBLOCK.
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Drains a non-blocking stderr pipe without deadlocking, retaining up to `ERR_CAP` bytes.
fn drain_stderr(pipe: &mut Option<std::process::ChildStderr>, kept: &mut Vec<u8>) {
    const ERR_CAP: usize = 8192;
    let Some(ep) = pipe.as_mut() else { return };
    let mut scratch = [0u8; 4096];
    loop {
        match ep.read(&mut scratch) {
            Ok(0) => {
                *pipe = None;
                break;
            }
            Ok(n) => {
                if kept.len() < ERR_CAP {
                    let take = n.min(ERR_CAP - kept.len());
                    kept.extend_from_slice(&scratch[..take]);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                *pipe = None;
                break;
            }
        }
    }
}

fn stream(
    mut command: Command,
    password_given: bool,
    cancel: &dyn Fn() -> bool,
    mut consume: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    check(cancel)?;
    let rar = command.get_program() == "unrar";
    let mut process = Process(command.spawn().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            io::Error::other(if rar { tr!("Install unrar to open .rar files", "Instale o unrar para abrir .rar") } else { tr!("Install p7zip to open this archive", "Instale o p7zip para abrir este compactado") })
        } else {
            e
        }
    })?);
    let mut pipe = process.0.stdout.take().ok_or_else(invalid)?;
    let mut err_pipe = process.0.stderr.take();
    // A stalled decoder is still cancellable; non-blocking stderr prevents 64 KiB pipe deadlocks.
    set_nonblocking(pipe.as_raw_fd())?;
    if let Some(ep) = err_pipe.as_ref() {
        set_nonblocking(ep.as_raw_fd())?;
    }
    let mut buf = [0; 64 * 1024];
    let mut err_bytes = Vec::new();
    loop {
        check(cancel)?;
        drain_stderr(&mut err_pipe, &mut err_bytes);
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => consume(&buf[..n])?,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(e),
        }
    }
    loop {
        check(cancel)?;
        drain_stderr(&mut err_pipe, &mut err_bytes);
        if let Some(status) = process.0.try_wait()? {
            drain_stderr(&mut err_pipe, &mut err_bytes);
            if status.success() {
                return Ok(());
            }
            let lower = String::from_utf8_lossy(&err_bytes).to_lowercase();
            if lower.contains("wrong password") || lower.contains("encrypted") || lower.contains("headers error") {
                return Err(io::Error::other(if password_given { password_wrong() } else { password_required() }));
            }
            return Err(io::Error::other(if rar {
                tr!("Could not read the archive with unrar", "Não foi possível ler o compactado com unrar")
            } else {
                tr!("Could not read the archive with 7z", "Não foi possível ler o compactado com 7z")
            }));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn compress_7z(
    sources: &[PathBuf],
    dest: &Path,
    options: &CompressOptions,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(OpProgress),
) -> io::Result<PathBuf> {
    if sources.is_empty() {
        return Err(invalid());
    }
    let dir = dest.parent().ok_or_else(invalid)?;
    let ext = match options.format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::SevenZip => "7z",
        _ => return Err(invalid()),
    };
    let mut entries = Vec::new();
    for source in sources {
        check(cancel)?;
        let name = source.file_name().ok_or_else(invalid)?;
        let meta = std::fs::symlink_metadata(source)?;
        if !meta.file_type().is_file() && !meta.file_type().is_dir() && !meta.file_type().is_symlink() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, tr!("Unsupported file type", "Tipo de arquivo não suportado")));
        }
        entries.push((source, name.to_os_string()));
    }
    // Check that all sources share the same parent so archive paths stay relative without collisions;
    // when sources span multiple directories, stage them as symlinks in a temp directory outside dest.
    let first_parent = sources[0].parent().ok_or_else(invalid)?;
    let same_parent = sources.iter().all(|s| s.parent() == Some(first_parent));
    let mut names_seen = std::collections::HashSet::new();
    for (_, name) in &entries {
        if !names_seen.insert(name.clone()) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, tr!("The selection has items with the same name", "Itens com o mesmo nome na seleção")));
        }
    }
    let stage = tempfile::Builder::new().prefix(".quack-7zc-").tempdir_in(dir)?;
    let link_stage = if !same_parent {
        let ls = tempfile::Builder::new().prefix("quack-7z-in-").tempdir()?;
        for (source, name) in &entries {
            let abs = std::path::absolute(source)?;
            std::os::unix::fs::symlink(&abs, ls.path().join(name))?;
        }
        Some(ls)
    } else {
        None
    };
    let staged = stage.path().join(format!("result.{ext}"));
    let mut cmd = Command::new("7z");
    // -snl stores symlinks as links instead of following them outside the selection.
    cmd.args(["a", "-y", "-bb0", "-bd", "-spd", "-snl"]);
    cmd.arg(format!("-t{ext}"));
    cmd.arg(format!("-mx={}", options.level.min(9)));
    if let Some(secret) = options.password.as_ref().filter(|p| !p.is_empty()) {
        if options.format == ArchiveFormat::SevenZip {
            cmd.arg("-mhe=on");
        } else {
            cmd.arg("-mem=AES256");
        }
        if let Some(flag) = password_flag(Some(secret), false) {
            cmd.arg(flag);
        }
    }
    cmd.arg("--").arg(&staged);
    if let Some(ls) = &link_stage {
        cmd.current_dir(ls.path());
    } else {
        cmd.current_dir(first_parent);
    }
    for (_, name) in &entries {
        cmd.arg(name);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut process = Process(cmd.spawn().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            io::Error::other(tr!("Install p7zip to create this archive", "Instale o p7zip para criar este compactado"))
        } else {
            e
        }
    })?);
    let mut err_pipe = process.0.stderr.take();
    if let Some(ep) = err_pipe.as_ref() {
        set_nonblocking(ep.as_raw_fd())?;
    }
    let mut err_bytes = Vec::new();
    loop {
        check(cancel)?;
        drain_stderr(&mut err_pipe, &mut err_bytes);
        if let Some(status) = process.0.try_wait()? {
            drain_stderr(&mut err_pipe, &mut err_bytes);
            if !status.success() {
                return Err(io::Error::other(tr!("Could not create the archive with 7z", "Não foi possível criar o compactado com 7z")));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    progress(OpProgress {
        item: 0,
        items: 1,
        current: dest.to_path_buf(),
        bytes_done: 1,
        bytes_total: 1,
    });
    check(cancel)?;
    crate::archives::publish(&staged, dir, dest.file_name().ok_or_else(invalid)?)
}

#[derive(Default)]
struct Entry {
    path: PathBuf,
    size: u64,
    dir: bool,
    /// A symbolic link: 7z prints its target as its data, unrar in `target`.
    link: bool,
    target: Option<PathBuf>,
    /// Permission bits from `-rwxr-xr-x`; none for an archive made on Windows.
    mode: Option<u32>,
}
/// Listings print a mode the way `ls -l` does; set only once the file is written.
fn mode(attributes: &str) -> Option<u32> {
    let mode = attributes.split_whitespace().find(|t| t.len() == 10)?;
    mode.bytes().skip(1).try_fold(0, |bits, b| match b {
        b'-' | b'S' | b'T' => Some(bits << 1),
        b'r' | b'w' | b'x' | b's' | b't' => Some(bits << 1 | 1),
        _ => None,
    })
}
fn set_mode(path: &Path, mode: Option<u32>) -> io::Result<()> {
    let masked = mode.unwrap_or(0o644) & 0o777;
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(masked))
}
/// Room for ~150 thousand entries of `unrar lt -v`, the wordier listing.
const LISTING_MAX: usize = 64 * 1024 * 1024;
fn listing(text: &str) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut entry = Entry::default();
    let mut keys = std::collections::HashSet::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if !entry.path.as_os_str().is_empty() {
                if entry.link && entry.dir {
                    return Err(invalid());
                }
                entries.push(entry);
                entry = Entry::default();
            }
            keys.clear();
            continue;
        }
        let (key, value) = line.split_once(" = ").ok_or_else(invalid)?;
        if !keys.insert(key) {
            return Err(invalid());
        }
        match key {
            "Path" => {
                if value.is_empty() {
                    return Err(invalid());
                }
                entry.path = value.into();
            }
            "Size" => entry.size = value.parse().map_err(|_| invalid())?,
            "Folder" => entry.dir = value == "+",
            "Attributes" => {
                entry.link = value.split_whitespace().any(|v| v.starts_with('l'));
                entry.dir |= value.starts_with('D');
                entry.mode = mode(value);
            }
            "Symbolic Link" | "Hard Link" | "Reparse Point" => return Err(invalid()),
            _ => {}
        }
    }
    Ok(entries)
}
pub(super) fn extract(
    archive: &Path,
    output: &mut Output<'_>,
    selected: Option<&[PathBuf]>,
    password: Option<&SecretString>,
    cancel: &dyn Fn() -> bool,
    report: &mut dyn FnMut(OpProgress),
) -> io::Result<()> {
    let pw_given = password.is_some_and(|p| !p.is_empty());
    let mut bytes = Vec::new();
    stream(command(archive, true, password), pw_given, cancel, |chunk| {
        if bytes.len() + chunk.len() > LISTING_MAX {
            return Err(io::Error::other(tr!("The archive's file list is too large", "Lista do compactado grande demais")));
        }
        bytes.extend_from_slice(chunk);
        Ok(())
    })?;
    let all_entries = listing(std::str::from_utf8(&bytes).map_err(|_| invalid())?)?;
    if all_entries.len() > MAX_ARCHIVE_FILES {
        return Err(bomb_error());
    }
    let entries: Vec<Entry> = all_entries
        .into_iter()
        .filter(|e| entry_selected(&e.path, selected))
        .collect();
    let total = entries
        .iter()
        .filter(|e| !e.link)
        .fold(0u64, |sum, e| sum.saturating_add(e.size));
    if total > MAX_ARCHIVE_BYTES {
        return Err(bomb_error());
    }
    // Single-pass extraction for regular multi-file archives avoids O(N^2) solid decoding.
    if selected.is_none()
        && entries.len() > 8
        && !entries.iter().any(|e| e.link)
        && extract_seven_single_pass(archive, &entries, password, output, cancel, report, total)?
    {
        return Ok(());
    }
    let mut done = 0;
    for entry in entries {
        check(cancel)?;
        if entry.link {
            let mut target = Vec::new();
            let mut cmd = command(archive, false, password);
            cmd.arg(&entry.path);
            stream(cmd, pw_given, cancel, |chunk| {
                if target.len() + chunk.len() > 65536 {
                    return Err(invalid());
                }
                target.extend_from_slice(chunk);
                Ok(())
            })?;
            if target.len() as u64 != entry.size {
                return Err(invalid());
            }
            output.link(&entry.path, OsString::from_vec(target).into())?;
            continue;
        }
        let path = output.add(&entry.path, entry.dir)?;
        if entry.dir {
            continue;
        }
        let mut file: File = output.file(&path)?;
        let mut decoded = 0u64;
        let mut cmd = command(archive, false, password);
        cmd.arg(&entry.path);
        stream(cmd, pw_given, cancel, |chunk| {
            decoded = decoded.saturating_add(chunk.len() as u64);
            if decoded > entry.size {
                return Err(invalid());
            }
            file.write_all(chunk)?;
            done += chunk.len() as u64;
            report(OpProgress {
                item: 0,
                items: 1,
                current: entry.path.clone(),
                bytes_done: done,
                bytes_total: total,
            });
            Ok(())
        })?;
        if decoded != entry.size {
            return Err(invalid());
        }
        set_mode(&path, entry.mode)?;
    }
    Ok(())
}

/// Extracts a link-free `.7z` into a private staging dir in one pass, then
/// validates every entry is a regular file or directory before moving into `output`.
fn extract_seven_single_pass(
    archive: &Path,
    entries: &[Entry],
    password: Option<&SecretString>,
    output: &mut Output<'_>,
    cancel: &dyn Fn() -> bool,
    report: &mut dyn FnMut(OpProgress),
    total: u64,
) -> io::Result<bool> {
    let pw_given = password.is_some_and(|p| !p.is_empty());
    // Validate every path BEFORE invoking `7z x` so unsafe paths never reach disk.
    for entry in entries {
        crate::archives::safe_path(&entry.path)?;
    }
    let stage = match output.root().parent() {
        Some(parent) => tempfile::Builder::new().prefix(".quack-7z-").tempdir_in(parent)?,
        None => tempfile::Builder::new().prefix(".quack-7z-").tempdir()?,
    };
    let mut out_arg = OsString::from("-o");
    out_arg.push(stage.path().as_os_str());
    let mut cmd = Command::new("7z");
    cmd.args(["x", "-y", "-spd", "-bb0", "-bd"]);
    if let Some(flag) = password_flag(password, false) {
        cmd.arg(flag);
    }
    cmd.arg(out_arg)
        .arg("--")
        .arg(archive)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut process = Process(cmd.spawn()?);
    let mut err_pipe = process.0.stderr.take();
    if let Some(ep) = err_pipe.as_ref() {
        set_nonblocking(ep.as_raw_fd())?;
    }
    let mut err_bytes = Vec::new();
    loop {
        check(cancel)?;
        drain_stderr(&mut err_pipe, &mut err_bytes);
        if let Some(status) = process.0.try_wait()? {
            drain_stderr(&mut err_pipe, &mut err_bytes);
            if !status.success() {
                let lower = String::from_utf8_lossy(&err_bytes).to_lowercase();
                if lower.contains("wrong password") || lower.contains("encrypted") || lower.contains("headers error") {
                    return Err(io::Error::other(if pw_given { password_wrong() } else { password_required() }));
                }
                return Err(io::Error::other(tr!("Could not read the archive with 7z", "Não foi possível ler o compactado com 7z")));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut done = 0u64;
    for entry in entries {
        check(cancel)?;
        let rel = crate::archives::safe_path(&entry.path)?;
        let staged = stage.path().join(&rel);
        let meta = std::fs::symlink_metadata(&staged)?;
        if meta.file_type().is_symlink() {
            return Err(invalid());
        }
        let target = output.add(&entry.path, entry.dir)?;
        if entry.dir {
            if !meta.file_type().is_dir() {
                return Err(invalid());
            }
            continue;
        }
        if !meta.file_type().is_file() || std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
            return Err(invalid());
        }
        done = done.saturating_add(meta.len());
        if done > MAX_ARCHIVE_BYTES {
            return Err(bomb_error());
        }
        if crate::fsutil::rename_noreplace(&staged, &target).is_err() {
            let mut src = File::open(&staged)?;
            let mut dst = output.file(&target)?;
            io::copy(&mut src, &mut dst)?;
        }
        set_mode(&target, entry.mode)?;
        report(OpProgress {
            item: 0,
            items: 1,
            current: entry.path.clone(),
            bytes_done: done,
            bytes_total: total,
        });
    }
    Ok(true)
}

// Fedora's 7z has no RAR decoder; unrar does the same job through the same stream.
fn unrar(archive: &Path, list: bool, password: Option<&SecretString>) -> Command {
    let mut command = Command::new("unrar");
    // -c- keeps archive comments out of the listing, -inul messages out of the data.
    command.args(if list { ["lt", "-v", "-c-"] } else { ["p", "-inul", "-c-"] });
    if let Some(flag) = password_flag(password, true) {
        command.arg(flag);
    }
    command
        .arg("--")
        .arg(archive)
        // Names come from the listing, and the C locale prints them as "?".
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}
fn password() -> io::Error {
    io::Error::other(password_required())
}
/// `unrar lt -v`: indented `Key: value` lines from each `Name`, every part
/// after an `Archive:` line. A file split across parts is listed in each.
fn rar_listing(text: &str, pw_given: bool) -> io::Result<Vec<Entry>> {
    let mut entries: Vec<(usize, Entry, Option<&str>)> = Vec::new();
    let mut keys = std::collections::HashSet::new();
    let mut volume = 0;
    for line in text.lines() {
        let Some((key, value)) = line.trim_start().split_once(": ") else { continue };
        if matches!(key, "Archive" | "Name") {
            keys.clear();
        }
        if !keys.insert(key) {
            return Err(invalid());
        }
        match key {
            "Archive" => volume += 1,
            "Name" => {
                if value.is_empty() {
                    return Err(invalid());
                }
                entries.push((volume, Entry { path: value.into(), ..Entry::default() }, None));
            }
            "Type" | "Size" | "Flags" | "Target" | "Attributes" => {
                let (_, entry, kind) = entries.last_mut().ok_or_else(invalid)?;
                match key {
                    "Type" => *kind = Some(value.trim()),
                    "Target" => entry.target = Some(value.into()),
                    "Attributes" => entry.mode = mode(value),
                    "Size" => entry.size = value.trim().parse().map_err(|_| invalid())?,
                    _ if value.contains("encrypted") && !pw_given => return Err(password()),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    entries.dedup_by(|next, kept| next.1.path == kept.1.path && next.0 != kept.0);
    entries
        .into_iter()
        .map(|(_, mut entry, kind)| {
            match (kind, entry.target.is_some()) {
                (Some("File"), false) => {}
                (Some("Directory"), false) => entry.dir = true,
                // Made last and only inside the folder, like zip's and tar's.
                // Its size is the target's length: a cut `Target` line is refused.
                (Some("Unix symbolic link"), true) => {
                    let target = entry.target.as_ref().ok_or_else(invalid)?;
                    if target.as_os_str().len() as u64 != entry.size {
                        return Err(invalid());
                    }
                    entry.link = true;
                }
                // Hard links, file copies, Windows links and junctions stay refused.
                _ => return Err(invalid()),
            }
            Ok(entry)
        })
        .collect()
}
fn rar_list(archive: &Path, password: Option<&SecretString>, cancel: &dyn Fn() -> bool) -> io::Result<Vec<u8>> {
    let pw_given = password.is_some_and(|p| !p.is_empty());
    let mut bytes = Vec::new();
    let listed = stream(unrar(archive, true, password), pw_given, cancel, |chunk| {
        if bytes.len() + chunk.len() > LISTING_MAX {
            return Err(io::Error::other(tr!("The archive's file list is too large", "Lista do compactado grande demais")));
        }
        bytes.extend_from_slice(chunk);
        Ok(())
    });
    if let Err(e) = listed {
        // Encrypted names fail the listing itself; only its header says why.
        let locked = e.kind() != io::ErrorKind::Interrupted
            && bytes.windows(17).any(|w| w == b"encrypted headers");
        return Err(if locked {
            io::Error::other(if pw_given { password_wrong() } else { password_required() })
        } else {
            e
        });
    }
    Ok(bytes)
}
pub(super) fn extract_rar(
    archive: &Path,
    output: &mut Output<'_>,
    selected: Option<&[PathBuf]>,
    password: Option<&SecretString>,
    cancel: &dyn Fn() -> bool,
    report: &mut dyn FnMut(OpProgress),
) -> io::Result<()> {
    let pw_given = password.is_some_and(|p| !p.is_empty());
    let mut archive = archive.to_path_buf();
    let mut bytes = rar_list(&archive, password, cancel)?;
    // `unrar p` prints a set from its first part, whichever part it is given,
    // so the listing starts there too. A lone `X.part2.rar` is no volume.
    let volume = bytes
        .split(|&b| b == b'\n')
        .find(|line| line.starts_with(b"Details: "))
        .is_some_and(|line| line.windows(6).any(|w| w == b"volume"));
    if let Some(first) = crate::archives::first_part(&archive).filter(|f| volume && *f != archive && f.is_file()) {
        bytes = rar_list(&first, password, cancel)?;
        archive = first;
    }
    let entries = rar_listing(std::str::from_utf8(&bytes).map_err(|_| invalid())?, pw_given)?;
    if entries.len() > MAX_ARCHIVE_FILES {
        return Err(bomb_error());
    }
    // A link prints nothing: its size is its target's length.
    let total = entries.iter().filter(|e| !e.link && entry_selected(&e.path, selected)).fold(0u64, |sum, e| sum.saturating_add(e.size));
    if total > MAX_ARCHIVE_BYTES {
        return Err(bomb_error());
    }
    let mut files = Vec::new();
    let mut modes = Vec::new();
    for entry in entries {
        check(cancel)?;
        if entry.link {
            if entry_selected(&entry.path, selected) {
                output.link(&entry.path, entry.target.ok_or_else(invalid)?)?;
            }
            continue;
        }
        let wanted = entry_selected(&entry.path, selected);
        if entry.dir {
            if wanted {
                output.add(&entry.path, true)?;
            }
            continue;
        }
        let path = if wanted {
            let p = output.add(&entry.path, false)?;
            modes.push((p.clone(), entry.mode));
            Some(p)
        } else {
            None
        };
        files.push((path, entry.path, entry.size));
    }
    // One run prints every file in listing order, so a solid archive is
    // decoded once rather than once per file; the sizes cut it apart.
    let mut files = files.into_iter();
    let mut current: Option<(Option<File>, PathBuf, u64)> = None;
    let mut done = 0u64;
    stream(unrar(&archive, false, password), pw_given, cancel, |mut chunk| {
        while !chunk.is_empty() {
            match &mut current {
                Some((file, name, left)) if *left > 0 => {
                    let n = (*left).min(chunk.len() as u64) as usize;
                    if let Some(f) = file.as_mut() {
                        f.write_all(&chunk[..n])?;
                    }
                    *left -= n as u64;
                    chunk = &chunk[n..];
                    done += n as u64;
                    if file.is_some() {
                        report(OpProgress {
                            item: 0,
                            items: 1,
                            current: name.clone(),
                            bytes_done: done,
                            bytes_total: total,
                        });
                    }
                }
                _ => {
                    let (path, name, size) = files.next().ok_or_else(invalid)?;
                    let opened = path.as_deref().map(|p| output.file(p)).transpose()?;
                    current = Some((opened, name, size));
                }
            }
        }
        Ok(())
    })?;
    if current.is_some_and(|(_, _, left)| left > 0) {
        return Err(invalid());
    }
    for (path, _, size) in files {
        if size > 0 {
            return Err(invalid());
        }
        if let Some(p) = path.as_deref() {
            output.file(p)?;
        }
    }
    for (path, mode) in modes {
        set_mode(&path, mode)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    #[test]
    fn rar_listing_merges_split_files_and_refuses_links_and_passwords() {
        let head = "\nUNRAR 7.23 freeware      Copyright (c) 1993-2026 Alexander Roshal\n\n";
        let parts = format!(
            "{head}Archive: x.part1.rar\nDetails: RAR 5, volume\n\n        Name: pasta\n        Type: Directory\n\n        Name: pasta/a.bin\n        Type: File\n        Size: 9\n  Attributes: -rwxr-xr-x\n\nArchive: x.part2.rar\nDetails: RAR 5, volume 2\n\n        Name: pasta/a.bin\n        Type: File\n        Size: 9\n\n        Name: vazio\n        Type: File\n        Size: 0\n"
        );
        let entries = rar_listing(&parts, false).unwrap();
        let got: Vec<_> = entries.iter().map(|e| (e.path.to_str().unwrap(), e.size, e.dir)).collect();
        assert_eq!(got, [("pasta", 0, true), ("pasta/a.bin", 9, false), ("vazio", 0, false)]);
        assert_eq!(entries.iter().map(|e| e.mode).collect::<Vec<_>>(), [None, Some(0o755), None]);
        let link = format!("{head}        Name: l\n        Type: Unix symbolic link\n      Target: a b\n        Size: 3\n");
        let entries = rar_listing(&link, false).unwrap();
        assert!(entries[0].link && entries[0].target.as_deref() == Some(Path::new("a b")));
        for refused in [
            "        Name: l\n        Type: Unix symbolic link\n        Size: 1\n",
            "        Name: l\n        Type: Unix symbolic link\n      Target: a b\n        Size: 2\n",
            "        Name: l\n        Type: File\n      Target: a\n        Size: 1\n",
            "        Name: l\n        Type: Hard link\n      Target: a\n        Size: 1\n",
            "        Name: l\n        Type: Windows junction\n      Target: a\n        Size: 1\n",
        ] {
            assert_eq!(rar_listing(&format!("{head}{refused}"), false).err().unwrap().to_string(), invalid().to_string());
        }
        let locked = format!("{head}        Name: a\n        Type: File\n        Size: 1\n       Flags: encrypted \n");
        assert_eq!(rar_listing(&locked, false).err().unwrap().to_string(), "Password-protected archive");
        let unlocked = rar_listing(&locked, true).unwrap();
        assert_eq!(unlocked.len(), 1);
        assert_eq!(unlocked[0].path, Path::new("a"));
        // A name carrying a newline cannot forge a second type for its entry.
        let forged = format!("{head}        Name: a\n        Type: Directory\n        Type: File\n        Size: 1\n");
        assert!(rar_listing(&forged, false).is_err());
    }
    #[test]
    fn a_listed_mode_keeps_only_its_permission_bits() {
        assert_eq!(mode("A -rwxr-xr-x"), Some(0o755));
        assert_eq!(mode("-rw-r-----"), Some(0o640));
        assert_eq!(mode("-rwsr-xr-T"), Some(0o754));
        assert_eq!(mode("A"), None);
        assert_eq!(mode("..A...."), None);
        assert_eq!(mode("..........") , None);
    }
    #[test]
    fn a_part_names_its_first_part_and_its_set() {
        use crate::archives::first_part;
        assert_eq!(first_part(Path::new("/d/x.part02.rar")), Some(PathBuf::from("/d/x.part01.rar")));
        assert_eq!(first_part(Path::new("/d/Série.Part3.RAR")), Some(PathBuf::from("/d/Série.Part1.RAR")));
        assert_eq!(first_part(Path::new("/d/x.rar")), None);
        assert_eq!(first_part(Path::new("/d/x.parte.rar")), None);
    }
    #[test]
    fn missing_decoder_has_the_install_message() {
        let cmd = Command::new("/quack-test-nonexistent-7z");
        let err = stream(cmd, false, &|| false, |_| Ok(())).unwrap_err();
        assert_eq!(err.to_string(), "Install p7zip to open this archive");
    }
    #[test]
    fn cancelling_a_stalled_decoder_kills_and_reaps_our_child() {
        let fx = tempfile::tempdir().unwrap();
        let pid_file = fx.path().join("pid");
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "echo $$ > \"$1\"; printf ready; exec sleep 30",
            "quack-test",
        ])
        .arg(&pid_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        let cancel = std::cell::Cell::new(false);
        let start = std::time::Instant::now();
        let err = stream(cmd, false, &|| cancel.get(), |_| {
            cancel.set(true);
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(start.elapsed() < Duration::from_secs(3));
        let pid = std::fs::read_to_string(pid_file).unwrap();
        assert!(!Path::new("/proc").join(pid.trim()).exists());
    }
    #[test]
    fn ambiguous_listings_and_external_links_are_refused() {
        for text in [
            "Path = ../outside\nSize = 1\nPath = hidden\n",
            "Path = a\ninvalid line\n",
            "Path = a\nSymbolic Link = /tmp\n",
            "Path = a\nAttributes = D lrwxrwxrwx\n",
        ] {
            assert!(listing(text).is_err(), "{text}");
        }
        assert!(listing("Path = a\nSize = 1\nAttributes = A lrwxrwxrwx\n").unwrap()[0].link);
    }

    #[test]
    fn password_flag_matches_7z_and_unrar_contracts() {
        assert_eq!(password_flag(None, false).as_deref(), Some(OsStr::new("-p")));
        assert_eq!(password_flag(Some(&SecretString::new("")), false).as_deref(), Some(OsStr::new("-p")));
        assert_eq!(password_flag(None, true).as_deref(), Some(OsStr::new("-p-")));
        assert_eq!(password_flag(Some(&SecretString::new("abc")), false).as_deref(), Some(OsStr::new("-pabc")));
        assert_eq!(password_flag(Some(&SecretString::new("abc")), true).as_deref(), Some(OsStr::new("-pabc")));
    }

    #[test]
    fn stream_drains_large_stderr_without_deadlocking() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "head -c 200000 /dev/zero | tr '\\0' 'e' >&2; echo ok"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut out = Vec::new();
        let start = std::time::Instant::now();
        stream(cmd, false, &|| false, |chunk| {
            out.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(out, b"ok\n");
    }
}
