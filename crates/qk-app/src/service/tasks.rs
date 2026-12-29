//! Background listing, file-op, hashing, tagging and recents workers.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use qk_core::{Listing, OpFailure, OpProgress, OpRequest, ReadOptions, TrashDirs};

use crate::journal::Journal;
use super::disks::block_devices;
use super::{changes, current_listing, trace_listing, ListRequest, ServiceEvent, SizeInvalidator, TaskRequest};
#[cfg(test)]
use super::search::walk_name_search;

/// BLAKE3 and SHA-256 in hex, computed in a single streaming read. Only a
/// regular file: a pipe would block forever and a device would never end.
pub(crate) fn hash_regular_file(path: &std::path::Path) -> Result<(String, String), String> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(tr!("not a regular file", "não é um arquivo comum").to_string()),
        Err(err) => return Err(err.to_string()),
    }
    qk_core::fsutil::hash_file_blake3_and_sha256(path).map_err(|err| err.to_string())
}


/// Takes `id` off every path that has it and keeps the rest of each file's
/// tags. Returns how many could not be written.
pub(crate) fn drop_tag(id: &str, paths: &[PathBuf]) -> usize {
    let mut failed = 0;
    for path in paths {
        let mut ids = qk_core::tags::read(path);
        let before = ids.len();
        ids.retain(|existing| existing != id);
        if ids.len() != before && qk_core::tags::write(path, &ids).is_err() {
            failed += 1;
        }
    }
    failed
}

