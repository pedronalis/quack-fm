use super::*;
use crate::journal::Journal;
use crate::service::{ServiceEvent, SizeInvalidator, TaskRequest, run_tasks};
use qk_core::{
    ConflictPolicy, OpRequest, TrashDirs,
    actions::{Action, Format, Tools},
};
use std::fs;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

const DEADLINE: Duration = Duration::from_secs(4);

struct Fixture {
    _tmp: tempfile::TempDir,
    grand: PathBuf,
    other: PathBuf,
    source: PathBuf,
    trash: TrashDirs,
    sizes: Sender<Request>,
    tasks: Sender<TaskRequest>,
    events: Receiver<ServiceEvent>,
    values: Receiver<(PathBuf, DirSize)>,
    reads: Arc<Mutex<Vec<PathBuf>>>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let grand = tmp.path().join("grand");
        let other = tmp.path().join("other");
        for dir in [
            grand.join("parent/deep"),
            grand.join("untouched/deeper"),
            other.join("parent/deep"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(grand.join("parent/deep/file"), [0; 5]).unwrap();
        fs::write(grand.join("untouched/deeper/sentinel"), [0; 11]).unwrap();
        fs::write(other.join("parent/deep/baseline"), [0; 13]).unwrap();
        let source = tmp.path().join("input");
        fs::write(&source, [0; 7]).unwrap();
        let trash = TrashDirs::at(tmp.path().join("Trash"));
        let (sizes, requests) = mpsc::channel();
        let (values, values_rx) = mpsc::channel();
        let reads = Arc::new(Mutex::new(Vec::new()));
        let observed = reads.clone();
        let size_worker = thread::spawn(move || {
            run_with(
                requests,
                |p, s| values.send((p, s)).is_ok(),
                Arc::new(move |work| {
                    if matches!(work.kind, Kind::Read) {
                        observed.lock().unwrap().push(work.path.clone());
                    }
                    perform(work)
                }),
            )
        });
        let (tasks, requests) = mpsc::channel();
        let (events, event_rx) = mpsc::channel();
        let task_trash = trash.clone();
        let invalidator = SizeInvalidator(sizes.clone());
        let worker = thread::spawn(move || {
            run_tasks(
                requests,
                events,
                egui::Context::default(),
                Journal::memory(),
                task_trash,
                invalidator,
            )
        });
        let fx = Self {
            _tmp: tmp,
            grand,
            other,
            source,
            trash,
            sizes,
            tasks,
            events: event_rx,
            values: values_rx,
            reads,
            workers: vec![worker, size_worker],
        };
        fx.sizes
            .send(Request::Wanted(vec![fx.grand.clone(), fx.other.clone()]))
            .unwrap();
        fx.totals(&[(fx.grand.clone(), 16), (fx.other.clone(), 13)]);
        fx.reads.lock().unwrap().clear();
        fx
    }

    fn op(&self, request: OpRequest) {
        self.tasks.send(task(request)).unwrap();
        loop {
            if let ServiceEvent::OpFinished { result, .. } =
                self.events.recv_timeout(DEADLINE).unwrap()
            {
                let outcome = result.unwrap();
                assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
                assert!(outcome.completed > 0);
                break;
            }
        }
    }

    fn totals(&self, expected: &[(PathBuf, u64)]) {
        let mut pending: HashMap<_, _> = expected.iter().cloned().collect();
        let deadline = Instant::now() + DEADLINE;
        while !pending.is_empty() {
            let (path, size) = self
                .values
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| {
                    panic!(
                        "missing exact totals: {pending:?}; reads: {:?}",
                        self.reads.lock().unwrap()
                    )
                });
            if !size.capped && pending.get(&path) == Some(&size.bytes) {
                pending.remove(&path);
            }
        }
    }

    fn localized(&self) {
        let reads = self.reads.lock().unwrap();
        assert!(!reads.is_empty(), "must observe actual rereads");
        assert!(reads.len() < 8, "reread the entire tree: {reads:?}");
        assert!(
            !reads
                .iter()
                .any(|p| p.starts_with(self.grand.join("untouched"))),
            "unrelated subtree reread: {reads:?}"
        );
        assert!(
            !reads.contains(&self.grand),
            "only descendants changed: {reads:?}"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.sizes.send(Request::Stop).ok();
        // Release the serial worker without retaining a live sender.
        let (replacement, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.tasks, replacement));
        for worker in self.workers.drain(..) {
            worker.join().unwrap();
        }
    }
}

fn task(request: OpRequest) -> TaskRequest {
    TaskRequest::Op {
        id: 1,
        request,
        policy: ConflictPolicy::Replace,
        verify: Arc::new(AtomicBool::new(false)),
        cancel: Arc::new(AtomicBool::new(false)),
    }
}

