//! Single owner of the size tree. Readers receive at most one level at a time;
//! no filesystem access, shared tree lock or worker join reaches the UI.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{
    mpsc::{self, Receiver, Sender},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use qk_core::{
    sizetree::{read_level, LevelRead, SizeTree},
    DirSize,
};

const READERS: usize = 3;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
// Separate control/results channels: reader senders cannot keep a disconnected
// UI channel alive. Poll results only while IO is actually in flight.
const RESULT_POLL: Duration = Duration::from_millis(10);
const SAVE_EVERY: Duration = Duration::from_secs(60);

pub(super) enum Request {
    Wanted(Vec<PathBuf>),
    Forget(Vec<PathBuf>),
    Touched(super::changes::Changes),
    Stop,
}

#[derive(Clone, Debug)]
enum Kind {
    Read,
    Check(Option<SystemTime>),
    Resolve(super::changes::Changes, Vec<(PathBuf, PathBuf)>),
}

#[derive(Clone, Debug)]
struct Work {
    path: PathBuf,
    root: PathBuf,
    device: Option<u64>,
    kind: Kind,
}

enum Answer {
    Read(LevelRead, Option<u64>, Option<PathBuf>),
    Checked(Option<SystemTime>, Option<u64>, Option<PathBuf>),
    Resolved(super::changes::Changes),
}

struct Flight {
    work: Work,
    valid: bool,
}

struct Sent {
    size: DirSize,
    at: Instant,
}

#[derive(Default)]
struct Coordinator {
    tree: SizeTree,
    dirty: bool,
    wanted: Vec<PathBuf>,
    sent: HashMap<PathBuf, Sent>,
    checks: VecDeque<PathBuf>,
    devices: HashMap<PathBuf, u64>,
    identities: HashMap<PathBuf, PathBuf>,
    changes: VecDeque<super::changes::Changes>,
    flights: [Option<Flight>; READERS],
}

impl Coordinator {
    fn request(&mut self, request: Request) -> bool {
        match request {
            Request::Stop => return false,
            Request::Wanted(wanted) => {
                let mut seen = HashSet::new();
                self.wanted = wanted
                    .into_iter()
                    .filter(|path| seen.insert(path.clone()))
                    .collect();
                self.sent.retain(|path, _| seen.contains(path));
                // Snapshot validation is cheap compared with IO and happens only
                // on a subscription change, never on every frame or read result.
                self.checks.clear();
                let mut checked = HashSet::new();
                for root in &self.wanted {
                    // Even a first read already in flight may predate this
                    // subscription. Unknown roots need a follow-up stamp check.
                    if !self.tree.is_unverified(root) && checked.insert(root.clone()) {
                        self.checks.push_back(root.clone());
                    }
                    for (path, _) in self.tree.dirs_under(root) {
                        if !self.tree.is_unverified(&path) && checked.insert(path.clone()) {
                            self.checks.push_back(path);
                        }
                    }
                }
            }
            Request::Touched(changes) => {
                self.changes.push_back(changes);
            }
            Request::Forget(dirs) => {
                for dir in dirs {
                    self.dirty |= self.tree.get(&dir).is_some();
                    self.tree.forget(&dir);
                    self.devices.retain(|path, _| !path.starts_with(&dir));
                    self.identities.retain(|alias, target| !alias.starts_with(&dir) && !target.starts_with(&dir));
                    // A result captured before forget must never resurrect its
                    // subtree (including an ancestor's old child listing).
                    for flight in self.flights.iter_mut().flatten() {
                        if overlaps(&flight.work.path, &dir) {
                            flight.valid = false;
                        }
                    }
                    self.checks.retain(|path| !path.starts_with(&dir));
                    // Preserve sent snapshots: reload keeps displaying the old
                    // number until the new measurement arrives, with throttling.
                }
            }
        }
        true
    }

    fn invalidate(&mut self, changes: super::changes::Changes) {
        self.dirty |= !changes.paths.is_empty() || !changes.replaced.is_empty();
        // Single invalidation point. Inventory from TaskRequest/ops/
        // journal/actions call-site sweep: run_tasks Op (Copy/Move,
        // Trash/Delete, Restore/Purge, Rename/CreateDir/CreateDirWith,
        // Duplicate/SetAccess, Compress/Extract, CreateFile/Symlink,
        // RenameMany, Action fallback), every UndoAction, WriteImage's
        // unmounted roots and disk mount/unmount/format/check/power-off,
        // Tag/DropTag; custom commands conservatively rescan all known trees
        // on success, partial failure and cancellation;
        // actions::execute_observed after EACH job (actual
        // published output, replaced original, trash, stage cleanup and
        // video blocks after sweep/failure/cancel/Blocks::finish);
        // folder_watch settled paths + overflow/reinstalled roots;
        // IndexEvent::Updated paths + Rescan roots. Paste and drag/drop
        // enter Copy/Move/Extract through Service::run_op, same as menus.
        // All windows share this coordinator; visible subscriptions are united.
        let mut seen = HashSet::new();
        for path in changes.paths {
            if !seen.insert(path.clone()) { continue; }
            self.tree.invalidate(&path);
            // Restore may recreate several missing parents. Rediscover them
            // from the nearest known level instead of losing a deep receipt.
            let containing = path.parent().and_then(|parent| parent.ancestors()
                .find(|ancestor| self.tree.level_mtime(ancestor).is_some())).map(Path::to_path_buf);
            if let Some(dir) = &containing {
                if Some(dir.as_path()) != path.parent() { self.tree.invalidate_level(dir); }
            }
            for flight in self.flights.iter_mut().flatten() {
                if flight.work.path == path || Some(flight.work.path.as_path()) == path.parent()
                    || Some(&flight.work.path) == containing.as_ref() {
                    flight.valid = false;
                }
            }
        }
        // Recursive replacement/overflow must also drop old children.
        self.request(Request::Forget(changes.replaced));
    }

