//! Clipboard bridging: publish file URIs so other apps can paste, and read them back.

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use qk_core::{build_gnome_copied_files, build_uri_list, parse_gnome_copied_files, parse_uri_list};

use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
use wl_clipboard_rs::paste::{ClipboardType, MimeType as PasteMimeType, Seat, get_contents};

/// Publishes the paths as `text/uri-list` plus the GNOME flavour that carries the
/// cut/copy action, and as plain text (one path a line) like the GNOME file
/// manager: egui only turns Ctrl+V into a paste when some text is on offer.
/// Needs the Wayland session, so call it from a worker thread.
pub fn copy_paths(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    if paths.is_empty() {
        return Err(tr!("nothing to copy", "nada para copiar").to_string());
    }
    // The text one as `Text`: wl-clipboard-rs then offers it in every text name.
    let sources: Vec<MimeSource> = path_items(paths, cut)
        .into_iter()
        .map(|(mime, bytes)| MimeSource {
            source: Source::Bytes(bytes.into_boxed_slice()),
            mime_type: if TEXT_MIMES.contains(&mime.as_str()) { MimeType::Text } else { MimeType::Specific(mime) },
        })
        .collect();

    Options::new()
        .copy_multi(sources)
        .or_else(|err| {
            if is_x11_only() {
                let text = paths.iter().map(|p| p.as_os_str().as_bytes()).collect::<Vec<_>>().join(&b'\n');
                write_x11_clipboard(&text)
            } else {
                Err(trf!("could not copy to the clipboard: {err}", "não foi possível copiar para a área de transferência: {err}"))
            }
        })
}

fn is_x11_only() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some()
}

fn write_x11_clipboard(bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    for (bin, args) in [
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
    ] {
        if let Ok(mut child) = Command::new(bin).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(bytes);
            }
            if wait_child_bounded(&mut child, READ_WAIT).is_some_and(|s| s.success()) {
                return Ok(());
            }
        }
    }
    Err(tr!("could not copy (install xclip or xsel on X11)", "não foi possível copiar (instale xclip ou xsel no X11)").to_string())
}

fn read_x11_clipboard() -> Option<Vec<u8>> {
    use std::process::{Command, Stdio};
    for (bin, args) in [
        ("xclip", &["-selection", "clipboard", "-o"][..]),
        ("xsel", &["--clipboard", "--output"][..]),
    ] {
        if let Ok(mut child) = Command::new(bin).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
            let stdout = child.stdout.take()?;
            let bytes = read_pipe(&stdout).ok();
            let status = wait_child_bounded(&mut child, READ_WAIT);
            if status.is_some_and(|s| s.success()) {
                if let Some(bytes) = bytes {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

fn wait_child_bounded(child: &mut std::process::Child, limit: std::time::Duration) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
}

/// The files as the clipboard offers them: GNOME's flavour (with cut or
/// copy), a URI list, and plain text last (one path a line).
pub fn path_items(paths: &[PathBuf], cut: bool) -> Vec<(String, Vec<u8>)> {
    // The bytes as they are: a name that is not UTF-8 still pastes as itself.
    let text = paths.iter().map(|p| p.as_os_str().as_bytes()).collect::<Vec<_>>().join(&b'\n');
    let mut items = vec![
        ("x-special/gnome-copied-files".into(), build_gnome_copied_files(paths, cut).into_bytes()),
        ("text/uri-list".into(), build_uri_list(paths).into_bytes()),
        ("text/plain;charset=utf-8".into(), text),
    ];
    if cut {
        items.push((CUT_MARK.into(), b"1".to_vec()));
    }
    items
}

/// Offered with every cut, and by nobody else: the clipboard still holds
/// this app's cut as long as its selection has it.
pub const CUT_MARK: &str = "application/x-quack-cut";

/// A text as the clipboard offers it, in the names other programs ask for.
pub fn text_items(text: &str) -> Vec<(String, Vec<u8>)> {
    TEXT_MIMES
        .iter()
        .map(|mime| (mime.to_string(), text.as_bytes().to_vec()))
        .collect()
}

/// The MIME types a text paste asks for, best first.
pub const TEXT_MIMES: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];
/// The MIME types a file paste asks for, best first.
pub const PATH_MIMES: [&str; 2] = ["x-special/gnome-copied-files", "text/uri-list"];

/// A clipboard read is under way: the reads after it give up at once
/// instead of piling up threads. Every read ends by [`READ_WAIT`].
pub static READING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How long a read waits for the program that owns the clipboard.
pub const READ_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Reads `pipe` to its end (up to 16 MiB), giving up at `READ_WAIT`: a
/// frozen owner keeps its end open and would block forever.
pub fn read_pipe(pipe: &impl std::os::fd::AsFd) -> std::io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    let deadline = std::time::Instant::now() + READ_WAIT;
    let fd = pipe.as_fd().as_raw_fd();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 << 10];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd for the fd `pipe` keeps open.
        let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis().max(1) as libc::c_int) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if ready == 0 {
            // poll rounds the wait down to whole milliseconds.
            if std::time::Instant::now() < deadline {
                continue;
            }
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        // SAFETY: `chunk` is writable for its whole length.
        let read = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        match read {
            0 => return Ok(bytes),
            n if n > 0 => {
                bytes.extend_from_slice(&chunk[..n as usize]);
                if bytes.len() > 16 << 20 {
                    return Err(std::io::Error::other(tr!("the clipboard is too large", "área de transferência grande demais")));
                }
            }
            _ => {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::Interrupted && err.kind() != std::io::ErrorKind::WouldBlock {
                    return Err(err);
                }
            }
        }
    }
}

