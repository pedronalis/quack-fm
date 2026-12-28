use super::*;
use std::fs;

const DEADLINE: Duration = Duration::from_secs(10);

fn snapshot(root: &Path, cache: &Path) -> DirSize {
    let mut tree = SizeTree::new();
    let dev = fs::metadata(root).unwrap().dev();
    while let Some(path) = tree.next_reads(&[root.to_path_buf()], 1).pop() {
        tree.apply(&path, read_level(&path, dev));
    }
    let size = tree.get(root).unwrap();
    tree.save(cache).unwrap();
    size
}

#[test]
fn sizes_persist_cached_value_precedes_checks_and_only_changed_level_is_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let deep = root.join("child/deep");
    fs::create_dir_all(&deep).unwrap();
    fs::write(root.join("own"), [0; 7]).unwrap();
    fs::write(deep.join("old"), [0; 11]).unwrap();
    let cache = tmp.path().join("cache.bin");
    let old = snapshot(&root, &cache);
    // Force an unambiguously different directory mtime without sleeping for
    // filesystem timestamp resolution or changing process-global environment.
    fs::write(deep.join("new"), [0; 13]).unwrap();
    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1234);
    fs::File::open(&deep)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(stamp))
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let (events, values) = mpsc::channel();
    let (observed, jobs) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    // Block the first check until the test has received the cached number.
    // Other readers do not contend on this test-only latch.
    let latch = std::sync::Mutex::new(Some(wait));
    let cache_worker = cache.clone();
    let worker = thread::spawn(move || {
        run_cached(
            rx,
            |p, s| events.send((p, s)).is_ok(),
            Arc::new(move |work| {
                if let Some(wait) = latch.lock().unwrap().take() {
                    wait.recv_timeout(DEADLINE).unwrap();
                }
                observed.send(work.clone()).unwrap();
                perform(work)
            }),
            Some(cache_worker),
            SAVE_EVERY,
        )
    });
    tx.send(Request::Wanted(vec![root.clone()])).unwrap();
    assert_eq!(values.recv_timeout(DEADLINE).unwrap(), (root.clone(), old));
    release.send(()).unwrap();
    let deadline = Instant::now() + DEADLINE;
    loop {
        let (path, size) = values
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        assert_eq!(path, root);
        if size
            == (DirSize {
                bytes: 31,
                capped: false,
            })
        {
            break;
        }
    }
    tx.send(Request::Stop).unwrap();
    worker.join().unwrap();
    let reads: Vec<_> = jobs
        .try_iter()
        .filter(|w| matches!(w.kind, Kind::Read))
        .map(|w| w.path)
        .collect();
    assert_eq!(reads, [deep]);
    assert_eq!(
        SizeTree::load(&cache).unwrap().get(&root),
        Some(DirSize {
            bytes: 31,
            capped: false
        })
    );
}

#[test]
fn sizes_persist_unchanged_tree_uses_only_directory_stamp_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    fs::create_dir_all(root.join("child")).unwrap();
    fs::write(root.join("child/file"), [0; 17]).unwrap();
    let cache = tmp.path().join("cache.bin");
    let saved = snapshot(&root, &cache);
    let mut coordinator = Coordinator {
        tree: SizeTree::load(&cache).unwrap(),
        ..Default::default()
    };
    coordinator.request(Request::Wanted(vec![root.clone()]));
    let mut emitted = Vec::new();
    assert!(coordinator.publish(Instant::now(), &mut |p, s| {
        emitted.push((p, s));
        true
    }));
    assert_eq!(emitted, [(root.clone(), saved)]);
    let mut checks = 0;
    while let Some(work) = coordinator.next_work() {
        assert!(
            matches!(work.kind, Kind::Check(_)),
            "unchanged cache must not read_dir"
        );
        let answer = perform(&work);
        coordinator.flights[0] = Some(Flight { work, valid: true });
        coordinator.completed(0, answer);
        checks += 1;
    }
    assert_eq!(checks, 2);
    assert_eq!(coordinator.tree.get(&root), Some(saved));
    assert!(!coordinator.dirty);
}