    fn completed(&mut self, slot: usize, answer: Answer) {
        let Some(flight) = self.flights[slot].take() else {
            return;
        };
        let work = flight.work;
        if let Answer::Resolved(changes) = answer {
            // Resolve jobs carry mutation receipts, never stale tree data. They
            // must survive a concurrent manual forget or a root replacement.
            self.invalidate(changes);
            return;
        }
        if !flight.valid {
            // Reads stay pending in SizeTree, but a popped validation has no
            // such marker. Requeue it or an ancestor refresh could silently
            // lose the only check of an independently requested child root.
            if matches!(work.kind, Kind::Check(_))
                && self.wanted.iter().any(|root| work.path.starts_with(root))
            {
                self.checks.push_back(work.path);
            }
            return;
        }
        // An ancestor's read may have removed a child while that child was in
        // flight. Only explicitly requested roots can exist independently.
        if work.path != work.root && self.tree.get(&work.path).is_none() {
            return;
        }
        match answer {
            Answer::Read(read, device, identity) => {
                if let Some(identity) = identity {
                    if identity != work.root {
                        self.identities.insert(work.root.clone(), identity);
                    } else {
                        self.identities.remove(&work.root);
                    }
                }
                if work.path == work.root {
                    if let Some(device) = device {
                        self.devices.insert(work.root, device);
                    }
                }
                self.tree.apply(&work.path, read);
                self.dirty = true;
            }
            Answer::Checked(mtime, device, identity) => {
                if let Some(identity) = identity {
                    if identity != work.root {
                        self.identities.insert(work.root.clone(), identity);
                    } else {
                        self.identities.remove(&work.root);
                    }
                }
                if let Kind::Check(expected) = work.kind {
                    let root = work.path == work.root;
                    let changed_device = root
                        && self
                            .devices
                            .get(&work.root)
                            .zip(device.as_ref())
                            .is_some_and(|(old, new)| old != new);
                    if mtime != expected || changed_device {
                        self.tree.invalidate_level(&work.path);
                        self.dirty = true;
                        if root {
                            // Descendant IO may have captured the old target.
                            // Neither its bytes nor its device may overwrite the
                            // newly verified root, even after the root is reread.
                            for pending in self.flights.iter_mut().flatten() {
                                if pending.work.path.starts_with(&work.root) {
                                    pending.valid = false;
                                }
                            }
                            if changed_device {
                                // Same names/mtimes on a replacement disk do not
                                // identify the same cached children.
                                self.tree.forget(&work.root);
                            }
                        }
                    } else {
                        self.tree.verify_level(&work.path);
                    }
                    if root {
                        if let Some(device) = device {
                            self.devices.insert(work.root, device);
                        }
                    }
                }
            }
            Answer::Resolved(_) => unreachable!(),
        }
    }

    fn change_identities(&self) -> Vec<(PathBuf, PathBuf)> {
        let mut identities = self.identities.clone();
        for root in &self.wanted {
            identities.entry(root.clone()).or_insert_with(|| root.clone());
        }
        identities.into_iter().collect()
    }

    fn next_work(&mut self) -> Option<Work> {
        if let Some(changes) = self.changes.pop_front() {
            return Some(Work { path: PathBuf::new(), root: PathBuf::new(), device: None,
                kind: Kind::Resolve(changes, self.change_identities()) });
        }
        let busy = |path: &Path| self.flights.iter().flatten().any(|f| f.work.path == path);
        // At most three candidates can be occupied. The next three therefore
        // include all available slots without enumerating a whole large tree.
        for root in &self.wanted {
            if let Some(path) = self
                .tree
                .next_reads(std::slice::from_ref(root), READERS * 2)
                .into_iter()
                .find(|p| !busy(p))
            {
                let kind = if self.tree.is_unverified(&path) {
                    Kind::Check(self.tree.level_mtime(&path).flatten())
                } else { Kind::Read };
                return Some(Work {
                    path,
                    device: self.devices.get(root).copied(),
                    root: root.clone(),
                    kind,
                });
            }
        }
        // Do not lose validation for levels already being read: the read may
        // have captured its mtime before this subscription or an external edit.
        for _ in 0..self.checks.len() {
            let path = self.checks.pop_front()?;
            if busy(&path) {
                self.checks.push_back(path);
                continue;
            }
            let Some(mtime) = self.tree.level_mtime(&path) else {
                continue;
            };
            let Some(root) = self
                .wanted
                .iter()
                .find(|root| **root == path)
                .or_else(|| self.wanted.iter().find(|root| path.starts_with(root)))
                .cloned()
            else {
                continue;
            };
            return Some(Work {
                path,
                device: self.devices.get(&root).copied(),
                root,
                kind: Kind::Check(mtime),
            });
        }
        None
    }

