//! Outgoing drag payloads and the pure handoff boundary.
use std::path::PathBuf;

/// What an offer is remembered for: a drop or the clipboard.
pub(super) fn kept(mime: &str) -> bool {
    MIME_TYPES.contains(&mime) || crate::clipboard::PATH_MIMES.contains(&mime) || crate::clipboard::TEXT_MIMES.contains(&mime)
}

pub(super) const MIME_TYPES: [&str; 3] = [
    "text/uri-list",
    "x-special/gnome-copied-files",
    "text/plain;charset=utf-8",
];

pub(super) fn payload(paths: &[PathBuf], mime: &str) -> Option<Vec<u8>> {
    use qk_core::paths::{build_gnome_copied_files, build_uri_list, path_to_uri};
    Some(match mime {
        "text/uri-list" => build_uri_list(paths).into_bytes(),
        "x-special/gnome-copied-files" => build_gnome_copied_files(paths, false).into_bytes(),
        "text/plain;charset=utf-8" => paths
            .iter()
            .map(|p| {
                p.to_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| path_to_uri(p))
            })
            .collect::<Vec<_>>()
            .join("\n")
            .into_bytes(),
        _ => return None,
    })
}

pub(crate) fn outside(rect: egui::Rect, pos: Option<egui::Pos2>, held: bool) -> bool {
    held && pos.is_some_and(|p| p.is_finite() && !rect.expand(4.0).contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn outgoing_uri_payload_preserves_bytes_crlf_and_copy_semantics() {
        let paths = vec![
            PathBuf::from("/tmp/ação com espaço.txt"),
            PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/raw-\xff.txt".to_vec())),
        ];
        assert_eq!(
            payload(&paths, MIME_TYPES[0]).unwrap(),
            b"file:///tmp/a%C3%A7%C3%A3o%20com%20espa%C3%A7o.txt\r\nfile:///tmp/raw-%FF.txt\r\n"
        );
        assert_eq!(
            payload(&paths, MIME_TYPES[1]).unwrap(),
            b"copy\nfile:///tmp/a%C3%A7%C3%A3o%20com%20espa%C3%A7o.txt\nfile:///tmp/raw-%FF.txt\n"
        );
        assert_eq!(
            payload(&paths, MIME_TYPES[2]).unwrap(),
            [
                paths[0].as_os_str().as_encoded_bytes(),
                b"\nfile:///tmp/raw-%FF.txt"
            ]
            .concat()
        );
        assert!(payload(&paths, "application/unknown").is_none());
    }

    #[test]
    fn handoff_requires_held_pointer_more_than_four_points_outside() {
        let r = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(720.0, 500.0));
        for p in [
            egui::pos2(-4.1, 200.0),
            egui::pos2(724.1, 200.0),
            egui::pos2(10.0, -4.1),
            egui::pos2(10.0, 504.1),
        ] {
            assert!(outside(r, Some(p), true));
            assert!(!outside(r, Some(p), false));
        }
        assert!(!outside(r, Some(egui::pos2(724.0, 200.0)), true));
        assert!(!outside(r, Some(egui::pos2(10.0, 200.0)), true));
        assert!(!outside(r, None, true));
    }
}

/// Empty rgba means: render the first item's embedded type icon on qk-wl.
/// Dimensions are physical pixels; hotspot is in surface-local logical pixels.
pub struct DragIcon {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
    pub hotspot: (i32, i32),
}

pub(super) fn render_icon(
    paths: &[PathBuf],
    icon: &mut DragIcon,
    palette: &qk_ui::theme::Palette,
) -> Option<()> {
    if !(1..=512).contains(&icon.w) || icon.w != icon.h {
        return None;
    }
    if !icon.rgba.is_empty() {
        return (icon.rgba.len() == (icon.w * icon.h * 4) as usize).then_some(());
    }
    let first = paths.first()?;
    let kind = if first.is_dir() {
        qk_core::EntryKind::Dir
    } else {
        qk_core::EntryKind::File
    };
    let entry = qk_core::Entry::new(first.file_name()?.to_os_string(), first.clone(), kind);
    let color = |c: egui::Color32| format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b());
    let background = color(palette.floating);
    let border = color(palette.separator_strong);
    let badge = color(palette.primary_fill);
    let badge_text = color(palette.primary_text);
    let asset = String::from_utf8_lossy(qk_ui::art::svg_for(&entry))
        .replacen(
            "<svg ",
            "<svg x=\"8\" y=\"8\" width=\"48\" height=\"48\" ",
            1,
        );
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"64\" height=\"64\" viewBox=\"0 0 64 64\"><rect x=\"1\" y=\"1\" width=\"62\" height=\"62\" rx=\"9\" fill=\"{background}\" stroke=\"{border}\"/>{asset}"
    );
    if paths.len() > 1 {
        // Path-only digit glyphs: no disk IO, font discovery or missing fonts.
        const DIGITS: [&str; 10] = [
            "111101101101111",
            "010110010010111",
            "111001111100111",
            "111001111001111",
            "101101111001001",
            "111100111001111",
            "111100111101111",
            "111001001001001",
            "111101111101111",
            "111101111001111",
        ];
        let text = paths.len().to_string();
        let step = (48.0 / text.len() as f32).min(8.0);
        let width = step * text.len() as f32 + 8.0;
        let x = 64.0 - width;
        svg.push_str(&format!(
            "<rect x=\"{x}\" y=\"0\" width=\"{width}\" height=\"18\" rx=\"8\" fill=\"{badge}\"/>"
        ));
        for (i, digit) in text.bytes().enumerate() {
            for (j, bit) in DIGITS[(digit - b'0') as usize].bytes().enumerate() {
                if bit == b'1' {
                    let px = x + 4.0 + i as f32 * step + (j % 3) as f32 * step / 4.0;
                    let py = 4 + (j / 3) * 2;
                    svg.push_str(&format!(
                        "<rect x=\"{px}\" y=\"{py}\" width=\"{}\" height=\"2\" fill=\"{badge_text}\"/>",
                        step / 4.0
                    ));
                }
            }
        }
    }
    svg.push_str("</svg>");
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).ok()?;
    let mut pixels = resvg::tiny_skia::Pixmap::new(icon.w, icon.h)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(icon.w as f32 / 64.0, icon.h as f32 / 64.0),
        &mut pixels.as_mut(),
    );
    // tiny-skia's premultiplied RGBA matches the DragIcon contract.
    icon.rgba = pixels.take();
    Some(())
}