#[test]
fn sizes_persist_timer_waits_sixty_seconds_saves_only_dirty_and_retries_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache.bin");
    let root = Path::new("/data");
    let mut coordinator = Coordinator::default();
    coordinator.tree.apply(
        root,
        LevelRead {
            mtime: None,
            own_bytes: 7,
            subdirs: vec![],
            unreadable: false,
        },
    );
    coordinator.dirty = true;
    let start = Instant::now();
    let mut persistence = Persistence {
        path: Some(cache.clone()),
        last_save: start,
        every: SAVE_EVERY,
    };
    persistence.save(&mut coordinator, start + Duration::from_secs(59), false);
    assert!(!cache.exists());
    assert_eq!(
        persistence.wait_for(true, start + Duration::from_secs(59)),
        Some(Duration::from_secs(1))
    );
    persistence.save(&mut coordinator, start + SAVE_EVERY, false);
    assert_eq!(SizeTree::load(&cache).unwrap().get(root).unwrap().bytes, 7);
    assert!(!coordinator.dirty);
    let original = fs::read(&cache).unwrap();
    // A clean timer does not even attempt an IO: point it at an invalid parent.
    persistence.path = Some(cache.join("impossible"));
    persistence.save(&mut coordinator, start + SAVE_EVERY * 2, false);
    assert_eq!(persistence.last_save, start + SAVE_EVERY);
    coordinator.dirty = true;
    persistence.save(&mut coordinator, start + SAVE_EVERY * 2, false);
    assert!(coordinator.dirty);
    assert_eq!(persistence.last_save, start + SAVE_EVERY * 2);
    assert_eq!(fs::read(&cache).unwrap(), original);
    persistence.path = Some(cache.clone());
    persistence.save(&mut coordinator, start + SAVE_EVERY * 2, true);
    assert!(!coordinator.dirty);
}

#[test]
fn sizes_persist_empty_bad_truncated_and_unreadable_cache_start_without_ui_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), [0; 19]).unwrap();
    for content in [
        None,
        Some(b"QKSZ1".as_slice()),
        Some(b"QKSZ9garbage".as_slice()),
    ] {
        let cache = tmp.path().join("cache.bin");
        let _ = fs::remove_file(&cache);
        if let Some(bytes) = content {
            fs::write(&cache, bytes).unwrap();
        }
        let (tx, rx) = mpsc::channel();
        let (events, values) = mpsc::channel();
        let path = cache.clone();
        let worker = thread::spawn(move || {
            run_cached(
                rx,
                |p, s| events.send((p, s)).is_ok(),
                Arc::new(perform),
                Some(path),
                SAVE_EVERY,
            )
        });
        tx.send(Request::Wanted(vec![root.clone()])).unwrap();
        let first = values.recv_timeout(DEADLINE).unwrap();
        assert_eq!(
            first.1,
            DirSize {
                bytes: 0,
                capped: true
            }
        );
        let deadline = Instant::now() + DEADLINE;
        loop {
            let (_, size) = values
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if !size.capped {
                assert_eq!(size.bytes, 19);
                break;
            }
        }
        // Disconnect instead of Stop also flushes on the worker.
        drop(tx);
        worker.join().unwrap();
        assert_eq!(
            SizeTree::load(&cache).unwrap().get(&root).unwrap().bytes,
            19
        );
    }
    // A directory is an unreadable cache file even when tests run as root.
    let (tx, rx) = mpsc::channel();
    tx.send(Request::Stop).unwrap();
    run_cached(
        rx,
        |_, _| panic!("no subscription"),
        Arc::new(perform),
        Some(tmp.path().to_path_buf()),
        SAVE_EVERY,
    );
}

#[test]
fn sizes_persist_xdg_path_uses_absolute_raw_os_paths_and_home_fallback() {
    use std::os::unix::ffi::OsStringExt;
    let raw = std::ffi::OsString::from_vec(b"/cache-\xff".to_vec());
    assert_eq!(
        cache_path(Some(raw.clone()), None),
        Some(PathBuf::from(raw).join("quack/dir-sizes.bin"))
    );
    for xdg in [None, Some("".into()), Some("relative".into())] {
        assert_eq!(
            cache_path(xdg, Some("/home/test".into())),
            Some(PathBuf::from("/home/test/.cache/quack/dir-sizes.bin"))
        );
    }
    assert_eq!(cache_path(None, None), None);
}