    fn publish(&mut self, now: Instant, emit: &mut impl FnMut(PathBuf, DirSize) -> bool) -> bool {
        for path in &self.wanted {
            let size = self.tree.get(path).unwrap_or(DirSize {
                bytes: 0,
                capped: true,
            });
            let ready = self.sent.get(path).is_none_or(|sent| {
                size != sent.size && now.duration_since(sent.at) >= PROGRESS_EVERY
            });
            if ready {
                if !emit(path.clone(), size) {
                    return false;
                }
                self.sent.insert(
                    path.clone(),
                    Sent {
                        size,
                        at: Instant::now(),
                    },
                );
            }
        }
        true
    }

    fn wait_for(&self, now: Instant) -> Option<Duration> {
        let due = self
            .wanted
            .iter()
            .filter_map(|path| {
                let sent = self.sent.get(path)?;
                (self.tree.get(path).is_some_and(|size| size != sent.size))
                    .then(|| PROGRESS_EVERY.saturating_sub(now.duration_since(sent.at)))
            })
            .min();
        if self.flights.iter().any(Option::is_some) {
            Some(due.unwrap_or(RESULT_POLL).min(RESULT_POLL))
        } else {
            due
        }
    }
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Linux setpriority with who=0 targets the calling thread. Priority failures
/// (including ioprio_set denied by a filesystem/container) are best effort.
fn lower_priority() {
    // SAFETY: scalar syscall arguments, no pointers; failures have no side effects
    // on tree correctness and never change another thread's priority.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13); // PROCESS, self, IDLE
    }
}

fn perform(work: &Work) -> Answer {
    match &work.kind {
        Kind::Resolve(changes, identities) => Answer::Resolved(super::changes::resolve(changes.clone(), identities)),
        Kind::Read => {
            let device = work
                .device
                .or_else(|| std::fs::metadata(&work.root).ok().map(|md| md.dev()));
            Answer::Read(read_level(&work.path, device.unwrap_or(u64::MAX)), device,
                (work.path == work.root).then(|| work.root.canonicalize().ok()).flatten())
        }
        Kind::Check(_) => {
            let md = std::fs::metadata(&work.path).ok();
            Answer::Checked(
                md.as_ref().and_then(|md| md.modified().ok()),
                md.as_ref().map(|md| md.dev()),
                (work.path == work.root).then(|| work.root.canonicalize().ok()).flatten(),
            )
        }
    }
}

pub(super) fn run(rx: Receiver<Request>, emit: impl FnMut(PathBuf, DirSize) -> bool, persist: bool) {
    // This function is entered on the size worker, including XDG discovery and
    // disk IO. Tests inject a path instead of changing process-global XDG vars.
    let cache = persist.then(|| cache_path(std::env::var_os("XDG_CACHE_HOME"), std::env::var_os("HOME"))).flatten();
    run_cached(rx, emit, Arc::new(perform), cache, SAVE_EVERY);
}

fn cache_path(xdg: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    xdg.map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| home.map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join(".cache")))
        .map(|p| p.join("quack/dir-sizes.bin"))
}

#[cfg(test)]
fn run_with(
    rx: Receiver<Request>,
    emit: impl FnMut(PathBuf, DirSize) -> bool,
    read: Arc<dyn Fn(&Work) -> Answer + Send + Sync>,
) {
    run_cached(rx, emit, read, None, SAVE_EVERY);
}

struct Persistence {
    path: Option<PathBuf>,
    last_save: Instant,
    every: Duration,
}

impl Persistence {
    fn save(&mut self, coordinator: &mut Coordinator, now: Instant, force: bool) {
        if let Some(path) = &self.path {
            if coordinator.dirty && (force || now.duration_since(self.last_save) >= self.every) {
                // Retry on the next interval after an error. No UI error event:
                // this cache is disposable, and a failed atomic write preserves
                // the previous file. Shutdown always makes one final attempt.
                self.last_save = now;
                if coordinator.tree.save(path).is_ok() { coordinator.dirty = false; }
            }
        }
    }

    fn wait_for(&self, dirty: bool, now: Instant) -> Option<Duration> {
        (dirty && self.path.is_some()).then(|| self.every.saturating_sub(now.duration_since(self.last_save)))
    }
}