pub(super) struct WritePipe {
    file: std::fs::File,
    bytes: std::sync::Arc<Vec<u8>>,
    at: usize,
    deadline: std::time::Instant,
}

impl WritePipe {
    pub(super) fn new(
        fd: std::os::fd::OwnedFd,
        bytes: std::sync::Arc<Vec<u8>>,
    ) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        // SAFETY: fcntl only operates on the live descriptor owned by this call.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        if flags < 0
            // SAFETY: fcntl preserves existing flags and only adds O_NONBLOCK on this live fd.
            || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            file: fd.into(),
            bytes,
            at: 0,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        })
    }

    pub(super) fn raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.file.as_raw_fd()
    }

    pub(super) fn deadline(&self) -> std::time::Instant {
        self.deadline
    }

    /// False closes the descriptor on completion, peer failure or timeout.
    pub(super) fn pump(&mut self) -> bool {
        use std::io::Write;
        if std::time::Instant::now() >= self.deadline {
            return false;
        }
        // One bounded write per loop: a large selection cannot starve events.
        let end = (self.at + 65536).min(self.bytes.len());
        match self.file.write(&self.bytes[self.at..end]) {
            Ok(0) => false,
            Ok(n) => {
                self.at += n;
                self.at < self.bytes.len()
            }
            Err(e) => matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ),
        }
    }
}

#[cfg(test)]
mod io_tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn stalled_target_never_blocks_wayland_and_receives_exact_bytes_after_resuming() {
        let (mut reader, writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let bytes = Arc::new(
            (0..1024 * 1024)
                .map(|i| (i % 251) as u8)
                .collect::<Vec<_>>(),
        );
        let mut pipe = WritePipe::new(writer.into(), bytes.clone()).unwrap();
        for _ in 0..100 {
            assert!(pipe.pump());
        }
        assert!(pipe.at < bytes.len(), "peer has not read yet");
        let mut received = Vec::new();
        let mut pending = true;
        let deadline = Instant::now() + Duration::from_secs(2);
        while pending {
            assert!(Instant::now() < deadline, "writer failed to resume");
            match reader.read_to_end(&mut received) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                result => {
                    result.unwrap();
                }
            }
            pending = pipe.pump();
        }
        drop(pipe);
        reader.set_nonblocking(false).unwrap();
        reader.read_to_end(&mut received).unwrap();
        assert_eq!(&received, bytes.as_ref());
    }

    #[test]
    fn broken_or_expired_transfers_close_without_holding_the_worker() {
        let (reader, writer) = UnixStream::pair().unwrap();
        let mut pipe = WritePipe::new(writer.into(), Arc::new(vec![1; 100])).unwrap();
        drop(reader);
        assert!(!pipe.pump());
        let (_reader, writer) = UnixStream::pair().unwrap();
        let mut pipe = WritePipe::new(writer.into(), Arc::new(vec![1; 100])).unwrap();
        pipe.deadline = Instant::now() - Duration::from_secs(1);
        assert!(!pipe.pump());
    }

    #[test]
    fn scaled_icons_include_the_count_and_reject_invalid_buffers() {
        let paths = vec![PathBuf::from("/tmp/one.txt"), PathBuf::from("/tmp/two.txt")];
        let mut one = DragIcon {
            rgba: Vec::new(),
            w: 64,
            h: 64,
            hotspot: (-4, -4),
        };
        render_icon(&paths[..1], &mut one, &qk_ui::theme::Palette::new(false)).unwrap();
        let mut two = DragIcon {
            rgba: Vec::new(),
            w: 64,
            h: 64,
            hotspot: (-4, -4),
        };
        render_icon(&paths, &mut two, &qk_ui::theme::Palette::new(false)).unwrap();
        assert_eq!(two.rgba.len(), 64 * 64 * 4);
        assert_ne!(one.rgba, two.rgba);
        let mut scaled = DragIcon {
            rgba: Vec::new(),
            w: 128,
            h: 128,
            hotspot: (-4, -4),
        };
        render_icon(&paths, &mut scaled, &qk_ui::theme::Palette::new(false)).unwrap();
        assert_eq!(scaled.rgba.len(), 128 * 128 * 4);
        scaled.w = 0;
        assert!(render_icon(&paths, &mut scaled, &qk_ui::theme::Palette::new(false)).is_none());
        scaled.w = 128;
        scaled.rgba.pop();
        assert!(render_icon(&paths, &mut scaled, &qk_ui::theme::Palette::new(false)).is_none());
    }
}