#[test]
fn sizes_persist_running_idle_worker_flushes_before_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), [0; 29]).unwrap();
    let cache = tmp.path().join("quack/dir-sizes.bin");
    let path = cache.clone();
    let (tx, rx) = mpsc::channel();
    let (events, values) = mpsc::channel();
    let worker = thread::spawn(move || {
        run_cached(
            rx,
            |p, s| events.send((p, s)).is_ok(),
            Arc::new(perform),
            Some(path),
            Duration::from_millis(30),
        )
    });
    tx.send(Request::Wanted(vec![root.clone()])).unwrap();
    let deadline = Instant::now() + DEADLINE;
    loop {
        let (_, size) = values
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if !size.capped {
            assert_eq!(size.bytes, 29);
            break;
        }
    }
    // The control sender stays alive. A missing timer wakeup cannot be rescued
    // by Stop or disconnect; poll the actual saved result with a deadline.
    loop {
        if SizeTree::load(&cache).ok().and_then(|tree| tree.get(&root))
            == Some(DirSize {
                bytes: 29,
                capped: false,
            })
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "idle coordinator must flush dirty cache"
        );
        thread::sleep(Duration::from_millis(10));
    }
    tx.send(Request::Stop).unwrap();
    worker.join().unwrap();
}

#[test]
fn sizes_persist_adopted_independent_child_is_checked_after_parent_read() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let child = root.join("child");
    fs::create_dir_all(&child).unwrap();
    fs::write(child.join("file"), [0; 7]).unwrap();
    let cache = tmp.path().join("cache.bin");
    snapshot(&child, &cache);
    fs::write(child.join("new"), [0; 11]).unwrap();
    fs::File::open(&child)
        .unwrap()
        .set_times(
            fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1234)),
        )
        .unwrap();
    let mut coordinator = Coordinator {
        tree: SizeTree::load(&cache).unwrap(),
        ..Default::default()
    };
    coordinator.request(Request::Wanted(vec![root.clone()]));
    let mut checked_child = false;
    for _ in 0..20 {
        let Some(work) = coordinator.next_work() else {
            break;
        };
        checked_child |= work.path == child && matches!(work.kind, Kind::Check(_));
        let answer = perform(&work);
        coordinator.flights[0] = Some(Flight { work, valid: true });
        coordinator.completed(0, answer);
    }
    assert!(
        checked_child,
        "a previously independent child must receive a stamp check when adopted"
    );
    assert_eq!(
        coordinator.tree.get(&root),
        Some(DirSize {
            bytes: 18,
            capped: false
        })
    );
    assert!(coordinator.next_work().is_none());
}

#[test]
fn sizes_persist_shutdown_waits_for_writers_after_ui_callback_closes() {
    check_closed_callback_shutdown(false);
}

#[test]
fn sizes_persist_shutdown_preserves_unchecked_alias_after_ui_callback_closes() {
    check_closed_callback_shutdown(true);
}