fn run_cached(
    rx: Receiver<Request>,
    mut emit: impl FnMut(PathBuf, DirSize) -> bool,
    read: Arc<dyn Fn(&Work) -> Answer + Send + Sync>,
    cache: Option<PathBuf>,
    every: Duration,
) {
    lower_priority();
    let mut coordinator = Coordinator {
        tree: cache.as_ref().and_then(|path| SizeTree::load(path).ok()).unwrap_or_default(),
        ..Coordinator::default()
    };
    let mut persistence = Persistence { path: cache, last_save: Instant::now(), every };
    let (done_tx, done_rx) = mpsc::channel();
    let mut readers = Vec::new();
    let mut queues: Vec<Sender<Work>> = Vec::new();
    for slot in 0..READERS {
        let (tx, jobs) = mpsc::channel::<Work>();
        let done = done_tx.clone();
        let read = Arc::clone(&read);
        readers.push(
            thread::Builder::new()
                .name(format!("quack-size-read-{slot}"))
                .spawn(move || {
                    lower_priority();
                    for work in jobs {
                        if done.send((slot, read(&work))).is_err() {
                            break;
                        }
                    }
                })
                .expect("spawn folder-size reader"),
        );
        queues.push(tx);
    }
    drop(done_tx);
    let mut first = None;
    'running: loop {
        if let Some(request) = first.take() {
            if !coordinator.request(request) {
                break;
            }
        }
        // Bound control draining so even a producer flooding navigation cannot
        // starve completed results or the screen. Forget/Stop are never coalesced.
        for _ in 0..64 {
            match rx.try_recv() {
                Ok(request) => {
                    if !coordinator.request(request) {
                        break 'running;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => break 'running,
            }
        }
        for (slot, answer) in done_rx.try_iter() {
            coordinator.completed(slot, answer);
        }
        // Cache replies precede the dispatch of any validation IO.
        if !coordinator.publish(Instant::now(), &mut emit) {
            if persistence.path.is_none() { break; }
            // The UI can disappear before a writer finishes. Stay alive for
            // mutation receipts until main joins the writers and sends Stop.
            // Clear the subscription so no further callbacks/reads are made.
            // Keep unvalidated aliases: resolve() can discover their targets.
            coordinator.identities = coordinator.change_identities().into_iter().collect();
            coordinator.wanted.clear();
            coordinator.sent.clear();
            coordinator.checks.clear();
        }
        for (slot, queue) in queues.iter().enumerate() {
            if coordinator.flights[slot].is_none() {
                if let Some(work) = coordinator.next_work() {
                    coordinator.flights[slot] = Some(Flight {
                        work: work.clone(),
                        valid: true,
                    });
                    if queue.send(work).is_err() {
                        break 'running;
                    }
                }
            }
        }
        let now = Instant::now();
        persistence.save(&mut coordinator, now, false);
        let wait = match (coordinator.wait_for(now), persistence.wait_for(coordinator.dirty, now)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // While readers are active, wait on their results rather than sleeping
        // on the control queue. Control is still drained at least every 10 ms,
        // but fast levels no longer each pay that polling interval.
        if coordinator.flights.iter().any(Option::is_some) {
            match done_rx.recv_timeout(wait.unwrap_or(RESULT_POLL).min(RESULT_POLL)) {
                Ok((slot, answer)) => coordinator.completed(slot, answer),
                Err(mpsc::RecvTimeoutError::Timeout) => {},
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            continue;
        }
        match wait {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(request) => first = Some(request),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(request) => first = Some(request),
                Err(_) => break,
            },
        }
    }
    // No callbacks once stopped. Pending IO may finish, but joining happens in
    // main's shutdown thread after eframe leaves, never in Service::drop/UI.
    drop(queues);
    for reader in readers {
        let _ = reader.join();
    }
    // Include completed levels and mutation receipts even on Stop/disconnect.
    // No callbacks after Stop, and no UI thread IO or joins.
    for (slot, answer) in done_rx.try_iter() { coordinator.completed(slot, answer); }
    for request in rx.try_iter() {
        if matches!(request, Request::Touched(_) | Request::Forget(_)) {
            coordinator.request(request);
        }
    }
    while let Some(changes) = coordinator.changes.pop_front() {
        coordinator.invalidate(super::changes::resolve(changes, &coordinator.change_identities()));
    }
    persistence.save(&mut coordinator, Instant::now(), true);
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn sizes_progress_is_a_lower_bound_before_the_exact_total() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("own"), [0; 7]).unwrap();
        std::fs::create_dir(tmp.path().join("child")).unwrap();
        std::fs::write(tmp.path().join("child/file"), [0; 11]).unwrap();
        let (tx, rx) = mpsc::channel();
        let (events, answers) = mpsc::channel();
        let worker =
            std::thread::spawn(move || run_with(rx, |path, size| events.send((path, size)).is_ok(), Arc::new(perform)));
        tx.send(Request::Wanted(vec![tmp.path().to_path_buf()]))
            .unwrap();
        let (_, first) = answers.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(tx);
        worker.join().unwrap();
        assert!(
            first.capped,
            "the first event must be a lower bound, got {first:?}"
        );
        assert!(first.bytes <= 18);
    }
}

#[cfg(test)]
mod coordinator_tests {
    use super::*;
    use std::fs;

    const DEADLINE: Duration = Duration::from_secs(15);