pub(crate) fn run_tasks(
    requests: Receiver<TaskRequest>,
    events: Sender<ServiceEvent>,
    ctx: egui::Context,
    mut journal: Journal,
    trash: TrashDirs,
    sizes: SizeInvalidator,
) {
    // This session's requests by journal id, for redo.
    let mut done: std::collections::HashMap<u64, OpRequest> = std::collections::HashMap::new();
    let _ = events.send(ServiceEvent::UndoCount(journal.len()));
    for request in requests {
        match request {
            TaskRequest::Op { id, request, policy, verify, cancel } => {
                let _ = events.send(ServiceEvent::OpStarted(id));
                ctx.request_repaint();
                let events_for_progress = events.clone();
                let ctx_progress = ctx.clone();
                let mut last_progress = std::time::Instant::now() - Duration::from_secs(1);
                let mut changes = changes::Changes::request(&request, &trash);
                let throttled = matches!(
                    &request,
                    OpRequest::Compress { .. } | OpRequest::Extract { .. } | OpRequest::ExtractSelected { .. } | OpRequest::WriteImage { .. }
                );
                let cancelled = || cancel.load(Ordering::Relaxed);
                let mut progress = |progress: OpProgress| {
                    if throttled && last_progress.elapsed() < Duration::from_millis(40)
                        && progress.bytes_done != progress.bytes_total { return; }
                    last_progress = std::time::Instant::now();
                    let _ = events_for_progress
                        .send(ServiceEvent::OpProgress(id, progress));
                    ctx_progress.request_repaint();
                };
                let result = match &request {
                    // Only the disk door opens a disk for writing.
                    OpRequest::WriteImage { image, device, expected_size } => {
                        // Test hook: a slow disk, so the harness can catch the write midway.
                        let slow = cfg!(feature = "test-hooks") && std::env::var_os("QUACK_DEBUG_WRITE_SLOW").is_some();
                        let cancelled = || {
                            if slow {
                                thread::sleep(Duration::from_millis(120));
                            }
                            cancelled()
                        };
                        let mut left = Vec::new();
                        let result = crate::udisks::open_for_restore(device, *expected_size, &block_devices(), &mut left)
                            .map(|mut disk| qk_core::ops::write_image(image, &mut disk, &cancelled, &mut progress))
                            .map_err(OpFailure::Failed);
                        if result.as_ref().is_ok_and(|o| !o.cancelled && o.failed.is_empty()) {
                            // Loop devices written directly via BackingFile don't always re-probe udev on their own.
                            let _ = std::process::Command::new("udevadm")
                                .arg("trigger")
                                .arg("--settle")
                                .arg(device)
                                .stdin(std::process::Stdio::null())
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status();
                        }
                        sizes.rescan(left);
                        result
                    }
                    OpRequest::Action { action, inputs } => qk_core::actions::execute_observed(
                        action, inputs, policy, &qk_core::actions::Tools::system(), &trash,
                        &cancelled, &mut progress, &mut |paths, undo, rescan| sizes.job(paths, undo, rescan, &trash),
                    ),
                    _ => qk_core::ops::execute_in(&request, policy, &|| verify.load(Ordering::Relaxed), &cancelled, &trash, &mut progress),
                };
                if let Ok(outcome) = &result {
                    changes.undo(&outcome.undo, &trash);
                    let id = journal.push(trf!("{} {} item(s)", "{} {} item(ns)", request.verb().to_lowercase(), outcome.completed), outcome.undo.clone());
                    // A restore undone goes back under a new trash name: its request no
                    // longer finds it. A new file undone goes to the trash with what was
                    // typed into it: running the request again would make an empty one.
                    let redoable = !matches!(request, OpRequest::Restore { .. } | OpRequest::CreateFile { .. });
                    if let Some(id) = id.filter(|_| redoable) {
                        done.insert(id, request.clone());
                    }
                    if let OpRequest::Restore { info_files } | OpRequest::Purge { info_files } = &request {
                        journal.forget_trashed(info_files);
                    }
                    // Only what the journal can still undo can come back.
                    done.retain(|id, _| journal.holds(*id));
                    let _ = events.send(ServiceEvent::UndoCount(journal.len()));
                }
                sizes.send(changes);
                let _ = events.send(ServiceEvent::OpFinished { id, request, result });
            }
            TaskRequest::Undo => {
                let Some(entry) = journal.take_last() else {
                    let _ = events.send(ServiceEvent::UndoCount(journal.len()));
                    let _ = events.send(ServiceEvent::Redoable(None));
                    let _ = events.send(ServiceEvent::Notice(tr!("Nothing to undo", "Nada para desfazer").into()));
                    ctx.request_repaint();
                    continue;
                };
                let _ = events.send(ServiceEvent::UndoCount(journal.len()));
                let _ = events.send(ServiceEvent::UndoStarted(entry.label));
                ctx.request_repaint();
                let mut changes = changes::Changes::default();
                changes.undo(&entry.actions, &trash);
                let failures = qk_core::ops::apply_undo_in(&entry.actions, &trash);
                sizes.send(changes);
                let redo = done.remove(&entry.id).filter(|_| failures.is_empty());
                let _ = events.send(ServiceEvent::Redoable(redo));
                let _ = events.send(ServiceEvent::Undone(Ok(failures.len())));
            }
            TaskRequest::Journal { label, actions, finished, request } => {
                if let Some(id) = journal.push_finished(label, actions, finished) {
                    done.insert(id, request);
                }
                done.retain(|id, _| journal.holds(*id));
                let _ = events.send(ServiceEvent::UndoCount(journal.len()));
            }
            TaskRequest::ListTrash => {
                let user = TrashDirs::user();
                let (stamp, items) = if trash.files == user.files && trash.info == user.info {
                    (qk_core::trash::trash_stamp(), qk_core::trash::list_trash())
                } else {
                    (qk_core::trash::trash_stamp_in(&trash), qk_core::trash::list_trash_in(&trash))
                };
                let _ = events.send(ServiceEvent::TrashListed(items, stamp));
            }
            TaskRequest::Tag { paths, id, add } => {
                let all_have = !add && paths.iter().all(|path| qk_core::tags::read(path).contains(&id));
                let mut failed = 0;
                for path in &paths {
                    // Read back whole, so ids this app does not know survive.
                    let mut ids = qk_core::tags::read(path);
                    let had = ids.contains(&id);
                    if had == !all_have {
                        continue;
                    }
                    ids.retain(|existing| *existing != id);
                    if !all_have {
                        ids.push(id.clone());
                    }
                    if qk_core::tags::write(path, &ids).is_err() {
                        failed += 1;
                    }
                }
                sizes.changed(paths.clone());
                let event = if failed > 0 {
                    ServiceEvent::Notice(trf!("Could not tag {failed} item(s)", "Não foi possível marcar {failed} item(ns)"))
                } else {
                    ServiceEvent::Tagged
                };
                let _ = events.send(event);
            }
            TaskRequest::DropTag { id, paths } => {
                let failed = drop_tag(&id, &paths);
                sizes.changed(paths.clone());
                let event = if failed > 0 {
                    ServiceEvent::Notice(trf!("Could not remove the tag from {failed} item(s)", "Não foi possível tirar a tag de {failed} item(ns)"))
                } else {
                    ServiceEvent::Tagged
                };
                let _ = events.send(event);
            }
        }
        ctx.request_repaint();
    }
}


