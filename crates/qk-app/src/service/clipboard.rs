//! Clipboard worker (data-control and Wayland link fallback).

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use super::ServiceEvent;

pub enum ClipJob {
    /// The Wayland link, the way when the compositor has no data-control.
    Link(crate::wl::WlSender),
    WritePaths { paths: Vec<PathBuf>, cut: bool },
    ReadPaths { viewport: egui::ViewportId, tab_id: u64, dest_dir: PathBuf },
    WriteText(String),
    ReadText(egui::ViewportId),
}

/// `f` (a read that ends by `READ_WAIT`) on a thread of its own: the clip
/// thread never waits longer, and only one read runs at a time.
fn within_wait<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    use crate::clipboard::{READ_WAIT, READING};
    if READING.swap(true, Ordering::Relaxed) {
        return None;
    }
    struct Done;
    impl Drop for Done {
        // Also when `f` panics.
        fn drop(&mut self) {
            crate::clipboard::READING.store(false, Ordering::Relaxed);
        }
    }
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _done = Done;
        let _ = tx.send(f());
    });
    rx.recv_timeout(READ_WAIT + std::time::Duration::from_millis(500)).ok()
}

/// A read through the link.
enum LinkRead {
    /// No Wayland at all (the X11 harness).
    NoLink,
    /// The owner did not answer in time, or another read is under way.
    Silent,
    /// The bytes in the first of the asked types; `None` when it offers none.
    Got(Option<Vec<u8>>),
}

fn link_read(link: Option<&crate::wl::WlSender>, mimes: &[&'static str]) -> LinkRead {
    let Some(link) = link else { return LinkRead::NoLink };
    let (reply, answer) = mpsc::channel();
    if link.try_send(crate::wl::WlRequest::ReadSelection { mimes: mimes.to_vec(), reply }).is_err() {
        return LinkRead::NoLink;
    }
    match answer.recv_timeout(crate::clipboard::READ_WAIT + std::time::Duration::from_millis(500)) {
        Ok(bytes) => LinkRead::Got(bytes),
        Err(_) => LinkRead::Silent,
    }
}

/// Holds the clipboard through the link; whether the compositor was asked.
fn link_write(link: &crate::wl::WlSender, items: Vec<(String, Vec<u8>)>) -> bool {
    let (reply, answer) = mpsc::channel();
    link.try_send(crate::wl::WlRequest::SetSelection { items, reply }).is_ok()
        && answer.recv_timeout(crate::clipboard::READ_WAIT).unwrap_or(false)
}

pub(crate) fn run_clipboard(jobs: Receiver<ClipJob>, events: Sender<ServiceEvent>, ctx: egui::Context) {
    use crate::clipboard::{PATH_MIMES, TEXT_MIMES};
    let mut link = None;
    // Data-control (Hyprland, sway) keeps a copy alive after Quack quits;
    // without it (GNOME) the link holds the clipboard as the focused program.
    // On X11 (no link), fall back to `crate::clipboard` (`xclip`/`xsel`).
    // Test hook: QUACK_CLIP_LINK=1 takes the link's way anywhere.
    let mut control = None;
    let mut control = || {
        *control.get_or_insert_with(|| {
            #[cfg(feature = "test-hooks")]
            if std::env::var_os("QUACK_CLIP_LINK").is_some() {
                return false;
            }
            crate::clipboard::has_data_control()
        })
    };
    let use_link = |link: &Option<crate::wl::WlSender>, control: &mut dyn FnMut() -> bool| link.is_some() && !control();
    let refused = || ServiceEvent::Notice(tr!("could not copy to the clipboard", "não foi possível copiar para a área de transferência").into());
    for job in jobs {
        let event = match job {
            ClipJob::Link(sender) => {
                link = Some(sender);
                continue;
            }
            ClipJob::WritePaths { paths, .. } if paths.is_empty() => ServiceEvent::Notice(tr!("nothing to copy", "nada para copiar").into()),
            ClipJob::WritePaths { paths, cut } if use_link(&link, &mut control) => match &link {
                Some(link) if link_write(link, crate::clipboard::path_items(&paths, cut)) => ServiceEvent::ClipboardWritten,
                _ => refused(),
            },
            ClipJob::WritePaths { paths, cut } => crate::clipboard::copy_paths(&paths, cut)
                .err()
                .map(ServiceEvent::Notice)
                .unwrap_or(ServiceEvent::ClipboardWritten),
            ClipJob::ReadPaths { viewport, tab_id, dest_dir } if use_link(&link, &mut control) => {
                match link_read(link.as_ref(), &PATH_MIMES) {
                    LinkRead::Got(Some(bytes)) => match crate::clipboard::parse_paths(&String::from_utf8_lossy(&bytes)) {
                        Ok((paths, cut)) => ServiceEvent::Clipboard { viewport, tab_id, dest_dir, paths, cut },
                        Err(message) => ServiceEvent::Notice(message),
                    },
                    LinkRead::Got(None) => ServiceEvent::Notice(tr!("the clipboard has no files", "a área de transferência não tem arquivos").into()),
                    LinkRead::Silent => ServiceEvent::Notice(tr!("the clipboard did not answer", "a área de transferência não respondeu").into()),
                    LinkRead::NoLink => ServiceEvent::Notice(tr!("this session has no clipboard", "sem área de transferência nesta sessão").into()),
                }
            }
            ClipJob::ReadPaths { viewport, tab_id, dest_dir } => match within_wait(crate::clipboard::read_paths) {
                Some(Ok((paths, cut))) => ServiceEvent::Clipboard { viewport, tab_id, dest_dir, paths, cut },
                Some(Err(message)) => ServiceEvent::Notice(message),
                None => ServiceEvent::Notice(tr!("the clipboard did not answer", "a área de transferência não respondeu").into()),
            },
            ClipJob::WriteText(text) if use_link(&link, &mut control) => match &link {
                Some(link) if !link_write(link, crate::clipboard::text_items(&text)) => refused(),
                _ => continue,
            },
            ClipJob::WriteText(text) => match crate::clipboard::copy_text(text) {
                Ok(()) => continue,
                Err(message) => ServiceEvent::Notice(message),
            },
            ClipJob::ReadText(viewport) if use_link(&link, &mut control) => match link_read(link.as_ref(), &TEXT_MIMES) {
                LinkRead::Got(bytes) => ServiceEvent::ClipboardText { viewport, text: bytes.map(|b| String::from_utf8_lossy(&b).into_owned()), system: true },
                LinkRead::Silent => ServiceEvent::ClipboardText { viewport, text: None, system: true },
                // No Wayland at all (the X11 harness): egui's own copy.
                LinkRead::NoLink => ServiceEvent::ClipboardText { viewport, text: None, system: false },
            },
            ClipJob::ReadText(viewport) => match within_wait(crate::clipboard::read_text) {
                Some(Ok(text)) => ServiceEvent::ClipboardText { viewport, text, system: true },
                Some(Err(_)) | None => ServiceEvent::ClipboardText { viewport, text: None, system: true },
            },
        };
        if events.send(event).is_err() {
            break;
        }
        ctx.request_repaint();
    }
}