    type Probe = Receiver<(Work, Sender<()>)>;
    struct Harness {
        tx: Option<Sender<Request>>,
        events: Receiver<(PathBuf, DirSize, Instant)>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl Harness {
        fn new(read: Arc<dyn Fn(&Work) -> Answer + Send + Sync>) -> Self {
            let (tx, rx) = mpsc::channel();
            let (events, answers) = mpsc::channel();
            let worker = thread::spawn(move || {
                run_with(
                    rx,
                    |path, size| events.send((path, size, Instant::now())).is_ok(),
                    read,
                )
            });
            Self {
                tx: Some(tx),
                events: answers,
                worker: Some(worker),
            }
        }

        fn real() -> Self {
            Self::new(Arc::new(perform))
        }

        fn controlled() -> (Self, Probe) {
            let (tx, rx) = mpsc::channel();
            let harness = Self::new(Arc::new(move |work| {
                let (release, wait) = mpsc::channel();
                if tx.send((work.clone(), release)).is_ok() {
                    // Dropping a permit also releases it, including unwinding.
                    let _ = wait.recv_timeout(DEADLINE);
                }
                perform(work)
            }));
            (harness, rx)
        }

        fn send(&self, request: Request) {
            self.tx.as_ref().unwrap().send(request).unwrap();
        }
        fn wanted(&self, paths: &[PathBuf]) {
            self.send(Request::Wanted(paths.to_vec()));
        }
        fn event(&self) -> (PathBuf, DirSize, Instant) {
            self.events
                .recv_timeout(DEADLINE)
                .expect("size event before deadline")
        }
        fn exact(&self, path: &Path) -> DirSize {
            let deadline = Instant::now() + DEADLINE;
            loop {
                let (got, size, _) = self
                    .events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                assert_eq!(got, path, "only requested roots may emit events");
                if !size.capped {
                    return size;
                }
            }
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            // Test cleanup must exercise disconnected control, not rely on a
            // live sender owned by a reader to terminate the coordinator.
            drop(self.tx.take());
            if let Some(worker) = self.worker.take() {
                worker.join().unwrap();
            }
        }
    }