pub(crate) fn run_listings(
    requests: Arc<Mutex<Receiver<ListRequest>>>, events: Sender<ServiceEvent>, ctx: egui::Context,
    watch: Option<Sender<crate::folder_watch::WatchMsg>>,
    read: impl Fn(&std::path::Path, ReadOptions) -> Listing,
    media: impl Fn(&mut Listing),
) {
    let mut mimes = qk_core::apps::mime::MimeCache::default();
    loop {
        let request = {
            let guard = requests.lock().unwrap_or_else(|e| e.into_inner());
            guard.recv()
        };
        let (dir, gen, options, live, show) = match request {
            Ok(ListRequest::Recent { id, file, hidden }) => {
                let entries = read_recent(&file, &hidden);
                if events.send(ServiceEvent::RecentListed { id, entries }).is_err() { break; }
                ctx.request_repaint();
                continue;
            }
            Ok(ListRequest::List { dir, gen, options, live, show }) => (dir, gen, options, live, show),
            Err(_) => break,
        };
        let started = std::time::Instant::now();
        let listing = current_listing(&live, || {
            trace_listing("started", gen, &dir, started);
            read(&dir, options)
        }, |listing| {
            if options.media { media(listing); }
            qk_core::date_labels::prepare(&mut listing.entries);
            qk_core::group::arrange(&mut listing.entries, options.group, options.sort);
        });
        let mut listing = match listing {
            Ok(listing) => listing,
            Err(stage) => {
                trace_listing(stage, gen, &dir, started);
                continue;
            }
        };
        if let Some(show) = show {
            listing.entries.retain(|entry| show.keep(entry, &mut mimes));
        }
        trace_listing("completed", gen, &dir, started);
        if let Some(watch) = &watch {
            let _ = watch.send(crate::folder_watch::WatchMsg::Listed(dir.clone(), started.elapsed()));
        }
        if events.send(ServiceEvent::Listed { dir, gen, listing }).is_err() {
            break;
        }
        ctx.request_repaint();
    }
}

#[derive(Default)]
pub(crate) struct ListingTickets(pub(super) RefCell<HashMap<u64, Arc<AtomicBool>>>);

impl ListingTickets {
    pub(super) fn issue(&self, gen: u64) -> Arc<AtomicBool> {
        let live = Arc::new(AtomicBool::new(true));
        if let Some(old) = self.0.borrow_mut().insert(gen, live.clone()) { old.store(false, Ordering::Release); }
        live
    }

    pub(super) fn retain(&self, generations: impl Iterator<Item = u64>) {
        let wanted: HashSet<_> = generations.collect();
        self.0.borrow_mut().retain(|gen, live| {
            let keep = wanted.contains(gen);
            if !keep { live.store(false, Ordering::Release); }
            keep
        });
    }
}

/// Parse and stat on the listing pool. The visit goes in `accessed`; `mtime`
/// stays the file's own, which the thumbnail cache is keyed by.
pub(crate) fn read_recent(file: &std::path::Path, hidden: &std::path::Path) -> Vec<qk_core::Entry> {
    let items = std::fs::read_to_string(file).ok().map(|text| qk_core::recent::parse_xbel(&text)).unwrap_or_default();
    let hidden = std::fs::read(hidden).map(|bytes| qk_core::recent::parse_hidden(&bytes)).unwrap_or_default();
    let mut entries: Vec<_> = items.into_iter().filter(|item| !qk_core::recent::is_hidden(&hidden, item)).filter_map(|item| {
        let metadata = std::fs::metadata(&item.path).ok()?;
        let kind = if metadata.is_dir() { qk_core::EntryKind::Dir } else { qk_core::EntryKind::File };
        let name = item.path.file_name().unwrap_or_default().to_os_string();
        let mut entry = qk_core::Entry::new(name, item.path, kind).with_metadata(&metadata);
        if kind == qk_core::EntryKind::Dir {
            entry.size = None;
        }
        entry.accessed = Some(item.visited);
        // Only files and folders: opening a FIFO to read its xattr would block.
        if metadata.is_dir() || metadata.is_file() {
            entry.tags = qk_core::tags::read(&entry.path);
        }
        Some(entry)
    }).collect();
    qk_core::date_labels::prepare(&mut entries);
    entries
}