/// Keep unsupported URIs visible to the caller; never interpret them as paths.
pub(crate) fn local_sources(uris: &[String], target: &std::path::Path) -> (Vec<PathBuf>, bool) {
    let mut ignored = false;
    let mut paths = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for uri in uris {
        if let Some(path) = qk_core::paths::uri_to_path(uri) {
            if path.parent() != Some(target)
                && qk_ui::dnd::takes(target, std::slice::from_ref(&path))
                && seen.insert(path.clone())
            {
                paths.push(path);
            }
        } else {
            ignored = true;
        }
    }
    (paths, ignored)
}

pub(super) fn incoming_uris(bytes: Vec<u8>, mime: &str) -> Result<Vec<String>, &'static str> {
    let text = String::from_utf8(bytes).map_err(|_| tr!("Invalid file list", "Lista de arquivos inválida"))?;
    let mut lines = text.lines();
    if mime == MIME_TYPES[1] {
        lines.next();
    }
    Ok(lines
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

/// A bounded nonblocking read, pumped on qk-wl. No detached transfer threads.
pub(super) struct ReadPipe {
    stream: std::os::unix::net::UnixStream,
    bytes: Vec<u8>,
    deadline: std::time::Instant,
}

impl ReadPipe {
    pub(super) fn new(stream: std::os::unix::net::UnixStream) -> std::io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            bytes: Vec::new(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(10),
        })
    }

    pub(super) fn raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.stream.as_raw_fd()
    }

    pub(super) fn deadline(&self) -> std::time::Instant {
        self.deadline
    }

    pub(super) fn pump(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        use std::io::{Error, ErrorKind, Read};
        if std::time::Instant::now() >= self.deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        let mut buffer = [0; 65536];
        match self.stream.read(&mut buffer) {
            Ok(0) => Ok(Some(std::mem::take(&mut self.bytes))),
            Ok(n) => {
                if self.bytes.len() + n > 8 * 1024 * 1024 {
                    return Err(Error::other("Drag payload exceeds 8 MiB"));
                }
                self.bytes.extend_from_slice(&buffer[..n]);
                Ok(None)
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod incoming_tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    #[test]
    fn incoming_lists_keep_links_for_warning_and_preserve_non_utf8_file_names() {
        let uris = incoming_uris(
            b"# comment\r\nfile:///tmp/a%20b-%FF\r\nhttps://example.com/a\r\n".to_vec(),
            MIME_TYPES[0],
        )
        .unwrap();
        let (paths, ignored) = local_sources(&uris, std::path::Path::new("/dest"));
        assert!(ignored);
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].as_os_str().as_encoded_bytes(), b"/tmp/a b-\xff");
        assert_eq!(
            incoming_uris(b"cut\nfile:///tmp/a\n".to_vec(), MIME_TYPES[1]).unwrap(),
            vec!["file:///tmp/a"]
        );
        assert!(incoming_uris(vec![0xff], MIME_TYPES[0]).is_err());
    }

    #[test]
    fn incoming_sources_skip_duplicates_self_descendants_and_same_parent() {
        let uris = [
            "file:///dest/one",
            "file:///",
            "file:///src/a",
            "file:///src/a",
            "file://remote/a",
        ];
        let (paths, ignored) =
            local_sources(&uris.map(str::to_owned), std::path::Path::new("/dest"));
        assert_eq!(paths, vec![PathBuf::from("/src/a")]);
        assert!(ignored);
    }

    #[test]
    fn incoming_reader_handles_stalls_eof_timeout_and_size_limit() {
        let (read, mut write) = UnixStream::pair().unwrap();
        let mut pipe = ReadPipe::new(read).unwrap();
        assert!(pipe.pump().unwrap().is_none());
        write.write_all(b"file:///tmp/a\r\n").unwrap();
        assert!(pipe.pump().unwrap().is_none());
        drop(write);
        assert_eq!(pipe.pump().unwrap().unwrap(), b"file:///tmp/a\r\n");
        pipe.deadline = std::time::Instant::now();
        assert_eq!(
            pipe.pump().unwrap_err().kind(),
            std::io::ErrorKind::TimedOut
        );
        let (read, mut write) = UnixStream::pair().unwrap();
        let mut pipe = ReadPipe::new(read).unwrap();
        pipe.bytes.resize(8 * 1024 * 1024, 0);
        write.write_all(b"x").unwrap();
        assert!(pipe.pump().is_err());
    }
}
