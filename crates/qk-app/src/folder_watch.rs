//! Watches the folders the tabs show, one level deep, and says which changed:
//! a download or a file saved by another program appears without a reload.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use notify::{EventKind, Watcher};

/// Quiet time that closes a burst of changes, so a copy of many files lists once.
const QUIET: Duration = Duration::from_millis(250);
/// A folder that never goes quiet (a file being written) still lists this often.
const MOST: Duration = Duration::from_secs(1);
/// How often a folder that could not be watched (removed and made again, no
/// permission yet, out of inotify watches) is tried again.
const RETRY: Duration = Duration::from_secs(2);
/// A folder that changes all the time is listed again only after this many
/// times what its last listing took: a huge busy folder (/tmp with 50 000
/// entries) costs a tenth of a core, not a whole one.
const HOLD: u32 = 10;
/// The longest a change waits for its folder's hold.
const MAX_HOLD: Duration = Duration::from_secs(10);

pub enum WatchMsg {
    /// The folders on screen now; the rest stop being watched.
    Show(Vec<PathBuf>),
    Fs(notify::Result<notify::Event>),
    /// A listing of this folder took this long.
    Listed(PathBuf, Duration),
    /// Quack is closing.
    Stop,
}

/// The watched folders an event touches: the folder holding the changed entry,
/// or the folder itself when it was the one changed. Reads change nothing.
pub fn touched(event: &notify::Event, watched: &HashSet<PathBuf>) -> Vec<PathBuf> {
    if event.need_rescan() {
        return watched.iter().cloned().collect();
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    for path in &event.paths {
        let parent = path.parent().filter(|p| watched.contains(*p));
        let own = Some(path.as_path()).filter(|p| watched.contains(*p));
        for dir in parent.into_iter().chain(own) {
            if !dirs.iter().any(|d: &PathBuf| d == dir) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    dirs
}

#[derive(Default)]
pub struct Changes {
    pub dirs: Vec<PathBuf>,
    pub paths: Vec<PathBuf>,
    pub replaced: Vec<PathBuf>,
    pub rescan: Vec<PathBuf>,
}

/// `changed` gets each settled burst; the thread ends on [`WatchMsg::Stop`]
/// or when `changed` returns false (nobody listens any more).
pub fn run(rx: Receiver<WatchMsg>, tx: Sender<WatchMsg>, mut changed: impl FnMut(Changes) -> bool) {
    let Ok(mut watcher) = notify::recommended_watcher(move |event| {
        let _ = tx.send(WatchMsg::Fs(event));
    }) else {
        return;
    };
    let watch = |watcher: &mut notify::RecommendedWatcher, dir: &PathBuf| {
        watcher.watch(dir, notify::RecursiveMode::NonRecursive).is_ok()
    };
    let mut watched: HashSet<PathBuf> = HashSet::new();
    // Shown but without a live watch, tried again every RETRY.
    let mut failed: HashSet<PathBuf> = HashSet::new();
    let mut pending: HashSet<PathBuf> = HashSet::new();
    let mut paths = HashSet::new();
    let mut rescan = HashSet::new();
    let mut replaced = HashSet::new();
    // When the burst began and when it last moved.
    let mut burst: Option<(Instant, Instant)> = None;
    let mut retry_at = Instant::now() + RETRY;
    // What listing each folder cost (every window that lists it counts):
    // in the period before the last report, and since. And when it was last reported.
    let mut cost: HashMap<PathBuf, (Duration, Duration)> = HashMap::new();
    let mut reported: HashMap<PathBuf, Instant> = HashMap::new();
    let free_at = |dir: &PathBuf, cost: &HashMap<PathBuf, (Duration, Duration)>, reported: &HashMap<PathBuf, Instant>| {
        reported.get(dir).zip(cost.get(dir)).map(|(at, (before, since))| *at + ((*before).max(*since) * HOLD).min(MAX_HOLD))
    };
    loop {
        let mut due = burst.map(|(first, last)| (last + QUIET).min(first + MOST));
        // Held back by its cost: due when the first one is free again.
        if burst.is_none() {
            due = pending.iter().filter_map(|dir| free_at(dir, &cost, &reported)).min();
        }
        if !failed.is_empty() {
            due = Some(due.map_or(retry_at, |d| d.min(retry_at)));
        }
        let msg = match due {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(due) => rx.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        match msg {
            Ok(WatchMsg::Show(dirs)) => {
                let next: HashSet<PathBuf> = dirs.into_iter().collect();
                for gone in watched.difference(&next) {
                    let _ = watcher.unwatch(gone);
                }
                for new in next.difference(&watched) {
                    if !watch(&mut watcher, new) {
                        failed.insert(new.clone());
                    }
                }
                pending.retain(|dir| next.contains(dir));
                failed.retain(|dir| next.contains(dir));
                // A folder hidden for a moment keeps its cost; one long gone is forgotten.
                let now = Instant::now();
                reported.retain(|dir, at| next.contains(dir) || now.duration_since(*at) < MAX_HOLD);
                cost.retain(|dir, _| next.contains(dir) || reported.contains_key(dir));
                watched = next;
            }
            Ok(WatchMsg::Fs(Ok(event))) => {
                let dirs = touched(&event, &watched);
                if event.need_rescan() {
                    rescan.extend(dirs.iter().cloned());
                } else if !dirs.is_empty() {
                    paths.extend(event.paths.iter().cloned());
                    if matches!(event.kind, EventKind::Create(_) | EventKind::Remove(_)
                        | EventKind::Modify(notify::event::ModifyKind::Name(_))) {
                        replaced.extend(event.paths.iter().cloned());
                    }
                    if paths.len() > 512 || replaced.len() > 512 {
                        rescan.extend(dirs.iter().cloned());
                        paths.clear();
                        replaced.clear();
                    }
                }
                // A shown folder removed or renamed took its watch with it.
                if matches!(event.kind, EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))) {
                    failed.extend(event.paths.iter().filter(|p| watched.contains(*p)).cloned());
                }
                if !dirs.is_empty() {
                    let now = Instant::now();
                    burst = Some((burst.map_or(now, |(first, _)| first), now));
                    pending.extend(dirs);
                }
            }
            // Also before its Show: the first listing of a folder just opened
            // often ends first. The next Show keeps it only if shown.
            Ok(WatchMsg::Listed(dir, took)) => {
                let entry = cost.entry(dir).or_default();
                entry.1 = if entry.1.is_zero() {
                    took
                } else {
                    (entry.1 + took) / 2
                };
            }
            Ok(WatchMsg::Fs(Err(_))) | Err(RecvTimeoutError::Timeout) => {}
            Ok(WatchMsg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
        }
        if !failed.is_empty() && Instant::now() >= retry_at {
            retry_at = Instant::now() + RETRY;
            // Back again: what it holds now may differ from what was listed.
            let back: Vec<PathBuf> = failed.iter().filter(|dir| watch(&mut watcher, dir)).cloned().collect();
            for dir in back {
                failed.remove(&dir);
                rescan.insert(dir.clone());
                pending.insert(dir);
            }
        }
        let now = Instant::now();
        let settled = burst.is_none_or(|(first, last)| now >= last + QUIET || now >= first + MOST);
        if settled {
            burst = None;
            let ready: Vec<PathBuf> =
                pending.iter().filter(|dir| free_at(dir, &cost, &reported).is_none_or(|free| now >= free)).cloned().collect();
            for dir in &ready {
                pending.remove(dir);
                reported.insert(dir.clone(), now);
                if let Some((before, since)) = cost.get_mut(dir).filter(|(_, since)| !since.is_zero()) {
                    *before = std::mem::take(since);
                }
            }
            // Size receipts are cheap; only the directory listing waits for its cost.
            if (!ready.is_empty() || !paths.is_empty() || !replaced.is_empty() || !rescan.is_empty()) && !changed(Changes {
                dirs: ready,
                paths: paths.drain().collect(),
                replaced: replaced.drain().collect(),
                rescan: rescan.drain().collect(),
            }) {
                return;
            }
        }
    }
}

/// Starts the watcher thread; send [`WatchMsg::Show`] on the returned sender.
pub fn spawn(changed: impl FnMut(Changes) -> bool + Send + 'static) -> (Sender<WatchMsg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let fs = tx.clone();
    let handle = std::thread::spawn(move || run(rx, fs, changed));
    (tx, handle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind, Flag};

    fn event(kind: EventKind, paths: &[&str]) -> notify::Event {
        let mut event = notify::Event::new(kind);
        event.paths = paths.iter().map(PathBuf::from).collect();
        event
    }

    #[test]
    fn touched_maps_entries_to_their_watched_folder() {
        let watched: HashSet<PathBuf> = ["/a", "/a/b"].into_iter().map(PathBuf::from).collect();
        let created = event(EventKind::Create(CreateKind::File), &["/a/b/new.txt"]);
        assert_eq!(touched(&created, &watched), vec![PathBuf::from("/a/b")]);
        // The folder itself changed: it and its parent both list again.
        let renamed = event(EventKind::Remove(notify::event::RemoveKind::Folder), &["/a/b"]);
        assert_eq!(touched(&renamed, &watched), vec![PathBuf::from("/a"), PathBuf::from("/a/b")]);
        let elsewhere = event(EventKind::Create(CreateKind::File), &["/c/new.txt"]);
        assert!(touched(&elsewhere, &watched).is_empty());
    }

    #[test]
    fn reads_change_nothing_but_an_overflow_changes_everything() {
        let watched: HashSet<PathBuf> = ["/a"].into_iter().map(PathBuf::from).collect();
        let read = event(EventKind::Access(AccessKind::Read), &["/a/file"]);
        assert!(touched(&read, &watched).is_empty());
        let overflow = event(EventKind::Other, &[]).set_flag(Flag::Rescan);
        assert_eq!(touched(&overflow, &watched), vec![PathBuf::from("/a")]);
    }

    #[test]
    fn a_new_file_in_a_shown_folder_is_reported_once_the_burst_settles() {
        let dir = std::env::temp_dir().join(format!("quack-folder-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let (tx, handle) = spawn(move |dirs| seen_tx.send(dirs.dirs).is_ok());
        tx.send(WatchMsg::Show(vec![dir.clone()])).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        for i in 0..5 {
            std::fs::write(dir.join(format!("f{i}")), b"x").unwrap();
        }
        let dirs = seen_rx.recv_timeout(Duration::from_secs(3)).expect("no change reported");
        assert_eq!(dirs, vec![dir.clone()]);
        // One settled burst, not one report per file.
        assert!(seen_rx.recv_timeout(Duration::from_millis(600)).is_err());
        // A folder no longer shown is no longer reported.
        tx.send(WatchMsg::Show(Vec::new())).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(dir.join("late"), b"x").unwrap();
        assert!(seen_rx.recv_timeout(Duration::from_millis(600)).is_err());
        tx.send(WatchMsg::Stop).unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_slow_to_list_is_held_back_by_its_cost() {
        let dir = std::env::temp_dir().join(format!("quack-folder-cost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let (paths_tx, paths_rx) = mpsc::channel();
        let (tx, handle) = spawn(move |changes| {
            if !changes.paths.is_empty() { let _ = paths_tx.send(changes.paths); }
            changes.dirs.is_empty() || seen_tx.send((Instant::now(), changes.dirs)).is_ok()
        });
        tx.send(WatchMsg::Show(vec![dir.clone()])).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(dir.join("a"), b"x").unwrap();
        let (first, _) = seen_rx.recv_timeout(Duration::from_secs(3)).expect("first change");
        paths_rx.try_iter().for_each(drop);
        // Listing it took 200 ms: the next report waits 2 s from the first.
        tx.send(WatchMsg::Listed(dir.clone(), Duration::from_millis(200))).unwrap();
        std::fs::write(dir.join("b"), b"x").unwrap();
        let paths = paths_rx.recv_timeout(Duration::from_secs(1)).expect("size receipts must not wait for a costly listing");
        assert!(paths.contains(&dir.join("b")));
        let (second, dirs) = seen_rx.recv_timeout(Duration::from_secs(10)).expect("held change still comes");
        assert_eq!(dirs, vec![dir.clone()]);
        // Measured from inside the watcher: some slack for a loaded machine.
        assert!(second - first >= Duration::from_millis(1500), "came after {:?}", second - first);
        tx.send(WatchMsg::Stop).unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_shown_folder_removed_and_made_again_is_watched_again() {
        let dir = std::env::temp_dir().join(format!("quack-folder-rewatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (seen_tx, seen_rx) = mpsc::channel();
        let (tx, handle) = spawn(move |dirs| seen_tx.send(dirs.dirs).is_ok());
        tx.send(WatchMsg::Show(vec![dir.clone()])).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        // The removal itself, then the folder found again by the retry.
        let deadline = Instant::now() + RETRY * 3;
        while seen_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok() {}
        std::fs::write(dir.join("after"), b"x").unwrap();
        let dirs = seen_rx.recv_timeout(Duration::from_secs(3)).expect("the folder made again is not watched");
        assert_eq!(dirs, vec![dir.clone()]);
        tx.send(WatchMsg::Stop).unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