/// Adds `paths` to the hidden list at `now`, writing a new file and renaming
/// it over the old one, so a reader never sees half a list. A lock beside it
/// keeps two windows from each dropping the other's hiding.
pub(crate) fn hide_recent(hidden: &std::path::Path, paths: &[PathBuf], now: std::time::SystemTime) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = hidden.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut lock = hidden.as_os_str().to_owned();
    lock.push(".lock");
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(PathBuf::from(lock))?;
    {
        use std::os::fd::AsRawFd;
        // SAFETY: `lock` is a valid open file descriptor owned by this scope; released on drop.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    let mut list = match std::fs::read(hidden) {
        Ok(bytes) => qk_core::recent::parse_hidden(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(error) => return Err(error),
    };
    list.extend(paths.iter().map(|path| (path.clone(), now)));
    // Per process: two windows hiding at once never share the temporary file.
    let mut tmp = hidden.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let written = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(&qk_core::recent::encode_hidden(&list))?;
        file.sync_all()
    }).and_then(|()| std::fs::rename(&tmp, hidden));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod recent_tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;
    use std::time::{Duration, SystemTime};

    fn xbel(path: &std::path::Path, visited: &str) -> String {
        format!(r#"<xbel><bookmark href="{}" visited="{visited}"/></xbel>"#, qk_core::paths::path_to_uri(path))
    }

    #[test]
    fn recent_listing_keeps_visit_and_modification_dates_and_raw_paths_separate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(std::ffi::OsString::from_vec(b"recent-\xff.txt".to_vec()));
        std::fs::write(&path, b"content").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let file = dir.path().join("recently-used.xbel");
        let hidden = dir.path().join("quack/recent-hidden");
        std::fs::write(&file, xbel(&path, "2020-01-01T00:00:00Z")).unwrap();
        let entries = read_recent(&file, &hidden);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, path);
        assert_eq!(entries[0].size, Some(7));
        assert_eq!(entries[0].mtime, Some(modified));
        let visit: SystemTime = chrono::DateTime::parse_from_rfc3339("2020-01-01T00:00:00Z").unwrap().into();
        assert_eq!(entries[0].accessed, Some(visit));
        assert!(!entries[0].date_text(qk_core::ListColumn::Accessed, qk_core::DateStyle::Full, qk_core::date_labels::DateClock::default().day(SystemTime::now())).is_empty());
        assert!(read_recent(&dir.path().join("missing.xbel"), &hidden).is_empty());
        std::fs::write(&file, b"<xbel><bookmark").unwrap();
        assert!(read_recent(&file, &hidden).is_empty());
    }

    #[test]
    fn hiding_lasts_until_a_newer_visit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two\nlines.txt");
        std::fs::write(&path, b"x").unwrap();
        let file = dir.path().join("recently-used.xbel");
        let hidden = dir.path().join("quack/recent-hidden");
        std::fs::write(&file, xbel(&path, "2026-10-20T12:00:00Z")).unwrap();
        let hid_at: SystemTime = chrono::DateTime::parse_from_rfc3339("2026-10-21T12:00:00Z").unwrap().into();
        hide_recent(&hidden, std::slice::from_ref(&path), hid_at).unwrap();
        assert!(read_recent(&file, &hidden).is_empty());
        // Hiding again keeps the list whole; no temporary file stays behind.
        hide_recent(&hidden, &[dir.path().join("other")], hid_at + Duration::from_secs(1)).unwrap();
        assert_eq!(qk_core::recent::parse_hidden(&std::fs::read(&hidden).unwrap()).len(), 2);
        let left: Vec<_> = std::fs::read_dir(hidden.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(left.iter().all(|name| name == "recent-hidden" || name == "recent-hidden.lock"), "{left:?}");
        std::fs::write(&file, xbel(&path, "2026-10-22T12:00:00Z")).unwrap();
        let entries = read_recent(&file, &hidden);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, path);
    }

    #[test]
    fn unindexed_walk_finds_matching_names_and_honors_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
        std::fs::create_dir_all(dir.path().join("arquivo-morto")).unwrap();
        std::fs::write(dir.path().join("relatorio-final.txt"), b"ok").unwrap();
        std::fs::write(dir.path().join("sub/meu-relatorio.pdf"), b"pdf").unwrap();
        std::fs::write(dir.path().join("node_modules/relatorio.txt"), b"ignored").unwrap();
        std::fs::write(dir.path().join("arquivo-morto/relatorio.txt"), b"ignored").unwrap();

        let exclude = vec!["arquivo-morto".to_string()];
        let hits = walk_name_search(dir.path(), "relatorio", &qk_index::SearchFilter::default(), None, None, &exclude, || true).unwrap();
        let names: Vec<_> = hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["relatorio-final.txt", "meu-relatorio.pdf"]);

        // Large enough tree (>64 entries) triggers periodic cancellation check.
        for i in 0..80 {
            std::fs::write(dir.path().join(format!("item-{i:03}.txt")), b"x").unwrap();
        }
        assert!(walk_name_search(dir.path(), "item", &qk_index::SearchFilter::default(), None, None, &[], || false).is_none());
    }
}