    fn fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("a")).unwrap();
        fs::create_dir(tmp.path().join("b")).unwrap();
        fs::write(tmp.path().join("own"), [0; 7]).unwrap();
        fs::write(tmp.path().join("a/data"), [0; 11]).unwrap();
        fs::write(tmp.path().join("b/data"), [0; 13]).unwrap();
        tmp
    }

    #[test]
    fn sizes_large_tmpfs_folder_finishes_exactly_above_200k_entries() {
        let tmp = tempfile::tempdir_in("/dev/shm").unwrap();
        const ENTRIES: u64 = 200_007;
        let mut expected = 0;
        for i in 0..ENTRIES {
            let len = i % 11;
            fs::File::create(tmp.path().join(i.to_string()))
                .unwrap()
                .set_len(len)
                .unwrap();
            expected += len;
        }
        let h = Harness::real();
        h.wanted(&[tmp.path().to_path_buf()]);
        assert_eq!(
            h.exact(tmp.path()),
            DirSize {
                bytes: expected,
                capped: false
            }
        );
    }

    #[test]
    fn sizes_latest_screen_precedes_the_old_subtree_and_never_emits_old_roots() {
        let old = fixture();
        fs::create_dir(old.path().join("c")).unwrap();
        let new = tempfile::tempdir().unwrap();
        fs::write(new.path().join("new"), [0; 19]).unwrap();
        let (h, probe) = Harness::controlled();
        h.wanted(&[old.path().to_path_buf()]);
        let (root, release) = probe.recv_timeout(DEADLINE).unwrap();
        assert_eq!(root.path, old.path());
        release.send(()).unwrap();
        let (_, a) = probe.recv_timeout(DEADLINE).unwrap();
        let (_, b) = probe.recv_timeout(DEADLINE).unwrap();
        let (_, c) = probe.recv_timeout(DEADLINE).unwrap();
        // All readers are occupied. As soon as one finishes, the new screen
        // must take its slot before old validation or any old descendants.
        h.wanted(&[new.path().to_path_buf()]);
        a.send(()).unwrap();
        let (work, permit) = probe.recv_timeout(DEADLINE).unwrap();
        assert_eq!(work.path, new.path());
        loop {
            let (path, _, _) = h.event();
            if path == new.path() {
                break;
            }
            assert_eq!(path, old.path()); // Events queued before navigation.
        }
        permit.send(()).unwrap();
        b.send(()).unwrap();
        c.send(()).unwrap();
        assert_eq!(h.exact(new.path()).bytes, 19);
    }

    #[test]
    fn sizes_revisit_replies_from_cache_before_blocked_mtime_checks() {
        let tmp = fixture();
        let root = tmp.path().to_path_buf();
        let (trace, reads) = mpsc::channel();
        let (check, checks) = mpsc::channel();
        let h = Harness::new(Arc::new(move |work| {
            match work.kind {
                Kind::Read => {
                    trace.send(work.path.clone()).unwrap();
                }
                Kind::Check(_) => {
                    let (permit, wait) = mpsc::channel();
                    check.send(permit).unwrap();
                    let _ = wait.recv_timeout(DEADLINE);
                }
                Kind::Resolve(..) => {}
            }
            perform(work)
        }));
        h.wanted(std::slice::from_ref(&root));
        assert_eq!(h.exact(&root).bytes, 31);
        assert_eq!(reads.try_iter().count(), 3);
        h.wanted(&[]);
        h.wanted(std::slice::from_ref(&root));
        // If validation were on the coordinator, this reply would deadlock
        // behind the blocked check. No wall-time performance threshold needed.
        assert_eq!(
            h.event().1,
            DirSize {
                bytes: 31,
                capped: false
            }
        );
        let permits: Vec<_> = (0..3)
            .map(|_| checks.recv_timeout(DEADLINE).unwrap())
            .collect();
        assert!(
            reads.try_recv().is_err(),
            "a cache hit must not reread any level"
        );
        for permit in permits {
            permit.send(()).unwrap();
        }
    }

    #[test]
    fn sizes_mtime_change_rereads_only_the_changed_subfolder() {
        let tmp = fixture();
        let root = tmp.path().to_path_buf();
        let child = root.join("a");
        let (trace, reads) = mpsc::channel();
        let h = Harness::new(Arc::new(move |work| {
            if matches!(work.kind, Kind::Read) {
                trace.send(work.path.clone()).unwrap();
            }
            perform(work)
        }));
        h.wanted(std::slice::from_ref(&root));
        assert_eq!(h.exact(&root).bytes, 31);
        assert_eq!(reads.try_iter().count(), 3);
        fs::write(child.join("added"), [0; 17]).unwrap();
        // Force a distinct mtime without sleeps or filesystem clock granularity.
        fs::File::open(&child)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
            .unwrap();
        h.wanted(&[]);
        h.wanted(std::slice::from_ref(&root));
        assert_eq!(
            h.event().1,
            DirSize {
                bytes: 31,
                capped: false
            }
        );
        assert_eq!(
            h.exact(&root),
            DirSize {
                bytes: 48,
                capped: false
            }
        );
        assert_eq!(reads.try_iter().collect::<Vec<_>>(), vec![child]);
    }

    #[test]
    fn sizes_progress_is_throttled_and_each_partial_value_is_a_lower_bound() {
        let tmp = fixture();
        let root = tmp.path().to_path_buf();
        let (h, probe) = Harness::controlled();
        h.wanted(std::slice::from_ref(&root));
        let (_, permit) = probe.recv_timeout(DEADLINE).unwrap();
        let (_, first, at) = h.event();
        assert_eq!(
            first,
            DirSize {
                bytes: 0,
                capped: true
            }
        );
        permit.send(()).unwrap();
        let mut leaves = Vec::new();
        while leaves.len() < 2 {
            let (work, permit) = probe.recv_timeout(DEADLINE).unwrap();
            match work.kind {
                Kind::Read => leaves.push(permit),
                Kind::Check(_) => {
                    permit.send(()).unwrap();
                }
                Kind::Resolve(..) => { permit.send(()).unwrap(); }
            }
        }
        // Hold the leaves until a meaningful partial measurement is published.
        let (path, partial, partial_at) = h.event();
        assert_eq!(path, root);
        assert_eq!(
            partial,
            DirSize {
                bytes: 7,
                capped: true
            }
        );
        assert!(partial_at.duration_since(at) >= PROGRESS_EVERY);
        for permit in leaves {
            permit.send(()).unwrap();
        }
        let (path, final_size, final_at) = h.event();
        assert_eq!(path, root);
        assert_eq!(
            final_size,
            DirSize {
                bytes: 31,
                capped: false
            }
        );
        assert!(final_at.duration_since(partial_at) >= PROGRESS_EVERY);
        assert!(
            h.events.try_recv().is_err(),
            "unchanged values must not repeat"
        );
    }

    #[test]
    fn sizes_forget_discards_a_result_captured_before_manual_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::write(root.join("file"), [0; 5]).unwrap();
        let (ready, results) = mpsc::channel();
        let h = Harness::new(Arc::new(move |work| {
            // Capture IO before the gate, so the old result is really stale.
            let answer = perform(work);
            let (permit, wait) = mpsc::channel();
            ready.send((work.path.clone(), permit)).unwrap();
            let _ = wait.recv_timeout(DEADLINE);
            answer
        }));
        h.wanted(std::slice::from_ref(&root));
        let (_, old) = results.recv_timeout(DEADLINE).unwrap();
        fs::write(root.join("file"), [0; 23]).unwrap();
        h.send(Request::Forget(vec![root.clone()]));
        old.send(()).unwrap();
        let (path, fresh) = results.recv_timeout(DEADLINE).unwrap();
        assert_eq!(path, root);
        fresh.send(()).unwrap();
        assert_eq!(h.exact(&root).bytes, 23);
    }

    #[test]
    fn sizes_closed_control_channel_joins_readers_and_stops_events() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, probe) = Harness::controlled();
        h.wanted(&[tmp.path().to_path_buf()]);
        let (_, permit) = probe.recv_timeout(DEADLINE).unwrap();
        h.event(); // Initial lower bound.
        drop(h.tx.take());
        permit.send(()).unwrap();
        h.worker.take().unwrap().join().unwrap();
        assert!(h.events.try_recv().is_err());
        assert!(
            probe.recv_timeout(DEADLINE).is_err(),
            "all three readers have exited"
        );
    }

    #[test]
    fn sizes_revisit_during_the_first_read_checks_an_unknown_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        fs::write(root.join("old"), [0; 5]).unwrap();
        let first = std::sync::atomic::AtomicBool::new(true);
        let (blocked, gate) = mpsc::channel();
        let h = Harness::new(Arc::new(move |work| {
            let answer = perform(work);
            if matches!(work.kind, Kind::Read)
                && first.swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                let (permit, wait) = mpsc::channel();
                blocked.send(permit).unwrap();
                let _ = wait.recv_timeout(DEADLINE);
            }
            answer
        }));
        h.wanted(std::slice::from_ref(&root));
        let permit = gate.recv_timeout(DEADLINE).unwrap();
        fs::write(root.join("new"), [0; 23]).unwrap();
        fs::File::open(&root)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(300))
            .unwrap();
        h.wanted(&[]);
        h.wanted(std::slice::from_ref(&root));
        permit.send(()).unwrap();
        let deadline = Instant::now() + DEADLINE;
        loop {
            let (_, size, _) = h
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if size
                == (DirSize {
                    bytes: 28,
                    capped: false,
                })
            {
                break;
            }
        }
    }

    #[test]
    fn sizes_revisit_during_a_read_still_checks_its_new_stamp() {
        let tmp = fixture();
        let root = tmp.path().to_path_buf();
        let child = root.join("a");
        let counted = child.clone();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let (blocked, gate) = mpsc::channel();
        let h = Harness::new(Arc::new(move |work| {
            let answer = perform(work);
            if matches!(work.kind, Kind::Read) && work.path == counted {
                let call = calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if call == 1 {
                    let (permit, wait) = mpsc::channel();
                    blocked.send(permit).unwrap();
                    let _ = wait.recv_timeout(DEADLINE);
                }
            }
            answer
        }));
        h.wanted(std::slice::from_ref(&root));
        assert_eq!(h.exact(&root).bytes, 31);
        fs::write(child.join("added"), [0; 17]).unwrap();
        fs::File::open(&child)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
            .unwrap();
        h.wanted(&[]);
        h.wanted(std::slice::from_ref(&root));
        let permit = gate.recv_timeout(DEADLINE).unwrap();
        // This is newer than the blocked read's metadata and file listing.
        fs::write(child.join("later"), [0; 19]).unwrap();
        fs::File::open(&child)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(200))
            .unwrap();
        h.wanted(&[]);
        h.wanted(std::slice::from_ref(&root));
        permit.send(()).unwrap();
        let deadline = Instant::now() + DEADLINE;
        loop {
            let (_, size, _) = h
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if size
                == (DirSize {
                    bytes: 67,
                    capped: false,
                })
            {
                break;
            }
        }
    }

    #[test]
    fn sizes_old_child_cannot_restore_the_device_after_a_root_switch() {
        use std::os::unix::fs::symlink;
        let links = tempfile::tempdir().unwrap();
        let before = tempfile::tempdir_in("/tmp").unwrap();
        let after = tempfile::tempdir_in("/dev/shm").unwrap();
        let root = links.path().join("root");
        for (dir, bytes, stamp) in [(before.path(), 5, 100), (after.path(), 29, 200)] {
            fs::create_dir_all(dir.join("child/grand")).unwrap();
            fs::write(dir.join("child/grand/data"), vec![0; bytes]).unwrap();
            for path in [
                dir.to_path_buf(),
                dir.join("child"),
                dir.join("child/grand"),
            ] {
                fs::File::open(path)
                    .unwrap()
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(stamp))
                    .unwrap();
            }
        }
        assert_ne!(
            fs::metadata(before.path()).unwrap().dev(),
            fs::metadata(after.path()).unwrap().dev()
        );
        symlink(before.path(), &root).unwrap();
        let captured_child = root.join("child");
        let measured_root = root.clone();
        let first = std::sync::atomic::AtomicBool::new(true);
        let (blocked, gate) = mpsc::channel();
        let (reread, roots) = mpsc::channel();
        let h = Harness::new(Arc::new(move |work| {
            let answer = perform(work);
            if matches!(work.kind, Kind::Read) {
                if work.path == measured_root {
                    reread.send(()).unwrap();
                }
                if work.path == captured_child
                    && first.swap(false, std::sync::atomic::Ordering::Relaxed)
                {
                    let (permit, wait) = mpsc::channel();
                    blocked.send(permit).unwrap();
                    let _ = wait.recv_timeout(DEADLINE);
                }
            }
            answer
        }));
        h.wanted(std::slice::from_ref(&root));
        let permit = gate.recv_timeout(DEADLINE).unwrap();
        roots.recv_timeout(DEADLINE).unwrap(); // Initial root read, D1.
        fs::remove_file(&root).unwrap();
        symlink(after.path(), &root).unwrap();
        h.wanted(&[]);
        h.wanted(std::slice::from_ref(&root));
        roots.recv_timeout(DEADLINE).unwrap(); // Root reread has captured D2.
        permit.send(()).unwrap();
        let deadline = Instant::now() + DEADLINE;
        loop {
            let (_, size, _) = h
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if size
                == (DirSize {
                    bytes: 29,
                    capped: false,
                })
            {
                break;
            }
        }
    }

    #[test]
    fn sizes_overlapping_root_link_refreshes_its_own_device() {
        use std::os::unix::fs::symlink;
        let parent = tempfile::tempdir().unwrap();
        let before = tempfile::tempdir_in("/tmp").unwrap();
        let after = tempfile::tempdir_in("/dev/shm").unwrap();
        assert_ne!(
            fs::metadata(before.path()).unwrap().dev(),
            fs::metadata(after.path()).unwrap().dev()
        );
        fs::create_dir(before.path().join("child")).unwrap();
        fs::write(before.path().join("child/data"), [0; 5]).unwrap();
        fs::create_dir(after.path().join("child")).unwrap();
        fs::write(after.path().join("child/data"), [0; 29]).unwrap();
        fs::File::open(before.path())
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
            .unwrap();
        fs::File::open(after.path())
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(200))
            .unwrap();
        let link = parent.path().join("link");
        symlink(before.path(), &link).unwrap();
        let h = Harness::real();
        let roots = [parent.path().to_path_buf(), link.clone()];
        h.wanted(&roots);
        let deadline = Instant::now() + DEADLINE;
        loop {
            let (path, size, _) = h
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if path == link && !size.capped {
                assert_eq!(size.bytes, 5);
                break;
            }
        }
        fs::remove_file(&link).unwrap();
        symlink(after.path(), &link).unwrap();
        h.wanted(&[]);
        h.wanted(&roots);
        let deadline = Instant::now() + DEADLINE;
        loop {
            let (path, size, _) = h
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if path == link
                && size
                    == (DirSize {
                        bytes: 29,
                        capped: false,
                    })
            {
                break;
            }
            if path == parent.path() && !size.capped {
                assert_eq!(size.bytes, 0);
            }
        }
    }

    #[test]
    fn sizes_readers_have_low_cpu_and_idle_io_priority() {
        let tmp = fixture();
        let roots = [
            tmp.path().to_path_buf(),
            tmp.path().join("a"),
            tmp.path().join("b"),
        ];
        let (tx, priorities) = mpsc::channel();
        let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(READERS));
        let h = Harness::new(Arc::new(move |work| {
            // Hold the first READERS invocations together so one fast reader
            // cannot finish and pick up another root before the others start.
            if entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < READERS {
                barrier.wait();
            }
            // SAFETY: priority syscalls only read scalar state of this thread.
            let priority = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
            // SAFETY: ioprio_get only reads scalar IO priority state of this thread.
            let io = unsafe { libc::syscall(libc::SYS_ioprio_get, 1, 0) };
            tx.send((thread::current().id(), priority, io)).unwrap();
            perform(work)
        }));
        h.wanted(&roots);
        let first: Vec<_> = (0..3)
            .map(|_| priorities.recv_timeout(DEADLINE).unwrap())
            .collect();
        let threads: HashSet<_> = first.iter().map(|(id, _, _)| *id).collect();
        assert_eq!(
            threads.len(),
            READERS,
            "all three independent readers must run"
        );
        for (_, priority, io) in first {
            assert!(priority >= 10);
            // Some sandboxes deny ioprio; this is explicitly best effort.
            assert!(io < 0 || io >> 13 == 3);
        }
    }
}