fn check_closed_callback_shutdown(alias: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    let file = data.join("file");
    fs::write(&file, [0; 7]).unwrap();
    let root = if alias {
        let root = tmp.path().join("alias");
        std::os::unix::fs::symlink(&data, &root).unwrap();
        root
    } else {
        data
    };
    let cache = tmp.path().join("cache.bin");
    snapshot(&root, &cache);
    let directory_stamp = fs::metadata(&root).unwrap().modified().unwrap();
    let (tx, rx) = mpsc::channel();
    let (closed, callback) = mpsc::channel();
    let path = cache.clone();
    let worker = thread::spawn(move || {
        run_cached(
            rx,
            |_, _| {
                closed.send(()).unwrap();
                false // The UI event receiver is already gone.
            },
            Arc::new(perform),
            Some(path),
            SAVE_EVERY,
        )
    });
    tx.send(Request::Wanted(vec![root.clone()])).unwrap();
    callback.recv_timeout(DEADLINE).unwrap();
    let writer_tx = tx.clone();
    let writer = thread::spawn(move || {
        fs::write(&file, [0; 23]).unwrap(); // In-place edit leaves directory mtime unchanged.
        writer_tx
            .send(Request::Touched(super::super::changes::Changes {
                paths: vec![file],
                ..Default::default()
            }))
            .unwrap();
    });
    let (shutdown, finish) = mpsc::channel();
    // Deliberately queue sizes first. Main must defer it until writers joined.
    shutdown
        .send(super::super::Shutdown::FolderSizes(
            super::super::SizeShutdown { stop: tx, worker },
        ))
        .unwrap();
    shutdown
        .send(super::super::Shutdown::Operations(writer))
        .unwrap();
    crate::finish(finish);
    assert_eq!(
        fs::metadata(&root).unwrap().modified().unwrap(),
        directory_stamp
    );
    let mut saved = SizeTree::load(&cache).unwrap();
    saved.verify_level(&root);
    assert_eq!(
        saved.next_reads(std::slice::from_ref(&root), 1),
        std::slice::from_ref(&root),
        "late writer receipt must force reread even with unchanged mtime"
    );
    saved.apply(&root, read_level(&root, fs::metadata(&root).unwrap().dev()));
    assert_eq!(
        saved.get(&root),
        Some(DirSize {
            bytes: 23,
            capped: false
        })
    );
}

#[test]
fn sizes_persist_shutdown_drains_receipt_queued_after_stop_before_reader_finishes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    fs::create_dir(&root).unwrap();
    let file = root.join("file");
    fs::write(&file, [0; 7]).unwrap();
    let cache = tmp.path().join("cache.bin");
    snapshot(&root, &cache);
    let (tx, rx) = mpsc::channel();
    let (started, waiting) = mpsc::channel();
    let (release, permit) = mpsc::channel();
    let latch = std::sync::Mutex::new(Some(permit));
    let path = cache.clone();
    let worker = thread::spawn(move || {
        run_cached(
            rx,
            |_, _| true,
            Arc::new(move |work| {
                if let Some(permit) = latch.lock().unwrap().take() {
                    started.send(()).unwrap();
                    permit.recv_timeout(DEADLINE).unwrap();
                }
                perform(work)
            }),
            Some(path),
            SAVE_EVERY,
        )
    });
    tx.send(Request::Wanted(vec![root.clone()])).unwrap();
    waiting.recv_timeout(DEADLINE).unwrap();
    tx.send(Request::Stop).unwrap();
    fs::write(&file, [0; 23]).unwrap();
    tx.send(Request::Touched(super::super::changes::Changes {
        paths: vec![file],
        ..Default::default()
    }))
    .unwrap();
    release.send(()).unwrap();
    worker.join().unwrap();
    let mut saved = SizeTree::load(&cache).unwrap();
    saved.verify_level(&root);
    assert_eq!(saved.next_reads(std::slice::from_ref(&root), 1), [root]);
}

#[test]
fn sizes_persist_shutdown_before_first_check_resolves_wanted_alias() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let alias = tmp.path().join("alias");
    fs::create_dir(&data).unwrap();
    std::os::unix::fs::symlink(&data, &alias).unwrap();
    let file = data.join("file");
    fs::write(&file, [0; 7]).unwrap();
    let cache = tmp.path().join("cache.bin");
    snapshot(&alias, &cache);
    fs::write(&file, [0; 23]).unwrap();
    let (tx, rx) = mpsc::channel();
    tx.send(Request::Wanted(vec![alias.clone()])).unwrap();
    tx.send(Request::Touched(super::super::changes::Changes {
        paths: vec![file],
        ..Default::default()
    }))
    .unwrap();
    tx.send(Request::Stop).unwrap();
    run_cached(
        rx,
        |_, _| panic!("Stop must not publish"),
        Arc::new(perform),
        Some(cache.clone()),
        SAVE_EVERY,
    );
    let mut saved = SizeTree::load(&cache).unwrap();
    saved.verify_level(&alias);
    assert_eq!(saved.next_reads(std::slice::from_ref(&alias), 1), [alias]);
}