/// Whether the compositor lets a program read and set the clipboard without
/// focus (data-control: Hyprland, sway). GNOME does not.
pub fn has_data_control() -> bool {
    use wl_clipboard_rs::utils::{PrimarySelectionCheckError, is_primary_selection_supported};
    !matches!(
        is_primary_selection_supported(),
        Err(PrimarySelectionCheckError::MissingProtocol
            | PrimarySelectionCheckError::SocketOpenError(_)
            | PrimarySelectionCheckError::WaylandConnection(_))
    )
}

/// Puts a text field's copy on the clipboard. Needs the Wayland session.
pub fn copy_text(text: String) -> Result<(), String> {
    Options::new()
        .copy(Source::Bytes(text.clone().into_bytes().into_boxed_slice()), MimeType::Text)
        .or_else(|err| {
            if is_x11_only() {
                write_x11_clipboard(text.as_bytes())
            } else {
                Err(trf!("could not copy to the clipboard: {err}", "não foi possível copiar para a área de transferência: {err}"))
            }
        })
}

/// The clipboard's text for a text field's paste (up to 16 MiB): `Ok(None)`
/// when it holds something else, `Err` when this session has no Wayland
/// clipboard (the X11 harness).
pub fn read_text() -> Result<Option<String>, String> {
    use wl_clipboard_rs::paste::Error;
    let reader = match get_contents(ClipboardType::Regular, Seat::Unspecified, PasteMimeType::Text) {
        Ok((reader, _)) => reader,
        Err(Error::NoSeats | Error::ClipboardEmpty | Error::NoMimeType) => {
            if is_x11_only() {
                return Ok(read_x11_clipboard().map(|b| String::from_utf8_lossy(&b).into_owned()));
            }
            return Ok(None);
        }
        Err(err) => {
            if is_x11_only() {
                if let Some(bytes) = read_x11_clipboard() {
                    return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
                }
            }
            return Err(err.to_string());
        }
    };
    let bytes = read_pipe(&reader).map_err(|err| err.to_string())?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Reads file paths from the clipboard. Returns `(paths, cut)`.
pub fn read_paths() -> Result<(Vec<PathBuf>, bool), String> {
    let reader = match get_contents(
        ClipboardType::Regular,
        Seat::Unspecified,
        PasteMimeType::Specific("x-special/gnome-copied-files"),
    ) {
        Ok((reader, _)) => reader,
        Err(_) => get_contents(
            ClipboardType::Regular,
            Seat::Unspecified,
            PasteMimeType::Specific("text/uri-list"),
        )
        .map(|(reader, _)| reader)
        .map_err(|_| tr!("the clipboard has no files", "a área de transferência não tem arquivos").to_string())?,
    };

    let payload = read_pipe(&reader).map_err(|err| trf!("could not read the clipboard: {err}", "falha ao ler a área de transferência: {err}"))?;
    parse_paths(&String::from_utf8_lossy(&payload))
}

/// The files in a GNOME or URI-list payload. Returns `(paths, cut)`.
pub fn parse_paths(payload: &str) -> Result<(Vec<PathBuf>, bool), String> {
    if payload.starts_with("copy") || payload.starts_with("cut") {
        let (paths, cut) = parse_gnome_copied_files(payload);
        if !paths.is_empty() {
            return Ok((paths, cut));
        }
    }

    let paths = parse_uri_list(payload);
    if paths.is_empty() {
        return Err(tr!("the clipboard has no files", "a área de transferência não tem arquivos").to_string());
    }
    Ok((paths, false))
}

#[cfg(test)]
mod pipe_tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    #[test]
    fn a_pipe_is_read_to_its_end_and_a_frozen_owner_is_given_up() {
        let (read, mut write) = UnixStream::pair().unwrap();
        write.write_all(b"abc").unwrap();
        drop(write);
        assert_eq!(super::read_pipe(&read).unwrap(), b"abc");

        let (read, mut write) = UnixStream::pair().unwrap();
        write.write_all(b"abc").unwrap();
        let start = std::time::Instant::now();
        let err = super::read_pipe(&read).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(start.elapsed() >= super::READ_WAIT && start.elapsed() < super::READ_WAIT * 2);
        drop(write);
    }
}