#[cfg(test)]
mod invalidation_tests;

#[cfg(test)]
mod persistence_tests;

#[cfg(test)]
mod latency_tests {
    use super::*;

    #[test]
    #[ignore = "isolated latency regression; run explicitly outside loaded suite"]
    fn sizes_reader_completion_does_not_pay_poll_interval_per_level() {
        let (tx, rx) = mpsc::channel();
        let (events, answers) = mpsc::channel();
        let root = PathBuf::from("/quack-size-latency");
        let base_depth = root.components().count();
        let worker = thread::spawn(move || run_with(rx,
            |_, size| events.send(size).is_ok(),
            Arc::new(move |work| {
                let depth = work.path.components().count() - base_depth;
                Answer::Read(LevelRead {
                    mtime: None,
                    own_bytes: 1,
                    subdirs: if depth < 255 { vec![work.path.join("child")] } else { vec![] },
                    unreadable: false,
                }, Some(0), None)
            })));
        let started = Instant::now();
        tx.send(Request::Wanted(vec![root])).unwrap();
        let deadline = started + Duration::from_secs(1);
        let mut finished = false;
        while let Ok(size) = answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            if !size.capped {
                assert_eq!(size.bytes, 256);
                finished = true;
                break;
            }
        }
        drop(tx);
        worker.join().unwrap();
        assert!(finished, "256 immediate levels must not each pay the 10 ms control poll");
        eprintln!("reader_latency_ms={}", started.elapsed().as_millis());
    }
}