#[test]
fn sizes_invalidate_copy_updates_grandparent_locally() {
    let fx = Fixture::new();
    fx.op(OpRequest::Copy {
        sources: vec![fx.source.clone()],
        dest_dir: fx.grand.join("parent/deep"),
    });
    fx.totals(&[(fx.grand.clone(), 23)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_move_updates_both_grandparents_locally() {
    let fx = Fixture::new();
    fx.op(OpRequest::Move {
        sources: vec![fx.grand.join("parent/deep/file")],
        dest_dir: fx.other.join("parent/deep"),
    });
    fx.totals(&[(fx.grand.clone(), 11), (fx.other.clone(), 18)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_trash_updates_grandparent_locally() {
    let fx = Fixture::new();
    fx.op(OpRequest::Trash {
        paths: vec![fx.grand.join("parent/deep/file")],
    });
    fx.totals(&[(fx.grand.clone(), 11)]);
    assert_eq!(qk_core::trash::list_trash_in(&fx.trash).len(), 1);
    fx.localized();
}

#[test]
fn sizes_invalidate_undo_updates_both_grandparents_locally() {
    let fx = Fixture::new();
    fx.op(OpRequest::Move {
        sources: vec![fx.grand.join("parent/deep/file")],
        dest_dir: fx.other.join("parent/deep"),
    });
    fx.totals(&[(fx.grand.clone(), 11), (fx.other.clone(), 18)]);
    fx.reads.lock().unwrap().clear();
    fx.tasks.send(TaskRequest::Undo).unwrap();
    loop {
        if matches!(
            fx.events.recv_timeout(DEADLINE).unwrap(),
            ServiceEvent::Undone(Ok(0))
        ) {
            break;
        }
    }
    fx.totals(&[(fx.grand.clone(), 16), (fx.other.clone(), 13)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_rename_replacement_updates_grandparent_locally() {
    let fx = Fixture::new();
    // Replacing a larger entry makes rename observable in its grandparent.
    fx.op(OpRequest::Rename {
        from: fx.source.clone(),
        to: fx.grand.join("parent/deep/file"),
    });
    fx.totals(&[(fx.grand.clone(), 18)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_quick_action_fake_program_updates_grandparent_locally() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let input = fx.grand.join("parent/deep/photo.png");
    fx.op(OpRequest::Copy {
        sources: vec![fx.source.clone()],
        dest_dir: fx.grand.join("parent/deep"),
    });
    fx.totals(&[(fx.grand.clone(), 23)]);
    fs::rename(fx.grand.join("parent/deep/input"), &input).unwrap();
    let program = fx._tmp.path().join("fake-magick");
    fs::write(
        &program,
        "#!/bin/sh\nfor arg do out=$arg; done\nprintf '123456789' > \"$out\"\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let (tx, rx) = mpsc::channel();
    let tasks = fx.tasks.clone();
    let trash = fx.trash.clone();
    let (events, results) = mpsc::channel();
    let invalidator = SizeInvalidator(fx.sizes.clone());
    let worker = thread::spawn(move || {
        crate::actions::run(
            rx,
            tasks,
            events,
            egui::Context::default(),
            || Tools {
                magick: program.clone(),
                ..Tools::system()
            },
            |_| false,
            trash,
            invalidator,
        )
    });
    fx.reads.lock().unwrap().clear();
    tx.send(task(OpRequest::Action {
        action: Action::To(Format::Webp),
        inputs: vec![input],
    }))
    .unwrap();
    loop {
        if let ServiceEvent::OpFinished { result, .. } = results.recv_timeout(DEADLINE).unwrap() {
            assert_eq!(result.unwrap().completed, 1);
            break;
        }
    }
    drop(tx);
    worker.join().unwrap();
    fx.totals(&[(fx.grand.clone(), 32)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_directory_replacement_drops_old_descendants() {
    let fx = Fixture::new();
    let donor = fx._tmp.path().join("donor/deep");
    fs::create_dir_all(donor.join("nested")).unwrap();
    fs::write(donor.join("nested/new"), [0; 29]).unwrap();
    fx.op(OpRequest::Copy {
        sources: vec![donor],
        dest_dir: fx.grand.join("parent"),
    });
    fx.totals(&[(fx.grand.clone(), 40)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_restore_after_trash_undo_updates_grandparent() {
    let fx = Fixture::new();
    fx.op(OpRequest::Trash {
        paths: vec![fx.grand.join("parent/deep/file")],
    });
    fx.totals(&[(fx.grand.clone(), 11)]);
    let info_files = qk_core::trash::list_trash_in(&fx.trash)
        .iter()
        .map(|e| e.info_file.clone())
        .collect();
    fx.op(OpRequest::Restore { info_files });
    fx.totals(&[(fx.grand.clone(), 16)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_symlink_root_observes_physical_path_edits() {
    let fx = Fixture::new();
    let alias = fx._tmp.path().join("alias");
    std::os::unix::fs::symlink(&fx.grand, &alias).unwrap();
    fx.sizes.send(Request::Wanted(vec![alias.clone()])).unwrap();
    fx.totals(&[(alias.clone(), 16)]);
    fx.reads.lock().unwrap().clear();
    fx.op(OpRequest::Copy {
        sources: vec![fx.source.clone()],
        dest_dir: fx.grand.join("parent/deep"),
    });
    fx.totals(&[(alias, 23)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_folder_watch_reports_in_place_size_changes() {
    let fx = Fixture::new();
    let sizes = crate::service::SizeInvalidator(fx.sizes.clone());
    let (seen, received) = mpsc::channel();
    let (watch, worker) = crate::folder_watch::spawn(move |changes| {
        sizes.changed(changes.paths.clone());
        sizes.rescan(changes.replaced);
        sizes.rescan(changes.rescan);
        seen.send(changes.paths).is_ok()
    });
    let dir = fx.grand.join("parent/deep");
    watch
        .send(crate::folder_watch::WatchMsg::Show(vec![dir.clone()]))
        .unwrap();
    // Inject the same notify event as the OS; deterministic even under load.
    fs::write(dir.join("file"), [0; 19]).unwrap();
    let event = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Data(
        notify::event::DataChange::Any,
    )))
    .add_path(dir.join("file"));
    watch
        .send(crate::folder_watch::WatchMsg::Fs(Ok(event)))
        .unwrap();
    assert!(
        received
            .recv_timeout(DEADLINE)
            .unwrap()
            .contains(&dir.join("file"))
    );
    fx.totals(&[(fx.grand.clone(), 30)]);
    watch.send(crate::folder_watch::WatchMsg::Stop).unwrap();
    worker.join().unwrap();
    fx.localized();
}

#[test]
fn sizes_invalidate_rescan_forgets_only_the_affected_root() {
    let fx = Fixture::new();
    fs::write(fx.grand.join("parent/deep/file"), [0; 31]).unwrap();
    SizeInvalidator(fx.sizes.clone()).rescan(vec![fx.grand.clone()]);
    fx.totals(&[(fx.grand.clone(), 42)]);
    let reads = fx.reads.lock().unwrap();
    assert!(reads.contains(&fx.grand));
    assert!(
        !reads.iter().any(|p| p.starts_with(&fx.other)),
        "unaffected root reread: {reads:?}"
    );
}

#[test]
fn sizes_invalidate_restoring_into_recreated_ancestors_discovers_new_levels() {
    let fx = Fixture::new();
    fx.op(OpRequest::Trash {
        paths: vec![fx.grand.join("parent/deep/file")],
    });
    fx.totals(&[(fx.grand.clone(), 11)]);
    fx.op(OpRequest::Delete {
        paths: vec![fx.grand.join("parent/deep")],
    });
    // Barrier through an intermediate total change (the removed dir is empty).
    fx.op(OpRequest::Copy {
        sources: vec![fx.source.clone()],
        dest_dir: fx.grand.join("parent"),
    });
    fx.totals(&[(fx.grand.clone(), 18)]);
    let info_files = qk_core::trash::list_trash_in(&fx.trash)
        .iter()
        .map(|e| e.info_file.clone())
        .collect();
    fx.op(OpRequest::Restore { info_files });
    fx.totals(&[(fx.grand.clone(), 23)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_quick_action_publishes_each_job_before_batch_ends() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let dir = fx.grand.join("parent/deep");
    let first = dir.join("first.png");
    let second = dir.join("second.png");
    fs::write(&first, [0; 7]).unwrap();
    fs::write(&second, [0; 7]).unwrap();
    SizeInvalidator(fx.sizes.clone()).changed(vec![first.clone(), second.clone()]);
    fx.totals(&[(fx.grand.clone(), 30)]);
    let permit = fx._tmp.path().join("release");
    let program = fx._tmp.path().join("fake-magick");
    // The second job cannot finish until the first job's size has been observed.
    let script = format!(
        "#!/bin/sh\ncase $(readlink .entrada/0.png) in */second.png) n=0; while ! test -f '{}'; do n=$((n+1)); test $n -lt 300 || exit 1; sleep .02; done;; esac\nfor arg do out=$arg; done\nprintf '123456789' > \"$out\"\n",
        permit.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let (tx, rx) = mpsc::channel();
    let (events, results) = mpsc::channel();
    let (tasks, trash, invalidator) = (
        fx.tasks.clone(),
        fx.trash.clone(),
        SizeInvalidator(fx.sizes.clone()),
    );
    let worker = thread::spawn(move || {
        crate::actions::run(
            rx,
            tasks,
            events,
            egui::Context::default(),
            || Tools {
                magick: program.clone(),
                ..Tools::system()
            },
            |_| false,
            trash,
            invalidator,
        )
    });
    tx.send(task(OpRequest::Action {
        action: Action::To(Format::Webp),
        inputs: vec![first, second],
    }))
    .unwrap();
    fx.totals(&[(fx.grand.clone(), 39)]);
    assert!(
        !results
            .try_iter()
            .any(|event| matches!(event, ServiceEvent::OpFinished { .. })),
        "batch ended before release"
    );
    fs::write(permit, []).unwrap();
    loop {
        if let ServiceEvent::OpFinished { result, .. } = results.recv_timeout(DEADLINE).unwrap() {
            assert_eq!(result.unwrap().completed, 2);
            break;
        }
    }
    fx.totals(&[(fx.grand.clone(), 48)]);
    drop(tx);
    worker.join().unwrap();
}

#[test]
fn sizes_invalidate_quick_action_replaced_original_and_undo_are_correct() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let input = fx.grand.join("parent/deep/photo.png");
    fs::write(&input, [0; 7]).unwrap();
    SizeInvalidator(fx.sizes.clone()).changed(vec![input.clone()]);
    fx.totals(&[(fx.grand.clone(), 23)]);
    let program = fx._tmp.path().join("fake-oxipng");
    fs::write(
        &program,
        "#!/bin/sh\nwhile test \"$1\" != --out; do shift; done\nprintf '123' > \"$2\"\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let (tx, rx) = mpsc::channel();
    let (events, results) = mpsc::channel();
    let (tasks, trash, invalidator) = (
        fx.tasks.clone(),
        fx.trash.clone(),
        SizeInvalidator(fx.sizes.clone()),
    );
    let worker = thread::spawn(move || {
        crate::actions::run(
            rx,
            tasks,
            events,
            egui::Context::default(),
            || Tools {
                oxipng: program.clone(),
                ..Tools::system()
            },
            |_| false,
            trash,
            invalidator,
        )
    });
    tx.send(task(OpRequest::Action {
        action: Action::OptimizeLossless,
        inputs: vec![input.clone()],
    }))
    .unwrap();
    loop {
        if let ServiceEvent::OpFinished { result, .. } = results.recv_timeout(DEADLINE).unwrap() {
            assert_eq!(result.unwrap().completed, 1);
            break;
        }
    }
    fx.totals(&[(fx.grand.clone(), 19)]);
    fx.tasks.send(TaskRequest::Undo).unwrap();
    loop {
        if matches!(
            fx.events.recv_timeout(DEADLINE).unwrap(),
            ServiceEvent::Undone(Ok(0))
        ) {
            break;
        }
    }
    fx.totals(&[(fx.grand.clone(), 23)]);
    assert_eq!(fs::metadata(input).unwrap().len(), 7);
    drop(tx);
    worker.join().unwrap();
}

#[test]
fn sizes_invalidate_discards_read_captured_before_completed_write() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("grand");
    let leaf = root.join("parent/deep");
    fs::create_dir_all(&leaf).unwrap();
    fs::write(leaf.join("file"), [0; 5]).unwrap();
    let device = fs::metadata(&root).unwrap().dev();
    let mut c = Coordinator::default();
    for dir in [&root, &root.join("parent"), &leaf] {
        c.tree.apply(dir, read_level(dir, device));
    }
    c.wanted = vec![root.clone()];
    let work = Work {
        path: leaf.clone(),
        root: root.clone(),
        device: Some(device),
        kind: Kind::Read,
    };
    let captured = perform(&work);
    c.flights[0] = Some(Flight { work, valid: true });
    fs::write(leaf.join("file"), [0; 29]).unwrap();
    c.request(Request::Touched(super::super::changes::Changes {
        paths: vec![leaf.join("file")],
        ..Default::default()
    }));
    let resolve = c.next_work().unwrap();
    c.flights[1] = Some(Flight {
        work: resolve.clone(),
        valid: true,
    });
    c.completed(1, perform(&resolve));
    c.completed(0, captured);
    let reread = c.next_work().unwrap();
    assert_eq!(reread.path, leaf, "only the changed level needs rereading");
    c.flights[0] = Some(Flight {
        work: reread.clone(),
        valid: true,
    });
    c.completed(0, perform(&reread));
    assert_eq!(
        c.tree.get(&root),
        Some(DirSize {
            bytes: 29,
            capped: false
        })
    );
    assert!(c.next_work().is_none());
}

#[test]
fn sizes_invalidate_first_read_cannot_overwrite_a_watcher_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let path = root.join("file");
    fs::write(&path, [0; 5]).unwrap();
    let device = fs::metadata(&root).unwrap().dev();
    let mut c = Coordinator {
        wanted: vec![root.clone()],
        ..Default::default()
    };
    let read = Work {
        path: root.clone(),
        root: root.clone(),
        device: Some(device),
        kind: Kind::Read,
    };
    let captured = perform(&read);
    c.flights[0] = Some(Flight {
        work: read,
        valid: true,
    });
    let before = fs::metadata(&root).unwrap().modified().unwrap();
    fs::write(&path, [0; 29]).unwrap();
    assert_eq!(fs::metadata(&root).unwrap().modified().unwrap(), before);
    c.request(Request::Touched(super::super::changes::Changes {
        paths: vec![path],
        ..Default::default()
    }));
    let resolve = c.next_work().unwrap();
    c.flights[1] = Some(Flight {
        work: resolve.clone(),
        valid: true,
    });
    c.completed(1, perform(&resolve));
    c.completed(0, captured);
    assert!(c.tree.get(&root).is_none(), "old read was accepted");
    let reread = c.next_work().unwrap();
    c.flights[0] = Some(Flight {
        work: reread.clone(),
        valid: true,
    });
    c.completed(0, perform(&reread));
    assert_eq!(
        c.tree.get(&root),
        Some(DirSize {
            bytes: 29,
            capped: false
        })
    );
}

#[test]
fn sizes_invalidate_folder_watch_directory_replacement_drops_descendants() {
    let fx = Fixture::new();
    let sizes = SizeInvalidator(fx.sizes.clone());
    let (watch, worker) = crate::folder_watch::spawn(move |changes| {
        sizes.changed(changes.paths);
        sizes.rescan(changes.replaced);
        sizes.rescan(changes.rescan);
        true
    });
    let parent = fx.grand.join("parent");
    let old = parent.join("deep");
    fs::create_dir_all(old.join("nested/deeper")).unwrap();
    fs::write(old.join("nested/deeper/file"), [0; 3]).unwrap();
    SizeInvalidator(fx.sizes.clone()).changed(vec![old.join("nested")]);
    fx.totals(&[(fx.grand.clone(), 19)]);
    watch
        .send(crate::folder_watch::WatchMsg::Show(vec![parent.clone()]))
        .unwrap();
    fs::remove_dir_all(&old).unwrap();
    fs::create_dir_all(old.join("nested/deeper")).unwrap();
    fs::write(old.join("nested/deeper/file"), [0; 29]).unwrap();
    let event = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::Folder))
        .add_path(old);
    watch
        .send(crate::folder_watch::WatchMsg::Fs(Ok(event)))
        .unwrap();
    fx.totals(&[(fx.grand.clone(), 40)]);
    watch.send(crate::folder_watch::WatchMsg::Stop).unwrap();
    worker.join().unwrap();
    assert!(
        !fx.reads
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.starts_with(fx.grand.join("untouched")))
    );
}

#[test]
fn sizes_invalidate_cross_device_move_and_undo_update_both_roots() {
    let fx = Fixture::new();
    let remote = tempfile::tempdir_in("/dev/shm").unwrap();
    let grand = remote.path().join("grand");
    fs::create_dir_all(grand.join("parent/deep")).unwrap();
    fs::write(grand.join("parent/deep/base"), [0; 13]).unwrap();
    assert_ne!(
        fs::metadata(&fx.grand).unwrap().dev(),
        fs::metadata(&grand).unwrap().dev()
    );
    fx.sizes
        .send(Request::Wanted(vec![fx.grand.clone(), grand.clone()]))
        .unwrap();
    fx.totals(&[(grand.clone(), 13)]);
    fx.reads.lock().unwrap().clear();
    fx.op(OpRequest::Move {
        sources: vec![fx.grand.join("parent/deep/file")],
        dest_dir: grand.join("parent/deep"),
    });
    fx.totals(&[(fx.grand.clone(), 11), (grand.clone(), 18)]);
    fx.localized();
    fx.reads.lock().unwrap().clear();
    fx.tasks.send(TaskRequest::Undo).unwrap();
    loop {
        if matches!(
            fx.events.recv_timeout(DEADLINE).unwrap(),
            ServiceEvent::Undone(Ok(0))
        ) {
            break;
        }
    }
    fx.totals(&[(fx.grand.clone(), 16), (grand, 13)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_first_symlink_read_cannot_overwrite_physical_change() {
    let tmp = tempfile::tempdir().unwrap();
    let physical = tmp.path().join("physical");
    fs::create_dir(&physical).unwrap();
    let alias = tmp.path().join("alias");
    std::os::unix::fs::symlink(&physical, &alias).unwrap();
    let path = physical.join("file");
    fs::write(&path, [0; 5]).unwrap();
    let device = fs::metadata(&physical).unwrap().dev();
    let mut c = Coordinator {
        wanted: vec![alias.clone()],
        ..Default::default()
    };
    let read = Work {
        path: alias.clone(),
        root: alias.clone(),
        device: Some(device),
        kind: Kind::Read,
    };
    let captured = perform(&read);
    c.flights[0] = Some(Flight {
        work: read,
        valid: true,
    });
    fs::write(&path, [0; 29]).unwrap();
    c.request(Request::Touched(super::super::changes::Changes {
        paths: vec![path],
        ..Default::default()
    }));
    let resolve = c.next_work().unwrap();
    c.flights[1] = Some(Flight {
        work: resolve.clone(),
        valid: true,
    });
    c.completed(1, perform(&resolve));
    c.completed(0, captured);
    assert!(
        c.tree.get(&alias).is_none(),
        "old aliased read was accepted"
    );
    let reread = c.next_work().unwrap();
    c.flights[0] = Some(Flight {
        work: reread.clone(),
        valid: true,
    });
    c.completed(0, perform(&reread));
    assert_eq!(
        c.tree.get(&alias),
        Some(DirSize {
            bytes: 29,
            capped: false
        })
    );
}

#[test]
fn sizes_invalidate_text_job_receipt_follows_temporary_stage_cleanup() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("photo.png");
    fs::write(&input, b"picture").unwrap();
    let marker = tmp.path().join("stage-path");
    let program = tmp.path().join("fake-tesseract");
    let script = format!(
        "#!/bin/sh\npwd > '{}'\nprintf 'Read text' > \"$2.txt\"\n",
        marker.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let tools = Tools {
        tesseract: program,
        ..Tools::system()
    };
    let mut receipts = Vec::new();
    let result = qk_core::actions::execute_observed(
        &Action::CopyText,
        std::slice::from_ref(&input),
        ConflictPolicy::Ask,
        &tools,
        &TrashDirs::at(tmp.path().join("Trash")),
        &|| false,
        &mut |_| {},
        &mut |paths, _, _| {
            if marker.exists() {
                let stage = fs::read_to_string(&marker).unwrap();
                assert!(
                    !Path::new(stage.trim()).exists(),
                    "receipt preceded stage cleanup"
                );
            }
            receipts.push(paths.to_vec());
        },
    )
    .unwrap();
    assert_eq!(result.text.as_deref(), Some("Read text"));
    let finished = receipts.last().unwrap();
    assert!(finished.contains(&input));
    assert!(
        finished.contains(&std::env::temp_dir()),
        "temporary output parent must be invalidated after cleanup"
    );
}


#[test]
fn sizes_invalidate_create_file_and_undo_update_grandparent() {
    let fx = Fixture::new();
    fx.op(OpRequest::CreateFile { parent: fx.grand.join("parent/deep"), name: "created".into(), template: Some(fx.source.clone()) });
    fx.totals(&[(fx.grand.clone(), 23)]);
    fx.tasks.send(TaskRequest::Undo).unwrap();
    fx.totals(&[(fx.grand.clone(), 16)]);
    fx.localized();
}

#[test]
fn sizes_invalidate_batch_rename_and_undo_update_both_roots() {
    let fx = Fixture::new();
    fx.op(OpRequest::RenameMany { pairs: vec![(fx.grand.join("parent/deep/file"), fx.other.join("parent/deep/moved"))] });
    fx.totals(&[(fx.grand.clone(), 11), (fx.other.clone(), 18)]);
    fx.tasks.send(TaskRequest::Undo).unwrap();
    fx.totals(&[(fx.grand.clone(), 16), (fx.other.clone(), 13)]);
    fx.localized();
}


#[test]
fn sizes_invalidate_disk_partial_failure_forgets_already_unmounted_tree() {
    let fx = Fixture::new();
    let deep = fx.grand.join("parent/deep");
    let stamp = fs::metadata(&deep).unwrap().modified().unwrap();
    fs::remove_file(deep.join("file")).unwrap();
    fs::write(deep.join("replacement"), [0; 17]).unwrap();
    fs::File::open(&deep).unwrap().set_times(fs::FileTimes::new().set_modified(stamp)).unwrap();
    SizeInvalidator(fx.sizes.clone()).disk_event(&ServiceEvent::DiskDone {
        device: "/dev/fake".into(), path: fx.grand.clone(), verb: crate::service::DiskVerb::Format,
        left: vec![fx.grand.clone()], result: Err("format failed after unmount".into()),
    });
    fx.totals(&[(fx.grand.clone(), 28)]);
}

#[test]
fn sizes_invalidate_mount_unlock_and_image_open_replace_old_cached_tree() {
    for kind in 0..3 {
        let fx = Fixture::new();
        fs::write(fx.grand.join("parent/deep/file"), [0; 29]).unwrap();
        let event = match kind {
            0 => ServiceEvent::Mounted { device: "/dev/fake".into(), result: Ok(fx.grand.clone()) },
            1 => ServiceEvent::Unlocked { device: "/dev/fake".into(), path: "/dev/fake".into(), result: Ok(fx.grand.clone()) },
            _ => ServiceEvent::ImageOpened { image: "fixture.iso".into(), result: Ok(fx.grand.clone()) },
        };
        SizeInvalidator(fx.sizes.clone()).disk_event(&event);
        fx.totals(&[(fx.grand.clone(), 40)]);
    }
}

fn custom_command(fx: &Fixture, status: i32, wait: bool) -> Vec<Vec<std::ffi::OsString>> {
    use std::os::unix::fs::PermissionsExt;
    let program = fx._tmp.path().join("fake-custom-action");
    fs::write(&program, "#!/bin/sh\nprintf abcdefghijklmnopq > \"$1\"\nprintf abcdefghijklmnopqrstuvwxyz123 > \"$2\"\nprintf ready > \"$3\"\n[ \"$4\" != wait ] || sleep 3\nexit \"$5\"\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    vec![vec![program.into_os_string(), fx.grand.join("parent/deep/file").into_os_string(),
        fx.other.join("parent/deep/baseline").into_os_string(), fx._tmp.path().join("ready").into_os_string(),
        if wait { "wait" } else { "now" }.into(), status.to_string().into()]]
}

#[test]
fn sizes_invalidate_custom_action_success_rescans_every_known_window_root() {
    let fx = Fixture::new();
    crate::actions::run_custom(&custom_command(&fx, 0, false), &fx.grand, &|| false, &SizeInvalidator(fx.sizes.clone())).unwrap();
    fx.totals(&[(fx.grand.clone(), 28), (fx.other.clone(), 29)]);
}

#[test]
fn sizes_invalidate_custom_action_failure_rescans_partial_writes_beyond_selected_path() {
    let fx = Fixture::new();
    let result = crate::actions::run_custom(&custom_command(&fx, 7, false), &fx.grand, &|| false, &SizeInvalidator(fx.sizes.clone()));
    assert!(result.is_err());
    fx.totals(&[(fx.grand.clone(), 28), (fx.other.clone(), 29)]);
}

#[test]
fn sizes_invalidate_custom_action_cancellation_reaps_child_before_partial_write_receipts() {
    let fx = Fixture::new();
    let runs = custom_command(&fx, 0, true);
    let (dir, sizes) = (fx.grand.clone(), SizeInvalidator(fx.sizes.clone()));
    let cancel = Arc::new(AtomicBool::new(false));
    let control = cancel.clone();
    let (done, result) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result = crate::actions::run_custom(&runs, &dir, &|| control.load(Ordering::Acquire), &sizes);
        done.send(result).unwrap();
    });
    let ready = fx._tmp.path().join("ready");
    let deadline = Instant::now() + DEADLINE;
    while !ready.exists() {
        assert!(Instant::now() < deadline, "the command did not reach its writes");
        thread::sleep(Duration::from_millis(10));
    }
    cancel.store(true, Ordering::Release);
    let finished = result.recv_timeout(Duration::from_secs(1));
    worker.join().unwrap();
    assert!(finished.expect("cancel must reap without waiting for the three-second child").is_err());
    fx.totals(&[(fx.grand.clone(), 28), (fx.other.clone(), 29)]);
}

#[test]
fn sizes_invalidate_custom_action_also_discards_roots_cached_before_window_navigation() {
    let fx = Fixture::new();
    fx.sizes.send(Request::Wanted(vec![fx.other.clone()])).unwrap();
    crate::actions::run_custom(&custom_command(&fx, 0, false), &fx.grand, &|| false, &SizeInvalidator(fx.sizes.clone())).unwrap();
    fx.totals(&[(fx.other.clone(), 29)]);
    fx.sizes.send(Request::Wanted(vec![fx.grand.clone(), fx.other.clone()])).unwrap();
    fx.totals(&[(fx.grand.clone(), 28)]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VideoCacheCase { FailedJoin, CancelledJoin, Finished, Swept }

fn video_cache_case(case: VideoCacheCase) {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let root = fx._tmp.path();
    let input = root.join("video.mp4");
    fs::write(&input, b"video").unwrap();
    let program = |name: &str, body: &str| {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let marker = root.join("joining");
    let join = match case {
        VideoCacheCase::Finished => "printf joined > \"$last\"".to_string(),
        VideoCacheCase::CancelledJoin => format!("printf ready > '{}'; exec sleep 3", marker.display()),
        _ => "echo 'join failed deliberately' >&2; exit 7".to_string(),
    };
    let mut tools = Tools::system();
    tools.blocks = fx.other.join("parent/deep/blocks");
    tools.upscayl_models = root.join("models");
    fs::create_dir_all(&tools.upscayl_models).unwrap();
    for ext in ["bin", "param"] {
        fs::write(tools.upscayl_models.join(format!("upscayl-lite-4x.{ext}")), b"fake").unwrap();
    }
    tools.ffprobe = program("ffprobe", "case \" $* \" in *\" a \"*) echo aac;; *) printf 'avg_frame_rate=24/1\\nnb_frames=1\\nheight=180\\nduration=1\\n';; esac");
    tools.ffmpeg = program("ffmpeg", &format!(
        "for last; do :; done\ncase \" $* \" in\n*\" concat \"*) {join};;\n*\" quadros/%06d.png \"*) case \" $* \" in *\" -ss \"*) :;; *) printf x > quadros/000001.png;; esac;;\n*\" ampliados/%06d.png \"*) printf BLOCK > \"$last\";;\nesac"
    ));
    tools.upscayl = program("upscayl", "cp quadros/000001.png ampliados/000001.png");
    // The hash directory is already measured; adding lista.txt changes its
    // stamp but leaves the top-level blocks stamp untouched.
    let cached = tools.blocks.join(qk_core::actions::blocks_key(&input, &fs::metadata(&input).unwrap()));
    fs::create_dir_all(&cached).unwrap();
    fs::write(cached.join("bloco-00000.mp4"), b"BLOCK").unwrap();
    let stale = tools.blocks.join("forgotten");
    let mut before = 18;
    if case == VideoCacheCase::Swept {
        fs::create_dir(&stale).unwrap();
        fs::write(stale.join("old-block"), [0; 111]).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(15 * 24 * 3600);
        fs::File::open(&stale).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        before += 111;
    }
    SizeInvalidator(fx.sizes.clone()).rescan(vec![fx.other.clone()]);
    fx.totals(&[(fx.other.clone(), before)]);
    let top_stamp = fs::metadata(&tools.blocks).unwrap().modified().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let canceller = if case == VideoCacheCase::CancelledJoin {
        let cancel = cancel.clone();
        Some(thread::spawn(move || {
            let deadline = Instant::now() + DEADLINE;
            while !marker.exists() && Instant::now() < deadline { thread::sleep(Duration::from_millis(5)); }
            let reached = marker.exists();
            cancel.store(true, Ordering::Release);
            reached
        }))
    } else { None };
    let blocks = tools.blocks.clone();
    let (tx, rx) = mpsc::channel();
    let (events, replies) = mpsc::channel();
    let (tasks, trash, sizes) = (fx.tasks.clone(), fx.trash.clone(), SizeInvalidator(fx.sizes.clone()));
    let worker = thread::spawn(move || crate::actions::run(
        rx, tasks, events, egui::Context::default(), move || tools.clone(), |_: &str| false, trash, sizes,
    ));
    tx.send(TaskRequest::Op {
        id: 42, request: OpRequest::Action { action: Action::Upscale(2), inputs: vec![input] },
        policy: ConflictPolicy::Ask, verify: Arc::new(AtomicBool::new(false)), cancel,
    }).unwrap();
    drop(tx);
    let outcome = loop {
        if let ServiceEvent::OpFinished { result, .. } = replies.recv_timeout(DEADLINE).unwrap() { break result.unwrap(); }
    };
    worker.join().unwrap();
    if let Some(canceller) = canceller { assert!(canceller.join().unwrap(), "concat did not start"); }
    let expected = if case == VideoCacheCase::Finished {
        assert_eq!(outcome.completed, 1);
        assert!(!cached.exists(), "Blocks::finish must remove the completed cache");
        13
    } else {
        if case == VideoCacheCase::CancelledJoin { assert!(outcome.cancelled); }
        else { assert_eq!(outcome.failed.len(), 1); }
        assert!(cached.join("lista.txt").is_file());
        if case != VideoCacheCase::Swept {
            assert_eq!(fs::metadata(&blocks).unwrap().modified().unwrap(), top_stamp);
        }
        41
    };
    if case == VideoCacheCase::Swept { assert!(!stale.exists(), "forgotten blocks must be swept"); }
    assert_eq!(qk_core::dir_size(&fx.other).bytes, expected);
    fx.totals(&[(fx.other.clone(), expected)]);
}

#[test]
fn sizes_invalidate_video_blocks_after_failed_join_inside_known_hash() { video_cache_case(VideoCacheCase::FailedJoin); }
#[test]
fn sizes_invalidate_video_blocks_after_cancelled_join() { video_cache_case(VideoCacheCase::CancelledJoin); }
#[test]
fn sizes_invalidate_video_blocks_after_successful_finish() { video_cache_case(VideoCacheCase::Finished); }
#[test]
fn sizes_invalidate_video_blocks_after_sweeping_forgotten_cache() { video_cache_case(VideoCacheCase::Swept); }
