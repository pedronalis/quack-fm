    use super::*;
    use std::time::UNIX_EPOCH;

    fn test_bits() -> Arc<TagBits> {
        Arc::new(qk_core::tags::bits(&qk_core::tags::default_tags()))
    }

    #[test]
    fn ephemeral_watch_failure_closes_cleanly() {
        let fixture = Fixture::new("ephemeral-watch");
        let root = fixture.0.join("root");
        let build = root.join("build");
        std::fs::create_dir_all(&build).unwrap();
        let mut watches = Watches::new().unwrap();
        // The directory disappears between discovery and watch installation.
        std::fs::remove_dir(&build).unwrap();
        watches.record_installation(
            &build,
            Err(std::io::Error::from_raw_os_error(libc::ENOENT)),
        );
        watches.forget(&build);
        assert!(watches.failed.is_empty());
        let db = fixture.0.join("index.sqlite");
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            watches,
        );
        wait_ready(&events);
        handle.stop();
        assert!(!sidecar(&db, ".running").exists());
    }

    #[test]
    fn failed_watch_attempts_back_off_without_walking_the_subtree() {
        let fixture = Fixture::new("watch-backoff");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/rel.txt"), b"pending").unwrap();
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = attempts.clone();
        let mut watches = Watches::new().unwrap();
        watches.installer = Some(Box::new(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        }));
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        let visited = Cell::new(0);
        let mut after_first = None;
        let paths = HashSet::from([root]);
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            apply_watch_paths(
                &mut connection,
                &mut watches,
                &paths,
                &paths,
                &HashSet::new(),
                &[],
                &RemoteMounts::empty(),
                &|_| {
                    visited.set(visited.get() + 1);
                    false
                },
                &test_bits(),
                WatchStop {
                    stop: &AtomicBool::new(false),
                    deadline: &mut None,
                },
            )
            .unwrap()
            .unwrap();
            after_first.get_or_insert(visited.get());
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            attempts.load(Ordering::Relaxed) <= 6,
            "watch attempts per folder must wait 1 s, 2 s, 4 s"
        );
        assert_eq!(
            Some(visited.get()),
            after_first,
            "retries of a failed installation must not walk the subtree again"
        );
        assert_eq!(
            IndexReader::open(&fixture.0.join("index.sqlite"))
                .unwrap()
                .search("rel", 10)
                .len(),
            1,
            "the first failure still indexes the folder once"
        );
        eprintln!(
            "watch backoff in 5 s: attempts={} walked={}",
            attempts.load(Ordering::Relaxed),
            visited.get()
        );
    }

    #[test]
    fn forgetting_failed_watches_clears_descendant_retry_deadlines_only() {
        let fixture = Fixture::new("forget-failed");
        let root = fixture.0.join("a");
        let child = root.join("sub");
        let sibling = fixture.0.join("a-b");
        let mut watches = Watches::new().unwrap();
        for path in [&root, &child, &sibling] {
            std::fs::create_dir_all(path).unwrap();
            watches.record_installation(
                path,
                Err(std::io::Error::from_raw_os_error(libc::EIO)),
            );
        }
        watches.forget(&root);
        assert_eq!(watches.failed.len(), 1);
        assert!(watches.failed.contains_key(&sibling));
        watches.forget(Path::new("/"));
        assert!(watches.failed.is_empty());
    }

    #[test]
    fn watch_backoff_caps_at_sixty_seconds_and_success_scans_once() {
        let fixture = Fixture::new("retry-success");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/rel.txt"), b"recovered").unwrap();
        let mut watches = Watches::new().unwrap();
        for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
            watches.record_installation(
                &root,
                Err(std::io::Error::from_raw_os_error(libc::EIO)),
            );
            assert_eq!(watches.failed[&root].delay, Duration::from_secs(seconds));
        }
        // Advance only this path's deadline, without a minute-long wall-clock test.
        watches.failed.get_mut(&root).unwrap().next_attempt = std::time::Instant::now();
        let installed = watches.retry_failed();
        assert_eq!(installed, HashSet::from([root]));
        assert!(watches.retry_failed().is_empty());
        let visited = Cell::new(0);
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        apply_watch_paths(
            &mut connection,
            &mut watches,
            &installed,
            &installed,
            &HashSet::new(),
            &[],
            &RemoteMounts::empty(),
            &|_| {
                visited.set(visited.get() + 1);
                false
            },
            &test_bits(),
            WatchStop {
                stop: &AtomicBool::new(false),
                deadline: &mut None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(visited.get(), 3);
        assert!(watches.retry_failed().is_empty());
        assert_eq!(
            IndexReader::open(&fixture.0.join("index.sqlite"))
                .unwrap()
                .search("rel", 10)
                .len(),
            1
        );
        assert!(
            !watches.sound,
            "a real coverage gap still prevents clean close"
        );
    }

    #[test]
    fn capacity_failures_wait_sixty_seconds_unless_a_watch_is_released() {
        let fixture = Fixture::new("retry-capacity");
        let released = fixture.0.join("released");
        std::fs::create_dir(&released).unwrap();
        let mut watches = Watches::new().unwrap();
        watches.add(&released, false);
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = attempts.clone();
        watches.installer = Some(Box::new(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }));
        for name in ["first", "second"] {
            let path = fixture.0.join(name);
            std::fs::create_dir(&path).unwrap();
            let full = std::io::Error::from_raw_os_error(libc::ENOSPC);
            watches.record_installation(&path, Err(full));
            let next = watches.failed[&path].next_attempt;
            assert!(next.duration_since(std::time::Instant::now()) > Duration::from_secs(59));
            watches.add(&path, true);
        }
        assert!(watches.retry_failed().is_empty());
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
        watches.forget(&released);
        assert_eq!(watches.retry_failed().len(), 2);
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        assert!(watches.failed.is_empty());
    }

    #[test]
    fn stopping_with_a_pending_rebuild_returns_immediately_and_stays_unclean() {
        let fixture = Fixture::new("stop-rebuild");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let file = root.join("rel.txt");
        std::fs::write(&file, b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        let (watch_tx, notifications) = mpsc::channel();
        let _ = watch_tx;
        watches.rx = notifications;
        let (tx, events) = mpsc::channel();
        let stop = AtomicBool::new(false);
        let stopped_at = Cell::new(None);
        let corrupted = Cell::new(false);
        run_indexer(
            &db,
            &IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            &stop,
            &tx,
            &|| {
                for event in events.try_iter() {
                    match event {
                        IndexEvent::Ready { .. } if !corrupted.replace(true) => {
                            open_raw(&db)
                                .unwrap()
                                .execute(
                                    "INSERT INTO entries_fts(entries_fts) VALUES('delete-all')",
                                    [],
                                )
                                .unwrap();
                            std::fs::remove_file(&file).unwrap();
                            watch_tx
                                .send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Remove(
                                    notify::event::RemoveKind::File,
                                ))
                                .add_path(file.clone()))))
                                .unwrap();
                        }
                        IndexEvent::Error(_) => {
                            stopped_at.set(Some(std::time::Instant::now()));
                            stop.store(true, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                }
            },
            &AtomicBool::new(false),
            &Mutex::new(Vec::new()),
            RunMode {
                force: false,
                startup: true,
                watches: Some(watches),
                control: Arc::new(Mutex::new(None)),
                pending_tags: Arc::new(Mutex::new(None)),
            },
        )
        .unwrap();
        assert!(
            stopped_at.get().expect("must detect corruption").elapsed()
                < Duration::from_millis(100)
        );
        assert!(sidecar(&db, ".running").exists());
        assert!(!db.is_symlink(), "shutdown must not start a rebuild");
    }

    struct DeniedDirectory(PathBuf, u32);

    impl DeniedDirectory {
        fn new(path: PathBuf) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(
                std::fs::read_dir(&path).unwrap_err().raw_os_error(),
                Some(libc::EACCES)
            );
            Self(path, mode)
        }
    }

    impl Drop for DeniedDirectory {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1)).unwrap();
        }
    }

    #[test]
    fn an_unreadable_directory_closes_cleanly_and_reopens_without_file_stats() {
        let fixture = Fixture::on_disk("denied-reopen");
        let root = fixture.0.join("root");
        let denied = root.join("denied");
        std::fs::create_dir_all(&denied).unwrap();
        std::fs::write(denied.join("secret.txt"), b"secret").unwrap();
        std::fs::write(root.join("rel.txt"), b"old").unwrap();
        let permissions = DeniedDirectory::new(denied.clone());
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let first = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        assert_eq!(wait_ready(&rx), 3);
        first.stop();
        assert!(
            !sidecar(&db, ".running").exists(),
            "unreadable children do not create a coverage gap"
        );
        std::fs::write(root.join("rel.txt"), b"longer").unwrap();
        let observer = open_raw(&db).unwrap();
        let version: i64 = observer
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let second = spawn_indexer(db.clone(), options, None, tx, || {});
        wait_ready(&rx);
        wait_ready(&rx);
        assert_eq!(
            observer
                .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            version
        );
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10)[0].size, 3);
        second.stop();
        assert!(!sidecar(&db, ".running").exists());
        drop(permissions);
    }

    #[test]
    fn restored_read_permission_is_detected_without_a_directory_mtime_change() {
        let fixture = Fixture::on_disk("denied-readable");
        let root = fixture.0.join("root");
        let denied = root.join("denied");
        std::fs::create_dir_all(&denied).unwrap();
        std::fs::write(denied.join("rel.txt"), b"secret").unwrap();
        let permissions = DeniedDirectory::new(denied.clone());
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root],
            hidden: true,
            exclude: Vec::new(),
        };
        let mut connection = open_writer(&db).unwrap();
        scan(&mut connection, &options, true);
        assert!(saved_directories(&connection).unwrap()[&denied].inaccessible);
        let (_, unchanged) =
            reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |_| {
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.database_changes, 0);
        assert_eq!(unchanged.reread, 0);
        let signature = DirSignature::from(&std::fs::metadata(&denied).unwrap());
        drop(permissions);
        assert_eq!(
            DirSignature::from(&std::fs::metadata(&denied).unwrap()),
            signature
        );
        let (_, readable) =
            reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |_| {
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(readable.reread, 1);
        assert!(!saved_directories(&connection).unwrap()[&denied].inaccessible);
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10).len(), 1);
        let watches = Watches::overlap(&db, &options).unwrap();
        assert!(watches.sound && watches.failed.is_empty());
        assert!(watches.watcher.is_watching(&denied));
    }

    #[test]
    fn a_new_unreadable_directory_is_saved_and_is_not_retried() {
        let fixture = Fixture::on_disk("denied-new");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let mut connection = open_writer(&db).unwrap();
        scan(&mut connection, &options, true);
        let denied = root.join("denied");
        std::fs::create_dir(&denied).unwrap();
        let _permissions = DeniedDirectory::new(denied.clone());
        let mut watches = Watches::new().unwrap();
        let mut deadline = None;
        apply_watch_paths(
            &mut connection,
            &mut watches,
            &HashSet::from([denied.clone()]),
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &RemoteMounts::empty(),
            &|_| false,
            &test_bits(),
            WatchStop {
                stop: &AtomicBool::new(false),
                deadline: &mut deadline,
            },
        )
        .unwrap()
        .unwrap();
        assert!(saved_directories(&connection).unwrap()[&denied].inaccessible);
        assert!(watches.sound && watches.failed.is_empty());
        let overlap = Watches::overlap(&db, &options).unwrap();
        assert!(overlap.sound && overlap.failed.is_empty());
        watches.failed.insert(
            denied.clone(),
            WatchRetry {
                next_attempt: std::time::Instant::now(),
                delay: Duration::from_secs(1),
                capacity_limited: false,
            },
        );
        watches.add(&denied, true);
        assert!(watches.sound && watches.failed.is_empty());
        remove_under(&mut connection, &denied, false, &[]).unwrap();
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM inaccessible_directories", [], |r| {
                    r.get::<_, usize>(0)
                })
                .unwrap(),
            0
        );
    }

    #[test]
    fn enospc_watch_failure_keeps_even_an_unreadable_directory_unclean() {
        let fixture = Fixture::on_disk("denied-enospc");
        let root = fixture.0.join("root");
        let denied = root.join("denied");
        std::fs::create_dir_all(&denied).unwrap();
        let _permissions = DeniedDirectory::new(denied.clone());
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        watches.record_installation(
            &denied,
            Err(std::io::Error::from_raw_os_error(libc::ENOSPC)),
        );
        assert!(!watches.sound && watches.failed.contains_key(&denied));
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            watches,
        );
        wait_ready(&events);
        handle.stop();
        assert!(stopped_unsound(&db));
    }

    #[test]
    fn permission_watch_errors_on_readable_directories_still_lose_coverage() {
        let fixture = Fixture::new("readable-watch-error");
        for error in [libc::EACCES, libc::EPERM] {
            let mut watches = Watches::new().unwrap();
            assert!(!watches.record_installation(
                &fixture.0,
                Err(std::io::Error::from_raw_os_error(error))
            ));
            assert!(!watches.sound && watches.failed.contains_key(&fixture.0));
        }
    }

    #[test]
    fn losing_read_permission_removes_previously_indexed_children() {
        let fixture = Fixture::on_disk("denied-after-scan");
        let root = fixture.0.join("root");
        let denied = root.join("denied");
        std::fs::create_dir_all(denied.join("sub")).unwrap();
        std::fs::write(denied.join("sub/rel.txt"), b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root],
            hidden: true,
            exclude: Vec::new(),
        };
        let mut connection = open_writer(&db).unwrap();
        scan(&mut connection, &options, true);
        let _permissions = DeniedDirectory::new(denied.clone());
        let mut watches = Watches::new().unwrap();
        let (total, _) = reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |p| {
            watches.add(p, false)
        })
        .unwrap()
        .unwrap();
        assert_eq!(total, 2);
        assert!(watches.sound && watches.failed.is_empty());
        let saved = saved_directories(&connection).unwrap();
        assert!(saved[&denied].inaccessible);
        assert!(!saved.contains_key(&denied.join("sub")));
        assert!(IndexReader::open(&db).unwrap().search("rel", 10).is_empty());
        assert_fts(&connection);
    }

    #[test]
    fn forgetting_watches_preserves_siblings_and_handles_a_missing_parent_watch() {
        let fixture = Fixture::new("forget-byte-range");
        let root = fixture.0.join("a");
        let child = root.join("sub");
        let sibling = fixture.0.join("a-b");
        let non_utf8 = root.join(OsStr::from_bytes(b"\xff"));
        for path in [&child, &sibling, &non_utf8] {
            std::fs::create_dir_all(path).unwrap();
        }
        let mut watches = Watches::new().unwrap();
        for path in [&root, &child, &sibling, &non_utf8] {
            watches.add(path, false);
        }
        watches.forget(&root);
        assert!(watches.watcher.is_watching(&sibling));
        assert_eq!(watches.watcher.len(), 1);
        watches.add(&child, false);
        watches.forget(&root);
        assert!(watches.watcher.is_watching(&sibling));
        assert_eq!(watches.watcher.len(), 1);
        watches.forget(Path::new("/"));
        assert_eq!(watches.watcher.len(), 0);
        assert!(watches.sound);
    }

    #[test]
    fn stopping_drains_a_finite_file_batch_without_forcing_a_full_scan() {
        let fixture = Fixture::new("stop-finite");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        let (tx, notifications) = mpsc::channel();
        watches.rx = notifications;
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            watches,
        );
        wait_ready(&events);
        let file = root.join("rel.txt");
        std::fs::write(&file, b"finite").unwrap();
        tx.send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Modify(
            notify::event::ModifyKind::Any,
        ))
        .add_path(file))))
            .unwrap();
        handle.stop();
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10).len(), 1);
        assert!(
            !sidecar(&db, ".running").exists(),
            "a fully drained finite batch must close cleanly"
        );
    }

    #[test]
    fn a_new_directory_walk_honors_cancellation_before_certifying_it() {
        let fixture = Fixture::new("cancel-new-directory");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        for n in 0..10 {
            std::fs::write(root.join(format!("rel-{n}")), b"x").unwrap();
        }
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        let mut watches = Watches::new().unwrap();
        let stop = AtomicBool::new(false);
        let visited = Cell::new(0);
        let result = apply_watch_paths(
            &mut connection,
            &mut watches,
            &HashSet::from([root]),
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &RemoteMounts::empty(),
            &|_| {
                visited.set(visited.get() + 1);
                if visited.get() == 3 {
                    stop.store(true, Ordering::Relaxed);
                }
                false
            },
            &test_bits(),
            WatchStop {
                stop: &stop,
                deadline: &mut None,
            },
        )
        .unwrap();
        assert_eq!(
            result, None,
            "an interrupted walk must leave the session dirty"
        );
        assert!(visited.get() < 10, "cancellation must interrupt the walk");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn full_scans_do_not_lower_the_watcher_or_checkpoint_thread_priority() {
        let (fixture, db) = temp_db("priority-isolation");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let mut connection = open_writer(&db).unwrap();
        let mut watches = Watches::new().unwrap();
        // SAFETY: read-only scalar syscalls targeting the current thread.
        let priority = || unsafe {
            (
                libc::getpriority(libc::PRIO_PROCESS, 0),
                libc::syscall(libc::SYS_ioprio_get, 1, 0),
            )
        };
        let original = priority();
        assert!(background_reconcile(
            &mut connection,
            &mut watches,
            &IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            &AtomicBool::new(false),
            true,
            |_| {}
        )
        .unwrap()
        .is_some());
        assert_eq!(priority(), original);
        std::fs::write(sidecar(&db, ".running"), b"running").unwrap();
        finish_clean(&connection, &db).unwrap();
        assert_eq!(priority(), original);
    }

    #[test]
    fn a_failed_watch_is_retried_without_another_filesystem_event() {
        let fixture = Fixture::new("watch-retry");
        let root = fixture.0.join("root");
        let missing = root.join("missing");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        std::fs::create_dir(&missing).unwrap();
        watches.record_installation(
            &missing,
            Err(std::io::Error::from_raw_os_error(libc::EIO)),
        );
        let (_tx, notifications) = mpsc::channel();
        // Ignore real OS events: only the failed-installation retry can find it.
        watches.rx = notifications;
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            watches,
        );
        wait_ready(&events);
        std::fs::write(missing.join("rel.txt"), b"retry").unwrap();
        wait_updated(&events);
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10).len(), 1);
        handle.stop();
        assert!(
            stopped_unsound(&db),
            "a previous coverage gap stays dirty"
        );
    }

    #[test]
    fn an_error_in_the_daily_check_is_followed_by_ready_on_recovery() {
        let fixture = Fixture::new("daily-error");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let connection = open_raw(&db).unwrap();
        connection
            .execute_batch("ALTER TABLE scan_state RENAME TO temporarily_unavailable")
            .unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            IndexEvent::Error(_)
        ));
        connection
            .execute_batch("ALTER TABLE temporarily_unavailable RENAME TO scan_state")
            .unwrap();
        wait_ready(&rx);
        handle.stop();
    }

    #[test]
    fn a_full_scan_of_an_empty_mount_invalidates_descendant_signatures() {
        let fixture = Fixture::new("empty-mount");
        let root = fixture.0.join("root");
        let detached = fixture.0.join("detached");
        std::fs::create_dir_all(root.join("nested/deep")).unwrap();
        std::fs::write(root.join("nested/deep/rel.txt"), b"kept").unwrap();
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        scan(&mut connection, &options, true);
        std::fs::rename(&root, &detached).unwrap();
        std::fs::create_dir(&root).unwrap();
        scan(&mut connection, &options, false);
        assert_eq!(saved_directories(&connection).unwrap().len(), 1);
        std::fs::remove_dir(&root).unwrap();
        std::fs::rename(&detached, &root).unwrap();
        let (total, _) =
            reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |_| {
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(total, 4);
        assert_eq!(
            IndexReader::open(&fixture.0.join("index.sqlite"))
                .unwrap()
                .search("rel", 10)
                .len(),
            1
        );
        assert_fts(&connection);
    }

    fn injected_watcher(
        db: &Path,
        options: IndexerOptions,
        watches: Watches,
    ) -> (IndexerHandle, Receiver<IndexEvent>) {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let interested = Arc::new(AtomicBool::new(false));
        let updates = interested.clone();
        let watched_size_roots = Arc::new(Mutex::new(Vec::new()));
        let size_roots = watched_size_roots.clone();
        let (tx, rx) = mpsc::channel();
        let control = Arc::new(Mutex::new(None));
        let pending_tags = Arc::new(Mutex::new(None));
        let worker_control = control.clone();
        let worker_tags = pending_tags.clone();
        let db = db.to_path_buf();
        let thread = std::thread::spawn(move || {
            run_indexer(
                &db,
                &options,
                &stopping,
                &tx,
                &|| {},
                &updates,
                &size_roots,
                RunMode {
                    force: false,
                    startup: true,
                    watches: Some(watches),
                    control: worker_control,
                    pending_tags: worker_tags,
                },
            )
            .unwrap();
        });
        (
            IndexerHandle {
                stop,
                repaint_on_update: interested,
                watched_size_roots,
                thread,
                control,
                pending_tags,
            },
            rx,
        )
    }

    #[test]
    fn stopping_finishes_even_with_a_continuous_event_producer() {
        let fixture = Fixture::new("stop-flood");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        let (tx, notifications) = mpsc::channel();
        watches.rx = notifications;
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            watches,
        );
        wait_ready(&events);
        let producing = Arc::new(AtomicBool::new(true));
        let keep_going = producing.clone();
        let (started, producing_events) = mpsc::channel();
        for _ in 0..10_000 {
            tx.send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Modify(
                notify::event::ModifyKind::Any,
            ))
            .add_path(root.join("download")))))
                .unwrap();
        }
        let producer = std::thread::spawn(move || {
            started.send(()).unwrap();
            while keep_going.load(Ordering::Relaxed) {
                if tx
                    .send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Modify(
                        notify::event::ModifyKind::Any,
                    ))
                    .add_path(root.join("download")))))
                    .is_err()
                {
                    break;
                }
            }
        });
        producing_events.recv().unwrap();
        let (done, stopped) = mpsc::channel();
        let join = std::thread::spawn(move || {
            handle.stop();
            done.send(()).unwrap();
        });
        let bounded = stopped.recv_timeout(Duration::from_secs(2)).is_ok();
        producing.store(false, Ordering::Relaxed);
        producer.join().unwrap();
        join.join().unwrap();
        assert!(bounded, "stop must finish while events are still arriving");
    }

    #[test]
    fn sizes_invalidate_index_preserves_paths_without_database_changes() {
        let fixture = Fixture::new("size-paths");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("parent")).unwrap();
        let file = root.join("parent/file");
        std::fs::write(&file, b"before").unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        let (tx, notifications) = mpsc::channel();
        watches.rx = notifications;
        let (handle, events) = injected_watcher(&db, IndexerOptions {
            tag_bits: test_bits(), roots: vec![root.clone()], hidden: true,
            exclude: Vec::new(),
        }, watches);
        wait_ready(&events);
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, b"AFTER!").unwrap();
        std::fs::File::open(&file).unwrap().set_modified(mtime).unwrap();
        let excluded = root.join("target/deep/file");
        tx.send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Data(
            notify::event::DataChange::Any))).add_path(file.clone()).add_path(excluded.clone())))).unwrap();
        loop {
            match events.recv_timeout(Duration::from_secs(10)).unwrap() {
                IndexEvent::Updated(paths) => {
                    assert!(paths.contains(&file));
                    assert!(paths.contains(&excluded), "size cache includes excluded paths");
                    break;
                }
                IndexEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        handle.stop();
    }

    #[test]
    fn sizes_invalidate_index_rescan_names_only_affected_roots() {
        let fixture = Fixture::new("size-rescan");
        let root = fixture.0.join("root");
        let other = fixture.0.join("other");
        std::fs::create_dir_all(root.join("parent")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let mut watches = Watches::new().unwrap();
        let (tx, notifications) = mpsc::channel();
        watches.rx = notifications;
        let (handle, events) = injected_watcher(&fixture.0.join("index.sqlite"), IndexerOptions {
            tag_bits: test_bits(), roots: vec![root.clone(), other], hidden: true,
            exclude: Vec::new(),
        }, watches);
        wait_ready(&events);
        tx.send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Other)
            .set_flag(notify::event::Flag::Rescan).add_path(root.join("parent"))))).unwrap();
        loop {
            if let IndexEvent::Rescan(paths) = events.recv_timeout(Duration::from_secs(10)).unwrap() {
                assert_eq!(paths, vec![root.clone()]);
                break;
            }
        }
        handle.stop();
    }

    #[test]
    fn sizes_invalidate_index_directory_rename_forgets_both_paths() {
        let fixture = Fixture::new("size-rename");
        let root = fixture.0.join("root");
        let from = root.join("from");
        let to = root.join("to");
        std::fs::create_dir_all(&from).unwrap();
        let mut watches = Watches::new().unwrap();
        let (tx, notifications) = mpsc::channel();
        watches.rx = notifications;
        let (handle, events) = injected_watcher(&fixture.0.join("index.sqlite"), IndexerOptions {
            tag_bits: test_bits(), roots: vec![root], hidden: true,
            exclude: Vec::new(),
        }, watches);
        wait_ready(&events);
        std::fs::rename(&from, &to).unwrap();
        tx.send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::Both))).add_path(from.clone()).add_path(to.clone())))).unwrap();
        loop {
            if let IndexEvent::Rescan(paths) = events.recv_timeout(Duration::from_secs(10)).unwrap() {
                assert!(paths.contains(&from));
                assert!(paths.contains(&to));
                break;
            }
        }
        handle.stop();
    }

    #[test]
    fn sizes_invalidate_index_busy_does_not_hold_filesystem_receipts() {
        let fixture = Fixture::new("size-busy");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("parent/deep")).unwrap();
        let file = root.join("parent/deep/file");
        std::fs::write(&file, b"before").unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        let (tx, notifications) = mpsc::channel();
        watches.rx = notifications;
        let (handle, events) = injected_watcher(&db, IndexerOptions {
            tag_bits: test_bits(), roots: vec![root], hidden: true,
            exclude: Vec::new(),
        }, watches);
        wait_ready(&events);
        let lock = open_raw(&db).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        std::fs::write(&file, b"after-with-different-size").unwrap();
        tx.send(WatcherMsg::Fs(Ok(notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Data(
            notify::event::DataChange::Any))).add_path(file.clone())))).unwrap();
        loop {
            if let IndexEvent::Rescan(paths) = events.recv_timeout(Duration::from_secs(15)).unwrap() {
                assert!(paths.contains(&file), "receipt must arrive while writer is still blocked");
                break;
            }
        }
        lock.execute_batch("ROLLBACK").unwrap();
        handle.stop();
    }

    #[test]
    fn overflow_does_not_certify_a_clean_session() {
        let fixture = Fixture::new("overflow");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        let (tx, notifications) = mpsc::channel();
        watches.rx = notifications;
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            watches,
        );
        wait_ready(&events);
        tx.send(WatcherMsg::Fs(Ok(
            notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan)
        )))
        .unwrap();
        handle.stop();
        assert!(
            stopped_unsound(&db),
            "overflow must force the next full scan"
        );
    }

    #[test]
    fn an_unsound_stop_is_no_crash_and_skips_the_next_integrity_check() {
        let fixture = Fixture::new("unsound-stop");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        watches.record_installation(
            &root,
            Err(std::io::Error::from_raw_os_error(libc::EIO)),
        );
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions { tag_bits: test_bits(), roots: vec![root], hidden: true, exclude: Vec::new() },
            watches,
        );
        wait_ready(&events);
        handle.stop();
        assert!(stopped_unsound(&db));
    }

    #[test]
    fn a_stop_interrupts_the_integrity_check() {
        let fixture = Fixture::new("health-stop");
        let connection = Connection::open(fixture.0.join("slow.sqlite")).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE t(x TEXT); WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<400000)
                 INSERT INTO t SELECT hex(randomblob(32)) FROM n; CREATE INDEX t_x ON t(x);",
            )
            .unwrap();
        let started = std::time::Instant::now();
        let result = healthy(&connection, &AtomicBool::new(true));
        assert!(matches!(
            result,
            Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::OperationInterrupted
        ));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn failed_watch_installation_does_not_certify_a_clean_session() {
        let fixture = Fixture::new("failed-watch");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut watches = Watches::new().unwrap();
        watches.record_installation(
            &root,
            Err(std::io::Error::from_raw_os_error(libc::EIO)),
        );
        let (handle, events) = injected_watcher(
            &db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            watches,
        );
        wait_ready(&events);
        handle.stop();
        assert!(
            stopped_unsound(&db),
            "failed watch must force the next full scan"
        );
    }

    #[test]
    fn obsolete_generations_and_their_sidecars_are_removed_at_startup() {
        let (fixture, db) = temp_db("generation-cleanup");
        let original = open_writer(&db).unwrap();
        let first = discard_corrupt(&db, original).unwrap();
        let old = PathBuf::from(first.path().unwrap());
        let second = discard_corrupt(&db, first).unwrap();
        let current = PathBuf::from(second.path().unwrap());
        drop(second);
        for suffix in ["-wal", "-shm"] {
            std::fs::write(sidecar(&old, suffix), b"obsolete").unwrap();
        }
        let unrelated = fixture.0.join("unrelated.generation-1.sqlite");
        std::fs::write(&unrelated, b"keep").unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        handle.stop();
        assert!(!old.exists(), "obsolete generation must be removed");
        assert!(!sidecar(&old, "-wal").exists());
        assert!(!sidecar(&old, "-shm").exists());
        assert!(current.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn watcher_corruption_is_rebuilt_once_and_existing_readers_reconnect() {
        let fixture = Fixture::new("watch-corruption");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let file = root.join("rel.txt");
        std::fs::write(&file, b"old").unwrap();
        for n in 0..BATCH_SIZE {
            std::fs::write(root.join(format!("filler-{n}")), b"x").unwrap();
        }
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.search("rel", 10).len(), 1);
        let connection = open_raw(&db).unwrap();
        connection
            .execute(
                "INSERT INTO entries_fts(entries_fts) VALUES('delete-all')",
                [],
            )
            .unwrap();
        std::fs::remove_file(&file).unwrap();
        wait_error_after_size_receipt(&rx, &file);
        let mut recovered = false;
        let mut progress = 0;
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(IndexEvent::Progress { scanned }) => progress = scanned,
                Ok(IndexEvent::Ready { .. }) => {
                    recovered = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(
            recovered,
            "corrupt watcher must rebuild instead of retrying forever"
        );
        assert!(
            progress >= BATCH_SIZE,
            "recovery must publish scan progress before Ready"
        );
        assert!(reader.search("rel", 10).is_empty());
        assert_fts(&open_raw(&db).unwrap());
        let generation = std::fs::read_link(&db).unwrap();
        std::fs::write(&file, b"again").unwrap();
        wait_updated(&rx);
        let replacement = open_raw(&db).unwrap();
        replacement
            .execute(
                "INSERT INTO entries_fts(entries_fts) VALUES('delete-all')",
                [],
            )
            .unwrap();
        std::fs::remove_file(&file).unwrap();
        wait_error_after_size_receipt(&rx, &file);
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            IndexEvent::Error(message) => assert!(message.contains("corrupted again")),
            _ => panic!("a second corruption must stop automatic recovery"),
        }
        assert_eq!(std::fs::read_link(&db).unwrap(), generation);
        handle.stop();
        assert!(sidecar(&db, ".running").exists());
    }

    #[test]
    fn directory_reconciliation_supports_the_filesystem_root() {
        let (_fixture, db) = temp_db("root-children");
        let mut connection = open_writer(&db).unwrap();
        let mut pending = Pending::new(&test_bits());
        for path in ["/", "/a", "/a/nested", "/b"] {
            pending
                .upserts
                .push((PathBuf::from(path), EntryKind::Dir, 0, None, 0));
        }
        apply_batch(&mut connection, &pending).unwrap();
        assert_eq!(
            direct_children(&connection, Path::new("/")).unwrap(),
            [PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    #[test]
    fn a_symlink_used_as_an_explicit_root_keeps_its_indexed_children() {
        let fixture = Fixture::new("symlink-root");
        let target = fixture.0.join("target-dir");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("rel.txt"), b"old").unwrap();
        let root = fixture.0.join("root-link");
        std::os::unix::fs::symlink(&target, &root).unwrap();
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root],
            hidden: true,
            exclude: Vec::new(),
        };
        assert_eq!(scan(&mut connection, &options, true), 2);
        let (total, stats) =
            reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |_| {
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(stats.reread, 0);
        assert_fts(&connection);
    }

    #[test]
    fn quick_scan_does_not_read_unchanged_directories_or_rewrite_the_database() {
        let fixture = Fixture::new("quick-noop");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/rel.txt"), b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let mut connection = open_writer(&db).unwrap();
        scan(&mut connection, &options, true);
        // An in-place edit leaves directory names/mtime unchanged. The quick
        // pass deliberately defers it to the daily full scan.
        std::fs::write(root.join("sub/rel.txt"), b"longer").unwrap();
        let before = connection.total_changes();
        let (total, stats) =
            reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |_| {
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(total, 3);
        assert_eq!(stats.directories, 2);
        assert_eq!(stats.reread, 0);
        assert_eq!(stats.files, 0);
        assert_eq!(connection.total_changes(), before);
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10)[0].size, 3);
    }

    #[test]
    fn reopening_a_clean_index_performs_no_persistent_database_writes() {
        let fixture = Fixture::new("clean-reopen");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("rel.txt"), b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root],
            hidden: true,
            exclude: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let first = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        wait_ready(&rx);
        first.stop();
        let observer = open_raw(&db).unwrap();
        let version: i64 = observer
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let second = spawn_indexer(db, options, None, tx, || {});
        wait_ready(&rx);
        wait_ready(&rx);
        assert_eq!(
            observer
                .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            version
        );
        second.stop();
    }

    #[test]
    fn root_handoff_captures_an_in_place_edit_before_the_new_scan() {
        let fixture = Fixture::new("handoff");
        let kept = fixture.0.join("kept");
        let removed = fixture.0.join("removed");
        let added = fixture.0.join("added");
        for root in [&kept, &removed, &added] {
            std::fs::create_dir(root).unwrap();
        }
        std::fs::write(kept.join("rel.txt"), b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let first = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![kept.clone(), removed],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let path = kept.join("rel.txt");
        let edited = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        let second = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![kept, added],
                hidden: true,
                exclude: Vec::new(),
            },
            Some(first),
            tx,
            move || {
                // Ready(saved) is sent after the old watcher stops, before scanning.
                if !edited.swap(true, Ordering::Relaxed) {
                    std::fs::write(&path, b"longer").unwrap();
                }
            },
        );
        wait_ready(&rx);
        wait_ready(&rx);
        wait_updated(&rx);
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10)[0].size, 6);
        second.stop();
    }

    #[test]
    fn a_file_replacing_a_directory_removes_all_old_descendants() {
        let fixture = Fixture::new("replace-dir");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("out/nested")).unwrap();
        std::fs::write(root.join("out/nested/obsolete.txt"), b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let mut connection = open_writer(&db).unwrap();
        scan(&mut connection, &options, true);
        std::fs::remove_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("out"), b"file").unwrap();
        reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |_| {
            false
        })
        .unwrap()
        .unwrap();
        let reader = IndexReader::open(&db).unwrap();
        assert!(reader.search("obsolete", 10).is_empty());
        assert_eq!(reader.search("out", 10)[0].kind, EntryKind::File);
        assert_eq!(reader.count(), 2);
        assert_fts(&connection);
    }

    #[test]
    fn quick_scan_reconciles_offline_creations_deletions_and_a_renamed_folder() {
        let fixture = Fixture::new("quick-changes");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("old-folder")).unwrap();
        std::fs::create_dir(root.join("unchanged")).unwrap();
        std::fs::write(root.join("old-folder/rel.txt"), b"old").unwrap();
        for n in 0..100 {
            std::fs::write(root.join(format!("deleted-{n}.txt")), b"x").unwrap();
        }
        let db = fixture.0.join("index.sqlite");
        let mut connection = open_writer(&db).unwrap();
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        scan(&mut connection, &options, true);
        for n in 0..100 {
            std::fs::remove_file(root.join(format!("deleted-{n}.txt"))).unwrap();
            std::fs::write(root.join(format!("created-{n}.txt")), b"y").unwrap();
        }
        std::fs::rename(root.join("old-folder"), root.join("new-folder")).unwrap();
        let (total, stats) =
            reconcile_quick(&mut connection, &options, &AtomicBool::new(false), |_| {
                false
            })
            .unwrap()
            .unwrap();
        assert_eq!(total, 104);
        assert_eq!(stats.reread, 2);
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.search("created", 200).len(), 100);
        assert!(reader.search("deleted", 200).is_empty());
        assert_eq!(
            reader.search("rel", 10)[0].path,
            root.join("new-folder/rel.txt")
        );
        assert!(reader
            .search_in("rel", 10, Some(&root.join("old-folder")))
            .is_empty());
        assert_fts(&connection);
    }

    /// Both passes read the saved folders in pages and write only what
    /// differs. They have to end where a build from nothing ends.
    #[test]
    fn both_passes_end_where_a_first_build_does() {
        type Contents = (Vec<(Vec<u8>, i64, i64)>, Vec<(PathBuf, DirSignature)>);
        fn contents(connection: &Connection) -> Contents {
            let entries = connection
                .prepare("SELECT path,kind,mtime FROM entries ORDER BY path")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let mut folders: Vec<_> = saved_directories(connection).unwrap().into_iter().collect();
            folders.sort_by(|a, b| a.0.cmp(&b.0));
            (entries, folders)
        }
        for quick in [true, false] {
            let fixture = Fixture::new("pass-or-build");
            let (one, two) = (fixture.0.join("one"), fixture.0.join("two"));
            for folder in ["a/deep/er", "b/in", "c/gone/too", "d/in", "e", "z/kept/in"] {
                std::fs::create_dir_all(one.join(folder)).unwrap();
                std::fs::write(one.join(folder).join("file"), b"x").unwrap();
            }
            std::fs::create_dir_all(two.join("never/saved")).unwrap();
            let options = |roots: &[&PathBuf]| IndexerOptions {
                tag_bits: test_bits(),
                roots: roots.iter().map(|root| root.to_path_buf()).collect(),
                hidden: true,
                exclude: Vec::new(),
            };
            let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
            scan(&mut connection, &options(&[&one]), true);

            std::fs::rename(one.join("b"), one.join("0-now-first")).unwrap();
            std::fs::remove_dir_all(one.join("c/gone")).unwrap();
            std::fs::remove_dir_all(one.join("d")).unwrap();
            std::fs::write(one.join("d"), b"now a file").unwrap();
            std::fs::remove_file(one.join("a/deep/er/file")).unwrap();
            std::fs::create_dir_all(one.join("a/deep/er/file/now/folders")).unwrap();
            std::fs::create_dir_all(one.join("e/new/nest/ed")).unwrap();
            let _denied = DeniedDirectory::new(one.join("z/kept"));

            let after = options(&[&one, &two]);
            if quick {
                reconcile_quick(&mut connection, &after, &AtomicBool::new(false), |path| {
                    std::fs::read_dir(path).is_err_and(|e| permission_denied(&e))
                })
                .unwrap()
                .unwrap();
            } else {
                scan(&mut connection, &after, false);
            }
            let mut built = open_writer(&fixture.0.join("built.sqlite")).unwrap();
            scan(&mut built, &after, true);
            assert_eq!(contents(&connection), contents(&built), "quick: {quick}");
            assert_fts(&connection);
        }
    }

    #[test]
    fn an_unclean_shutdown_forces_full_file_metadata_reconciliation() {
        let fixture = Fixture::new("crash-scan");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("rel.txt"), b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        wait_ready(&rx);
        handle.stop();
        assert!(!sidecar(&db, ".running").exists());
        open_raw(&db)
            .unwrap()
            .execute("UPDATE scan_state SET clean_shutdown_at=0", [])
            .unwrap();
        std::fs::write(root.join("rel.txt"), b"missing clean receipt").unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        wait_ready(&rx);
        assert_eq!(
            IndexReader::open(&db).unwrap().search("rel", 10)[0].size,
            21
        );
        handle.stop();
        std::fs::write(root.join("rel.txt"), b"longer after crash").unwrap();
        std::fs::write(sidecar(&db, ".running"), b"simulated crash").unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(db.clone(), options, None, tx, || {});
        wait_ready(&rx);
        wait_ready(&rx);
        assert_eq!(
            IndexReader::open(&db).unwrap().search("rel", 10)[0].size,
            18
        );
        handle.stop();
        assert!(!sidecar(&db, ".running").exists());
    }

    #[test]
    fn the_daily_full_scan_refreshes_in_place_edits() {
        let fixture = Fixture::new("daily-scan");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("rel.txt"), b"old").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        wait_ready(&rx);
        handle.stop();
        open_raw(&db)
            .unwrap()
            .execute("UPDATE scan_state SET last_full_scan_at=0", [])
            .unwrap();
        std::fs::write(root.join("rel.txt"), b"longer").unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(db.clone(), options, None, tx, || {});
        wait_ready(&rx);
        wait_ready(&rx);
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10)[0].size, 3);
        wait_ready(&rx);
        assert_eq!(IndexReader::open(&db).unwrap().search("rel", 10)[0].size, 6);
        handle.stop();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn background_scans_use_idle_cpu_and_io_priority_on_their_thread() {
        std::thread::spawn(|| {
            background_priority();
            // SAFETY: read-only scalar syscalls targeting the current thread.
            unsafe {
                assert_eq!(libc::getpriority(libc::PRIO_PROCESS, 0), 19);
                assert_eq!((libc::syscall(libc::SYS_ioprio_get, 1, 0) >> 13) & 7, 3);
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn replacing_a_database_cannot_unlink_the_new_wal() {
        let (_fixture, db) = temp_db("generation");
        let connection = open_writer(&db).unwrap();
        let original_file = connection.path().unwrap().to_owned();
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.count(), 0);
        let mut replacement = discard_corrupt(&db, connection).unwrap();
        assert_ne!(
            replacement.path().unwrap(),
            original_file,
            "SQLite generations must never share a WAL pathname"
        );
        replacement
            .execute_batch("CREATE UNIQUE INDEX idx_path ON entries(path)")
            .unwrap();
        let mut pending = Pending::new(&test_bits());
        pending
            .upserts
            .push((PathBuf::from("/rel-new"), EntryKind::File, 10, None, 0));
        apply_batch(&mut replacement, &pending).unwrap();
        assert_eq!(reader.search("rel-new", 10).len(), 1);
        // Closing the old reader used to unlink the replacement's live WAL.
        let independent = IndexReader::open(&db).unwrap();
        assert_eq!(independent.search("rel-new", 10).len(), 1);
        pending.upserts[0].2 = 20;
        apply_batch(&mut replacement, &pending).unwrap();
        assert_eq!(independent.search("rel-new", 10)[0].size, 20);
        assert_fts(&replacement);
    }

    #[test]
    fn rebuild_does_not_emit_a_first_run_welcome() {
        let fixture = Fixture::new("welcome");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root],
            hidden: true,
            exclude: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let first = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            IndexEvent::Started { fresh: true }
        ));
        wait_ready(&rx);
        first.stop();
        let (tx, rx) = mpsc::channel();
        let rebuild = spawn_rebuild(db.clone(), options.clone(), None, tx, || {});
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            IndexEvent::Started { fresh: false }
        ));
        wait_ready(&rx);
        rebuild.stop();
        open_raw(&db)
            .unwrap()
            .pragma_update(None, "user_version", 2)
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let upgrade = spawn_indexer(db, options, None, tx, || {});
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            IndexEvent::Started { fresh: false }
        ));
        wait_ready(&rx);
        upgrade.stop();
    }

    #[test]
    fn an_existing_empty_database_is_not_a_first_run() {
        let fixture = Fixture::new("empty-existing");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        std::fs::write(&db, []).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db,
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            IndexEvent::Started { fresh: false }
        ));
        wait_ready(&rx);
        handle.stop();
    }

    #[test]
    fn watcher_reinstalls_a_directory_recreated_in_one_batch() {
        let fixture = Fixture::new("recreated-watch");
        let root = fixture.0.join("root");
        let out = root.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        std::fs::remove_dir(&out).unwrap();
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("first.txt"), b"first").unwrap();
        wait_updated(&rx);
        std::fs::write(out.join("second.txt"), b"second").unwrap();
        wait_updated(&rx);
        assert_eq!(
            IndexReader::open(&db).unwrap().search("second", 10).len(),
            1
        );
        handle.stop();
    }

    #[test]
    fn watcher_retries_after_busy_and_errors_always_repaint() {
        let fixture = Fixture::new("busy-watch");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let repaints = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let repaint_count = repaints.clone();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            move || {
                repaint_count.fetch_add(1, Ordering::Relaxed);
            },
        );
        wait_ready(&rx);
        let before = repaints.load(Ordering::Relaxed);
        let lock = open_raw(&db).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        std::fs::write(root.join("retry.txt"), b"retry").unwrap();
        wait_error_after_size_receipt(&rx, &root.join("retry.txt"));
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while repaints.load(Ordering::Relaxed) <= before && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        assert!(repaints.load(Ordering::Relaxed) > before);
        lock.execute_batch("ROLLBACK").unwrap();
        wait_updated(&rx);
        assert_eq!(IndexReader::open(&db).unwrap().search("retry", 10).len(), 1);
        std::fs::write(root.join("later.txt"), b"later").unwrap();
        wait_updated(&rx);
        assert_eq!(IndexReader::open(&db).unwrap().search("later", 10).len(), 1);
        handle.stop();
    }

    fn temp_db(tag: &str) -> (Fixture, PathBuf) {
        let fixture = Fixture::new(tag);
        let path = fixture.0.join("index.sqlite");
        (fixture, path)
    }

    fn wait_error_after_size_receipt(events: &Receiver<IndexEvent>, path: &Path) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut invalidated = false;
        loop {
            match events.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).unwrap() {
                IndexEvent::Rescan(paths) => {
                    assert!(paths.iter().any(|p| p == path), "receipt omitted {path:?}");
                    invalidated = true;
                }
                IndexEvent::Error(_) => {
                    assert!(invalidated, "size invalidation must not wait for database recovery");
                    return;
                }
                _ => panic!("expected size invalidation followed by database error"),
            }
        }
    }

    fn wait_ready(events: &Receiver<IndexEvent>) -> usize {
        loop {
            match events
                .recv_timeout(Duration::from_secs(10))
                .expect("the indexer went quiet")
            {
                IndexEvent::Ready { total } => return total,
                IndexEvent::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
    }

    #[test]
    fn unchanged_batches_do_not_rewrite_rows_or_fts() {
        let (_fixture, db) = temp_db("unchanged");
        let mut connection = open_writer(&db).unwrap();
        let mut pending = Pending::new(&test_bits());
        pending.upserts.push((
            PathBuf::from("/root/relatorio.txt"),
            EntryKind::File,
            10,
            None,
            0,
        ));
        apply_batch(&mut connection, &pending).unwrap();
        let before = connection.total_changes();
        apply_batch(&mut connection, &pending).unwrap();
        assert_eq!(
            connection.total_changes() - before,
            0,
            "unchanged rows must remain untouched"
        );
    }

    #[test]
    fn exclusions_cover_ancestors_and_relative_paths() {
        for path in [
            "/home/a/x/target/debug/foo",
            "/home/a/.local/share/Trash/files/a",
            "/home/a/.cargo/registry/src/a",
            "/home/a/.cache/sub/file",
        ] {
            assert!(is_excluded(Path::new(path)), "{path}");
        }
        for path in [
            "/home/a/targeted/file",
            "/home/a/.cargo/bin/tool",
            "/proc-data/a",
            "/run/media/a",
        ] {
            assert!(!is_excluded(Path::new(path)), "{path}");
        }
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn on_disk(tag: &str) -> Self {
            // A worktree builds into its own CARGO_TARGET_DIR, off the repo.
            let base = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
                .canonicalize()
                .unwrap();
            // A local (non-symlinked) target is itself excluded by the scanner.
            let base = base.ancestors().find(|p| !is_excluded(p)).unwrap();
            let path = base.join(format!("quack-test-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn new(tag: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "quack-test-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn saved_directories(connection: &Connection) -> rusqlite::Result<HashMap<PathBuf, DirSignature>> {
        let mut pages = SavedDirectories::default();
        std::iter::from_fn(|| pages.next(connection).transpose()).collect()
    }

    fn scan(connection: &mut Connection, options: &IndexerOptions, fresh: bool) -> usize {
        reconcile(
            connection,
            options,
            &AtomicBool::new(false),
            fresh,
            |_| {},
            |_| {},
        )
        .unwrap()
        .unwrap()
    }

    /// A stop before the watcher was sound: no crash marker, a certified
    /// file (no integrity check next), and still a full walk next start.
    fn stopped_unsound(db: &Path) -> bool {
        let connection = Connection::open(db).unwrap();
        let clean_at: i64 = connection
            .query_row("SELECT clean_shutdown_at FROM scan_state WHERE id=1", [], |r| r.get(0))
            .unwrap();
        !sidecar(db, ".running").exists() && certified_database(&connection, db) && clean_at == 0
    }

    #[test]
    fn only_what_is_inside_a_network_drive_met_in_a_root_is_skipped() {
        let table = b"/dev/nvme1n1p3 /home btrfs rw 0 0
rclone: /home/u/.local/share/rclone-gdrive fuse.rclone rw 0 0
/dev/sdb1 /run/media/u/My\\040Drive fuseblk rw 0 0
systemd-1 /home/u/Meus\\040Arquivos autofs rw 0 0
srv:/x /home/u/Meus\\040Arquivos nfs4 rw 0 0
srv:/y /mnt/nas nfs4 rw 0 0
/dev/sdd1 /home/u/crypt fuse.gocryptfs rw 0 0
srv:/z /data/proj/share nfs4 rw 0 0
";
        let roots = [
            PathBuf::from("/home/u"),
            PathBuf::from("/run/media/u"),
            PathBuf::from("/mnt/nas"),
            PathBuf::from("/home/u/Projetos"),
        ];
        let canonical = [None, None, None, Some(PathBuf::from("/data/proj"))];
        let remote = RemoteMounts::parse(table, &roots, &canonical);
        for skipped in [
            "/home/u/.local/share/rclone-gdrive/a",
            "/home/u/Meus Arquivos/x",
            "/home/u/Projetos/share/f",
        ] {
            assert!(remote.skips(Path::new(skipped)), "{skipped}");
        }
        // The drive's folder itself, a root that is a drive, a local FUSE, a lookalike.
        for kept in [
            "/home/u/.local/share/rclone-gdrive",
            "/mnt/nas/a",
            "/home/u/crypt/f",
            "/run/media/u/Meu HD/f",
            "/home/u/rclone-gdrive2/a",
        ] {
            assert!(!remote.skips(Path::new(kept)), "{kept}");
        }
        // A home on NFS is the root itself: nothing under it is skipped.
        let home_on_nfs = RemoteMounts::parse(b"srv:/home /home nfs4 rw 0 0\n", &[PathBuf::from("/home/u")], &[None]);
        assert!(!home_on_nfs.skips(Path::new("/home/u/a")));
    }

    fn assert_fts(connection: &Connection) {
        assert!(healthy(connection, &AtomicBool::new(false)).unwrap());
        let entries: i64 = connection
            .query_row("SELECT count(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        let fts: i64 = connection
            .query_row("SELECT count(*) FROM entries_fts_docsize", [], |r| r.get(0))
            .unwrap();
        assert_eq!(entries, fts);
        connection
            .prepare("SELECT rowid FROM entries_fts WHERE entries_fts MATCH 'rel*' ORDER BY rank")
            .unwrap()
            .query_map([], |r| r.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
    }

    #[test]
    fn a_second_scan_preserves_rows_without_persistent_writes() {
        let fixture = Fixture::new("persistent");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("relatorio.txt"), b"one").unwrap();
        let db = fixture.0.join("index.sqlite");
        let mut connection = open_writer(&db).unwrap();
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let total = scan(&mut connection, &options, true);
        let observer = open_raw(&db).unwrap();
        let version: i64 = observer
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        let before = connection.total_changes();
        assert_eq!(scan(&mut connection, &options, false), total);
        // SQLite includes TEMP seen inserts in total_changes, but no entries,
        // FTS, roots or saved-count rows should be rewritten.
        assert_eq!(connection.total_changes() - before, total as u64);
        assert_eq!(
            observer
                .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            version
        );
        let id: i64 = connection
            .query_row(
                "SELECT id FROM entries WHERE path=?1",
                [path_bytes(&root.join("relatorio.txt"))],
                |r| r.get(0),
            )
            .unwrap();
        let mut update = Pending::new(&test_bits());
        update.upserts.push((
            root.join("relatorio.txt"),
            EntryKind::File,
            20,
            None,
            (1u64 << 4),
        ));
        let before = connection.total_changes();
        apply_batch(&mut connection, &update).unwrap();
        assert_eq!(
            connection.total_changes() - before,
            1,
            "only the metadata row changes"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT id FROM entries WHERE path=?1",
                    [path_bytes(&root.join("relatorio.txt"))],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            id
        );
        assert_fts(&connection);
    }

    #[test]
    #[ignore = "requires a disposable ready DB in QUACK_BENCH_DB"]
    fn replay_saved_metadata_without_persistent_writes() {
        let db =
            PathBuf::from(std::env::var_os("QUACK_BENCH_DB").expect("disposable benchmark DB"));
        let mut connection = open_raw(&db).unwrap();
        let observer = open_raw(&db).unwrap();
        let version: i64 = observer
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        let before = connection.total_changes();
        let started = std::time::Instant::now();
        let mut after = 0i64;
        let mut count = 0;
        loop {
            let rows=connection.prepare_cached("SELECT id,path,kind,size,mtime,tags FROM entries WHERE id>?1 ORDER BY id LIMIT 10000").unwrap()
                .query_map([after],|r|Ok((r.get::<_,i64>(0)?,bytes_path(&r.get::<_,Vec<u8>>(1)?),int_to_kind(r.get(2)?),
                    r.get::<_,i64>(3)? as u64,from_epoch(r.get(4)?),r.get::<_,i64>(5)? as u64))).unwrap()
                .collect::<rusqlite::Result<Vec<_>>>().unwrap();
            if rows.is_empty() {
                break;
            }
            let mut pending = Pending::new(&test_bits());
            for (id, path, kind, size, mtime, tags) in rows {
                after = id;
                pending.upserts.push((path, kind, size, mtime, tags));
            }
            count += pending.upserts.len();
            assert!(!write_batch(&mut connection, &pending, false, false)
                .unwrap()
                .any());
        }
        let changes = connection.total_changes() - before;
        let delta = observer
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
            - version;
        println!("replayed_rows={count}\nreplay_s={:.6}\ntotal_changes={changes}\ndata_version_delta={delta}",started.elapsed().as_secs_f64());
        assert!(
            count >= 1_000_000,
            "use the copied real index for this scale check"
        );
        assert_eq!(changes, 0);
        assert_eq!(delta, 0);
    }

    #[test]
    fn reconciliation_catches_changes_while_closed_and_keeps_fts_valid() {
        let fixture = Fixture::new("offline");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("relatorio.txt"), b"one").unwrap();
        std::fs::write(root.join("removed.txt"), b"remove").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        {
            let mut connection = open_writer(&db).unwrap();
            scan(&mut connection, &options, true);
        }
        std::fs::write(root.join("relatorio.txt"), b"longer").unwrap();
        std::fs::remove_file(root.join("removed.txt")).unwrap();
        std::fs::write(root.join("relatorio-novo.txt"), b"new").unwrap();
        let mut connection = open_writer(&db).unwrap();
        assert_eq!(scan(&mut connection, &options, false), 3);
        assert_eq!(
            IndexReader::open(&db).unwrap().search("removed", 10).len(),
            0
        );
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.search("relatorio", 10).len(), 2);
        assert_eq!(reader.search("relatorio.txt", 10)[0].size, 6);
        assert_fts(&connection);
    }

    #[test]
    fn changing_roots_scans_only_new_roots_and_removes_old_ranges() {
        let fixture = Fixture::new("roots");
        let kept = fixture.0.join("kept");
        let removed = fixture.0.join("removed");
        let added = fixture.0.join("added");
        for root in [&kept, &removed, &added] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("rel.txt"), b"old").unwrap();
        }
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        scan(
            &mut connection,
            &IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![kept.clone(), removed.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            true,
        );
        std::fs::write(kept.join("rel.txt"), b"different").unwrap();
        let mut visited = Vec::new();
        let (total, _) = reconcile_quick(
            &mut connection,
            &IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![kept.clone(), added.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            &AtomicBool::new(false),
            |p| {
                visited.push(p.to_path_buf());
                false
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(total, 4);
        let size: i64 = connection
            .query_row(
                "SELECT size FROM entries WHERE path=?1",
                [path_bytes(&kept.join("rel.txt"))],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            size, 3,
            "kept root must not be scanned again on a config change"
        );
        let gone: i64 = connection
            .query_row(
                "SELECT count(*) FROM entries WHERE path=?1",
                [path_bytes(&removed)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(gone, 0);
        assert!(visited.contains(&kept) && visited.contains(&added));
        assert_fts(&connection);
    }

    #[test]
    fn a_restart_with_multiple_roots_reconciles_every_retained_root() {
        let fixture = Fixture::new("root-order");
        let a = fixture.0.join("a/child");
        let b = fixture.0.join("a-b");
        for root in [&a, &b] {
            std::fs::create_dir_all(root).unwrap();
        }
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        scan(
            &mut connection,
            &IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![a.clone(), b.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            true,
        );
        std::fs::write(a.join("rel.txt"), b"x").unwrap();
        std::fs::write(b.join("rel.txt"), b"x").unwrap();
        assert_eq!(
            scan(
                &mut connection,
                &IndexerOptions {
                    tag_bits: test_bits(),
                    roots: vec![b, a],
                    hidden: true,
                    exclude: Vec::new(),
                },
                false
            ),
            4
        );
        assert_fts(&connection);
    }

    #[test]
    fn removing_a_parent_root_keeps_the_retained_child() {
        let fixture = Fixture::new("overlap");
        let root = fixture.0.join("root");
        let child = root.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("rel.txt"), b"x").unwrap();
        std::fs::write(root.join("gone.txt"), b"x").unwrap();
        std::fs::write(root.join("child-sibling.txt"), b"x").unwrap();
        let mut connection = open_writer(&fixture.0.join("index.sqlite")).unwrap();
        scan(
            &mut connection,
            &IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            true,
        );
        assert_eq!(
            scan(
                &mut connection,
                &IndexerOptions {
                    tag_bits: test_bits(),
                    roots: vec![child],
                    hidden: true,
                    exclude: Vec::new(),
                },
                false
            ),
            2
        );
        assert_fts(&connection);
    }

    fn wait_updated(events: &Receiver<IndexEvent>) {
        loop {
            match events
                .recv_timeout(Duration::from_secs(10))
                .expect("watcher timed out")
            {
                IndexEvent::Updated(_) => return,
                IndexEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
    }

    /// A tag deleted while its bit goes to a new tag, and a tag moved to
    /// another bit by a hand edit: the stored masks follow the map.
    #[test]
    fn a_changed_tag_map_moves_and_clears_stored_bits() {
        let (_fixture, db) = temp_db("tag-map-sync");
        let mut connection = open_writer(&db).unwrap();
        let map = |pairs: &[(&str, u8)]| -> TagBits { pairs.iter().map(|(id, bit)| (id.to_string(), *bit)).collect() };
        sync_tag_map(&mut connection, &map(&[("red", 0), ("old", 5), ("moving", 6)])).unwrap();
        let mut pending = Pending::new(&test_bits());
        pending.upserts.push((PathBuf::from("/d/a.txt"), EntryKind::File, 1, None, 1 | 1 << 5));
        pending.upserts.push((PathBuf::from("/d/b.txt"), EntryKind::File, 1, None, 1 << 6));
        apply_batch(&mut connection, &pending).unwrap();

        // Unchanged map: not a single write.
        let before = connection.total_changes();
        sync_tag_map(&mut connection, &map(&[("red", 0), ("old", 5), ("moving", 6)])).unwrap();
        assert_eq!(connection.total_changes(), before);

        // "old" deleted and its bit given to "new"; "moving" now on bit 9.
        sync_tag_map(&mut connection, &map(&[("red", 0), ("new", 5), ("moving", 9)])).unwrap();
        let reader = IndexReader::open(&db).unwrap();
        assert!(reader.tagged(5, 10).is_empty(), "the new tag lists none of the old one's files");
        assert_eq!(reader.tagged(0, 10).len(), 1);
        assert_eq!(reader.tagged(9, 10).len(), 1);
        assert!(reader.tagged(6, 10).is_empty());
        assert_eq!(reader.count_by_tag(), vec![(0, 1), (9, 1)]);
    }

    /// A tag created while the index runs: the next file the watcher reads
    /// with it gets its bit, with no restart.
    #[test]
    fn a_new_tag_map_reaches_the_running_watcher() {
        let fixture = Fixture::on_disk("tag-map");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let probe = root.join("probe");
        std::fs::write(&probe, b"x").unwrap();
        let xattrs = qk_core::tags::write(&probe, &["red".to_string()]).is_ok();
        std::fs::remove_file(&probe).unwrap();
        if !xattrs {
            return; // nothing to read tags from here
        }
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions { tag_bits: test_bits(), roots: vec![root.clone()], hidden: true, exclude: Vec::new() },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let mut bits = (*test_bits()).clone();
        bits.insert("tq".to_string(), 40);
        handle.set_tag_bits(Arc::new(bits));
        // The loop takes the map on its next turn (every 100 ms at most).
        std::thread::sleep(Duration::from_millis(300));
        let file = root.join("marcado.txt");
        std::fs::write(&file, b"x").unwrap();
        qk_core::tags::write(&file, &["tq".to_string()]).unwrap();
        let reader = IndexReader::open(&db).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while reader.tagged(40, 10).is_empty() && std::time::Instant::now() < until {
            wait_updated(&rx);
        }
        assert_eq!(reader.tagged(40, 10).len(), 1);
        handle.stop();
    }

    #[test]
    fn watcher_discovers_new_directories_excludes_subtrees_and_gates_repaints() {
        let fixture = Fixture::new("watcher");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("x/target/y")).unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let repaints = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = repaints.clone();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root.clone()],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            move || {
                count.fetch_add(1, Ordering::Relaxed);
            },
        );
        assert_eq!(wait_ready(&rx), 2);
        // Ready's wake can race receiving Ready. Synchronize through its count.
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while repaints.load(Ordering::Relaxed) < 2 && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        let before = repaints.load(Ordering::Relaxed);
        std::fs::write(root.join("x/target/y/leak.txt"), b"x").unwrap();
        std::fs::create_dir(root.join("new")).unwrap();
        std::fs::write(root.join("new/relatorio.txt"), b"x").unwrap();
        wait_updated(&rx);
        let reader = IndexReader::open(&db).unwrap();
        assert!(reader.search("leak", 10).is_empty());
        assert_eq!(reader.search("relatorio", 10).len(), 1);
        assert_eq!(
            repaints.load(Ordering::Relaxed),
            before,
            "watcher wakes are disabled by default"
        );
        handle.repaint_on_update.store(true, Ordering::Relaxed);
        std::fs::write(root.join("new/second.txt"), b"x").unwrap();
        wait_updated(&rx);
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while repaints.load(Ordering::Relaxed) == before && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        assert!(repaints.load(Ordering::Relaxed) > before);
        std::fs::rename(root.join("new"), root.join("renamed")).unwrap();
        wait_updated(&rx);
        assert_eq!(
            reader.search("relatorio", 10)[0].path,
            root.join("renamed/relatorio.txt")
        );
        std::fs::write(root.join("renamed/after-move.txt"), b"x").unwrap();
        wait_updated(&rx);
        assert_eq!(reader.search("after-move", 10).len(), 1);
        // A single directory removal must remove descendants and their FTS terms.
        std::fs::remove_dir_all(root.join("renamed")).unwrap();
        wait_updated(&rx);
        assert!(reader.search("relatorio", 10).is_empty());
        handle.stop();
        assert_fts(&open_raw(&db).unwrap());
    }

    #[test]
    fn reopening_publishes_saved_ready_before_reconciliation() {
        let fixture = Fixture::new("ready");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("rel.txt"), b"x").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let first = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        assert_eq!(wait_ready(&rx), 2);
        first.stop();
        std::fs::write(root.join("new.txt"), b"x").unwrap();
        let (tx, rx) = mpsc::channel();
        let second = spawn_indexer(db.clone(), options, None, tx, || {});
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            IndexEvent::Ready { total: 2 }
        ));
        assert_eq!(wait_ready(&rx), 3);
        second.stop();
    }

    #[test]
    fn a_corrupt_header_is_rebuilt_and_existing_readers_reconnect() {
        let fixture = Fixture::new("header");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("rel.txt"), b"x").unwrap();
        let db = fixture.0.join("index.sqlite");
        std::fs::write(&db, b"broken SQLite header").unwrap();
        let reader = IndexReader::open(&db).unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions {
                tag_bits: test_bits(),
                roots: vec![root],
                hidden: true,
                exclude: Vec::new(),
            },
            None,
            tx,
            || {},
        );
        assert_eq!(wait_ready(&rx), 2);
        assert_eq!(reader.search("rel", 10).len(), 1);
        handle.stop();
        assert_fts(&open_raw(&db).unwrap());
    }

    #[test]
    fn explicit_rebuild_and_corrupt_fts_recreate_the_schema() {
        let fixture = Fixture::new("corrupt");
        let root = fixture.0.join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("rel.txt"), b"x").unwrap();
        let db = fixture.0.join("index.sqlite");
        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root],
            hidden: true,
            exclude: Vec::new(),
        };
        let (tx, rx) = mpsc::channel();
        let first = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        wait_ready(&rx);
        first.stop();
        let connection = open_raw(&db).unwrap();
        connection
            .execute("DELETE FROM entries_fts_docsize", [])
            .unwrap();
        drop(connection);
        let (tx, rx) = mpsc::channel();
        let second = spawn_indexer(db.clone(), options.clone(), None, tx, || {});
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            IndexEvent::Ready { .. }
        ));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            IndexEvent::Started { fresh: false }
        ));
        wait_ready(&rx);
        second.stop();
        assert_fts(&open_raw(&db).unwrap());
        let (tx, rx) = mpsc::channel();
        let third = spawn_rebuild(db.clone(), options, None, tx, || {});
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            IndexEvent::Started { fresh: false }
        ));
        wait_ready(&rx);
        third.stop();
        assert_fts(&open_raw(&db).unwrap());
    }

    #[test]
    fn restarts_with_hidden_names_and_stops() {
        let fixture = Fixture::new("restart");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("Fotos")).unwrap();
        std::fs::create_dir_all(root.join(".config")).unwrap();
        std::fs::write(root.join("Fotos/praia.jpg"), b"x").unwrap();
        std::fs::write(root.join(".config/app.toml"), b"x").unwrap();
        std::fs::write(root.join(".bashrc"), b"x").unwrap();
        let (_fixture, db) = temp_db("restart");
        let (tx, rx) = mpsc::channel();

        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: false,
            exclude: Vec::new(),
        };
        let first = spawn_indexer(db.clone(), options, None, tx.clone(), || {});
        // The root, Fotos and praia.jpg.
        assert_eq!(wait_ready(&rx), 3);
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.count_under(&root), 2);

        let options = IndexerOptions {
            tag_bits: test_bits(),
            roots: vec![root.clone()],
            hidden: true,
            exclude: Vec::new(),
        };
        let second = spawn_indexer(db.clone(), options, Some(first), tx, || {});
        assert_eq!(wait_ready(&rx), 3); // Saved count arrives immediately.
        assert_eq!(wait_ready(&rx), 6);
        assert_eq!(reader.count_under(&root), 5);
        assert_eq!(reader.count_under(&root.join(".config")), 1);

        let asked = std::time::Instant::now();
        second.stop();
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "stopping took {:?}",
            asked.elapsed()
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_names_below_the_root_count_as_hidden() {
        let roots = vec![PathBuf::from("/home/a/.local/share/x")];
        assert!(!hidden_below(
            Path::new("/home/a/.local/share/x/foto.jpg"),
            &roots
        ));
        assert!(hidden_below(
            Path::new("/home/a/.local/share/x/.git/HEAD"),
            &roots
        ));
        assert!(!hidden_below(Path::new("/elsewhere/.x"), &roots));
    }

    #[test]
    fn sanitizes_fts_queries() {
        assert_eq!(fts_sanitize("relatorio"), "\"relatorio\"*");
        assert_eq!(fts_sanitize("relat fin"), "\"relat\"* \"fin\"*");
        assert_eq!(fts_sanitize("a\"b"), "\"a b\"*");
        assert_eq!(fts_sanitize("  "), "");
    }

    #[test]
    fn corrupt_match_is_reported_and_falls_back_without_partial_hits() {
        let (_fixture, db) = temp_db("match-error");
        let mut connection = open_writer(&db).unwrap();
        let mut pending = Pending::new(&test_bits());
        pending.upserts.push((
            PathBuf::from("/root/relatorio.txt"),
            EntryKind::File,
            1,
            None,
            0,
        ));
        apply_batch(&mut connection, &pending).unwrap();
        connection
            .execute("UPDATE entries_fts_data SET block=x'00' WHERE id>10", [])
            .unwrap();
        let reader = IndexReader::open(&db).unwrap();
        for _ in 0..2 {
            assert_eq!(
                reader.search("rel", 10).len(),
                1,
                "substring fallback survives an FTS row error"
            );
            assert!(reader.fts_error_logged.load(Ordering::Relaxed));
        }
    }

    #[test]
    fn indexes_and_finds_files_by_prefix() {
        let (_fixture, db) = temp_db("prefix");
        let reader = IndexReader::open(&db).unwrap();
        {
            let mut connection = open_writer(&db).unwrap();
            let mut pending = Pending::new(&test_bits());
            pending.upserts.push((
                PathBuf::from("/tmp/relatorio-final.pdf"),
                EntryKind::File,
                1234,
                Some(UNIX_EPOCH + Duration::from_secs(1000)),
                0,
            ));
            pending.upserts.push((
                PathBuf::from("/tmp/outra-coisa.txt"),
                EntryKind::File,
                10,
                None,
                0,
            ));
            apply_batch(&mut connection, &pending).unwrap();
        }

        let hits = reader.search("relat", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, PathBuf::from("/tmp/relatorio-final.pdf"));
        assert_eq!(hits[0].size, 1234);
        assert!(hits[0].mtime.is_some());

        assert!(reader.search("zzz", 10).is_empty());
    }

    #[test]
    fn filters_keep_a_kind_a_date_and_a_size() {
        let (_fixture, db) = temp_db("filters");
        let reader = IndexReader::open(&db).unwrap();
        let mut connection = open_writer(&db).unwrap();
        let mut pending = Pending::new(&test_bits());
        let day = |d: u64| Some(UNIX_EPOCH + Duration::from_secs(d * 86_400));
        for (path, kind, size, mtime) in [
            ("/c/capa.png", EntryKind::File, 400_000, day(100)),
            ("/c/capa-velha.jpg", EntryKind::File, 5_000_000, day(10)),
            ("/c/capa.pdf", EntryKind::File, 6_000_000, day(100)),
            ("/c/capas", EntryKind::Dir, 0, day(100)),
        ] {
            pending.upserts.push((PathBuf::from(path), kind, size, mtime, 0));
        }
        apply_batch(&mut connection, &pending).unwrap();
        let names = |filter: SearchFilter| {
            let mut names: Vec<String> = reader.search_filtered("capa", 10, None, &filter).into_iter().map(|h| h.name).collect();
            names.sort();
            names
        };
        let images = SearchFilter { kind: Some(KindFilter::Images), ..SearchFilter::default() };
        assert_eq!(names(images), ["capa-velha.jpg", "capa.png"]);
        assert_eq!(names(SearchFilter { kind: Some(KindFilter::Folders), ..SearchFilter::default() }), ["capas"]);
        assert_eq!(names(SearchFilter { since: day(50), ..images }), ["capa.png"]);
        let big = SearchFilter { size: Some((1_000_000, 100_000_000)), ..SearchFilter::default() };
        assert_eq!(names(big), ["capa-velha.jpg", "capa.pdf"]);
        // Hits that do not come from the index pass the same test.
        assert!(images.accepts(Path::new("/x/a.PNG"), EntryKind::File, 1, None));
        assert!(!images.accepts(Path::new("/x/a.pdf"), EntryKind::File, 1, None));
        assert!(!big.accepts(Path::new("/x/a.pdf"), EntryKind::File, 10, None));
        assert!(!SearchFilter { since: day(50), ..SearchFilter::default() }.accepts(Path::new("/x/a"), EntryKind::File, 1, day(10)));
    }

    #[test]
    fn searches_inside_one_folder() {
        let (_fixture, db) = temp_db("under");
        let reader = IndexReader::open(&db).unwrap();
        let mut connection = open_writer(&db).unwrap();
        let mut pending = Pending::new(&test_bits());
        for path in [
            "/c/Orbit/capa.png",
            "/c/Orbit/sub/capa-2.png",
            "/c/Orbit0/capa.png",
            "/c/Outra/capa.png",
        ] {
            pending
                .upserts
                .push((PathBuf::from(path), EntryKind::File, 1, None, 0));
        }
        apply_batch(&mut connection, &pending).unwrap();

        let mut inside: Vec<PathBuf> = reader
            .search_in("capa", 10, Some(Path::new("/c/Orbit/")))
            .into_iter()
            .map(|h| h.path)
            .collect();
        inside.sort();
        assert_eq!(
            inside,
            [
                PathBuf::from("/c/Orbit/capa.png"),
                PathBuf::from("/c/Orbit/sub/capa-2.png")
            ]
        );
        assert_eq!(reader.search_in("capa", 10, None).len(), 4);
        assert_eq!(reader.search_in("capa", 10, Some(Path::new("/"))).len(), 4);
    }

    #[test]
    fn reindexing_the_same_path_does_not_duplicate() {
        let (_fixture, db) = temp_db("dup");
        let reader = IndexReader::open(&db).unwrap();
        let mut connection = open_writer(&db).unwrap();

        for size in [10u64, 20] {
            let mut pending = Pending::new(&test_bits());
            pending
                .upserts
                .push((PathBuf::from("/tmp/a.txt"), EntryKind::File, size, None, 0));
            apply_batch(&mut connection, &pending).unwrap();
        }

        assert_eq!(reader.count(), 1);
        let hits = reader.search("a", 10);
        assert_eq!(hits[0].size, 20);
    }

    #[test]
    fn removals_drop_rows_and_fts_entries() {
        let (_fixture, db) = temp_db("remove");
        let reader = IndexReader::open(&db).unwrap();
        let mut connection = open_writer(&db).unwrap();

        let mut pending = Pending::new(&test_bits());
        pending
            .upserts
            .push((PathBuf::from("/tmp/b.txt"), EntryKind::File, 1, None, 0));
        apply_batch(&mut connection, &pending).unwrap();

        let mut pending = Pending::new(&test_bits());
        pending.removals.push(PathBuf::from("/tmp/b.txt"));
        apply_batch(&mut connection, &pending).unwrap();

        assert_eq!(reader.count(), 0);
        assert!(reader.search("b", 10).is_empty());
    }

    #[test]
    fn non_utf8_names_survive_the_roundtrip() {
        let (_fixture, db) = temp_db("nonutf8");
        let reader = IndexReader::open(&db).unwrap();
        let mut connection = open_writer(&db).unwrap();

        let name = std::ffi::OsString::from_vec(vec![b'f', 0xff, b'.', b't', b'x', b't']);
        let path = Path::new("/tmp").join(&name);

        let mut pending = Pending::new(&test_bits());
        pending
            .upserts
            .push((path.clone(), EntryKind::File, 5, None, 0));
        apply_batch(&mut connection, &pending).unwrap();

        let hits = reader.search("f", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, path, "the path comes back byte for byte");
    }

    #[test]
    fn tags_filter_finds_every_file_with_the_colour() {
        let (_fixture, db) = temp_db("tags");
        let reader = IndexReader::open(&db).unwrap();
        let mut connection = open_writer(&db).unwrap();
        let red_blue = qk_core::tags::mask(&["red".to_string(), "blue".to_string()], &test_bits());
        let mut pending = Pending::new(&test_bits());
        pending.upserts.push((
            PathBuf::from("/d/b-azul.txt"),
            EntryKind::File,
            1,
            None,
            red_blue,
        ));
        pending.upserts.push((
            PathBuf::from("/d/a-vermelho"),
            EntryKind::Dir,
            0,
            None,
            1,
        ));
        pending
            .upserts
            .push((PathBuf::from("/d/sem-tag.txt"), EntryKind::File, 1, None, 0));
        apply_batch(&mut connection, &pending).unwrap();

        let red: Vec<PathBuf> = reader
            .tagged(0, 10)
            .into_iter()
            .map(|h| h.path)
            .collect();
        assert_eq!(
            red,
            vec![
                PathBuf::from("/d/a-vermelho"),
                PathBuf::from("/d/b-azul.txt")
            ]
        );
        assert_eq!(reader.tagged(4, 10).len(), 1);
        assert!(reader.tagged(6, 10).is_empty());

        // Re-indexed without the tag (the watcher saw the xattr change).
        let mut pending = Pending::new(&test_bits());
        pending
            .upserts
            .push((PathBuf::from("/d/b-azul.txt"), EntryKind::File, 1, None, 0));
        apply_batch(&mut connection, &pending).unwrap();
        assert_eq!(reader.tagged(0, 10).len(), 1);
    }

    #[test]
    fn tags_are_read_from_the_file_while_indexing() {
        // `/tmp` may lack xattrs; the tag tests of qk-core use its target dir.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../qk-core/target/tag-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("index-tag-{}.txt", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        if qk_core::tags::write(&file, &["green".to_string()]).is_err() {
            let _ = std::fs::remove_file(&file);
            return; // no xattr support here: nothing to read
        }
        let mut pending = Pending::new(&test_bits());
        pending.absorb_metadata(&file);
        assert_eq!(pending.upserts[0].4, (1u64 << 3));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn an_older_index_is_dropped_and_rebuilt() {
        let (_fixture, db) = temp_db("migrate");
        {
            let old = Connection::open(&db).unwrap();
            old.execute_batch(
                "CREATE TABLE entries(id INTEGER PRIMARY KEY, path BLOB NOT NULL UNIQUE, parent BLOB NOT NULL,
                 name TEXT NOT NULL, ext TEXT, kind INTEGER NOT NULL, size INTEGER, mtime INTEGER,
                 flags INTEGER NOT NULL DEFAULT 0, tags INTEGER NOT NULL DEFAULT 0);
                 CREATE INDEX idx_parent ON entries(parent);
                 CREATE INDEX idx_ext ON entries(ext);
                 CREATE VIRTUAL TABLE entries_fts USING fts5(name,ext,content='');
                 INSERT INTO entries(path, parent, name, kind) VALUES (x'2f61', x'2f', 'a', 1);
                 INSERT INTO entries_fts(rowid,name,ext) VALUES(1,'oldterm','');
                 PRAGMA user_version=2;",
            )
            .unwrap();
        }
        let mut connection = open_writer(&db).unwrap();
        let mut pending = Pending::new(&test_bits());
        pending.upserts.push((
            PathBuf::from("/x"),
            EntryKind::File,
            1,
            None,
            (1u64 << 6),
        ));
        apply_batch(&mut connection, &pending).unwrap();
        let columns: Vec<String> = connection
            .prepare("PRAGMA table_info(entries)")
            .unwrap()
            .query_map([], |r| r.get(1))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(!columns.iter().any(|c| c == "parent"));
        let unused: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('idx_parent','idx_ext')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unused, 0);
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        let reader = IndexReader::open(&db).unwrap();
        assert!(reader.search("oldterm", 10).is_empty());
        assert_eq!(reader.count(), 1);
        assert_eq!(reader.tagged(6, 10).len(), 1);
    }

    #[test]
    fn a_tag_on_a_high_bit_is_found_and_counted() {
        let (_fixture, db) = temp_db("high-bit");
        let reader = IndexReader::open(&db).unwrap();
        let mut connection = open_writer(&db).unwrap();
        let mut tags = qk_core::tags::default_tags();
        tags.push(qk_core::TagDef { id: "tq".into(), name: "Orbit".into(), color: "#4a7fb0".into(), bit: 40 });
        let bits = qk_core::tags::bits(&tags);
        let mut pending = Pending::new(&Arc::new(bits.clone()));
        let both = qk_core::tags::mask(&["tq".to_string(), "red".to_string()], &bits);
        assert_eq!(both, (1 << 40) | 1);
        pending.upserts.push((PathBuf::from("/d/a.txt"), EntryKind::File, 1, None, both));
        pending.upserts.push((PathBuf::from("/d/b.txt"), EntryKind::File, 1, None, 1 << 40));
        pending.upserts.push((PathBuf::from("/d/c.txt"), EntryKind::File, 1, None, 0));
        apply_batch(&mut connection, &pending).unwrap();

        let found: Vec<PathBuf> = reader.tagged(40, 10).into_iter().map(|h| h.path).collect();
        assert_eq!(found, vec![PathBuf::from("/d/a.txt"), PathBuf::from("/d/b.txt")]);
        assert_eq!(reader.tagged(0, 10).len(), 1);
        assert_eq!(reader.count_by_tag(), vec![(0, 1), (40, 2)]);
    }

    /// An index written while tags were seven fixed colours is read as is:
    /// the defaults kept their bits, so nothing is rebuilt.
    #[test]
    fn an_index_from_the_fixed_colours_stays_valid() {
        let (_fixture, db) = temp_db("fixed-colours");
        {
            let mut connection = open_writer(&db).unwrap();
            let mut pending = Pending::new(&test_bits());
            // red + blue, as the old u8 mask stored it.
            pending.upserts.push((PathBuf::from("/d/old.txt"), EntryKind::File, 1, None, 0b1_0001));
            apply_batch(&mut connection, &pending).unwrap();
        }
        let connection = open_writer(&db).unwrap();
        assert_eq!(connection.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), SCHEMA_VERSION);
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.count(), 1);
        let bits = test_bits();
        assert_eq!(reader.tagged(bits["red"], 10).len(), 1);
        assert_eq!(reader.tagged(bits["blue"], 10).len(), 1);
        assert!(reader.tagged(bits["green"], 10).is_empty());
        assert_eq!(reader.count_by_tag(), vec![(0, 1), (4, 1)]);
    }

    #[test]
    fn new_database_uses_incremental_auto_vacuum() {
        let (_fixture, db) = temp_db("auto-vacuum");
        let connection = open_writer(&db).unwrap();
        let mode: i64 = connection.query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, 2);
    }

    #[test]
    fn legacy_database_migrates_to_incremental_and_shrinks() {
        let fixture = Fixture::new("legacy-vacuum");
        let db = fixture.0.join("index.sqlite");
        {
            let mut connection = Connection::open(&db).unwrap();
            connection.execute_batch(
                "PRAGMA auto_vacuum=NONE; PRAGMA journal_mode=WAL;
                 CREATE TABLE t(x BLOB);
                 WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<2000)
                 INSERT INTO t SELECT zeroblob(4096) FROM c;
                 DELETE FROM t WHERE rowid > 10;",
            ).unwrap();
            assert_eq!(connection.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
            let before = std::fs::metadata(&db).unwrap().len();
            assert!(migrate_incremental_vacuum(&mut connection).unwrap());
            assert_eq!(connection.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
            let after = std::fs::metadata(&db).unwrap().len();
            assert!(after < before / 2, "expected shrink from {before} to {after}");
            // Adding >1024 free pages then triggers incremental vacuum.
            connection.execute_batch(
                "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<1500)
                 INSERT INTO t SELECT zeroblob(4096) FROM c;
                 DELETE FROM t;",
            ).unwrap();
            let free_before: i64 = connection.query_row("PRAGMA freelist_count", [], |r| r.get(0)).unwrap();
            assert!(free_before > 1024);
            assert!(maybe_incremental_vacuum(&connection, 4096).unwrap());
            let free_after: i64 = connection.query_row("PRAGMA freelist_count", [], |r| r.get(0)).unwrap();
            assert!(free_after < free_before);
        }
    }

    #[test]
    fn is_excluded_with_covers_expanded_defaults_and_user_rules() {
        for path in [
            "/home/a/.local/share/quack/index.sqlite-wal",
            "/home/a/.local/share/flatpak/app/x",
            "/home/a/.local/share/Steam/steamapps/a",
            "/home/a/.local/lib/python3.14/site.py",
            "/home/a/.zen/profile/cache.sqlite",
            "/home/a/.pub-cache/hosted/pkg",
            "/home/a/proj/Cache/blob",
        ] {
            assert!(is_excluded(Path::new(path)), "default exclusion missed {path}");
        }
        assert!(!is_excluded(Path::new("/home/a/Documentos/flatpak-notas.txt")));

        let extra = vec![
            "dist".to_string(),
            "relatorios/tmp".to_string(),
            "/opt/pesado".to_string(),
        ];
        assert!(is_excluded_with(Path::new("/home/a/app/dist/bundle.js"), &extra));
        assert!(is_excluded_with(Path::new("/home/a/work/relatorios/tmp/r.pdf"), &extra));
        assert!(is_excluded_with(Path::new("/opt/pesado/data"), &extra));
        assert!(!is_excluded_with(Path::new("/home/a/app/src/main.rs"), &extra));
        assert_eq!(KindFilter::Videos.extensions(), qk_core::format::VIDEO_EXTS);
        assert_eq!(KindFilter::Audio.extensions(), qk_core::format::AUDIO_EXTS);
    }

    #[test]
    fn reconcile_quick_prunes_newly_excluded_directories_and_unexcluding_restores_them() {
        let fixture = Fixture::new("quick-prune-exclude");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("keep")).unwrap();
        std::fs::create_dir_all(root.join("pesado/sub")).unwrap();
        std::fs::write(root.join("keep/ok.txt"), b"ok").unwrap();
        std::fs::write(root.join("pesado/sub/big.bin"), b"big").unwrap();
        let db = fixture.0.join("index.sqlite");

        let (tx, rx) = mpsc::channel();
        let first = spawn_indexer(
            db.clone(),
            IndexerOptions {
                roots: vec![root.clone()],
                hidden: false,
                tag_bits: test_bits(),
                exclude: Vec::new(),
            },
            None,
            tx.clone(),
            || {},
        );
        wait_ready(&rx);
        first.stop();
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.search("big.bin", 10).len(), 1);
        assert_eq!(reader.search("ok.txt", 10).len(), 1);

        // Restart with "pesado" excluded: quick path prunes it cleanly.
        let (tx2, rx2) = mpsc::channel();
        let second = spawn_indexer(
            db.clone(),
            IndexerOptions {
                roots: vec![root.clone()],
                hidden: false,
                tag_bits: test_bits(),
                exclude: vec!["pesado".to_string()],
            },
            None,
            tx2,
            || {},
        );
        wait_ready(&rx2);
        wait_ready(&rx2);
        second.stop();
        assert!(reader.search("big.bin", 10).is_empty(), "newly excluded subtree must be pruned");
        assert_eq!(reader.search("ok.txt", 10).len(), 1);

        // Removing the exclusion detects the loosened list and re-indexes it.
        let (tx3, rx3) = mpsc::channel();
        let third = spawn_indexer(
            db,
            IndexerOptions {
                roots: vec![root],
                hidden: false,
                tag_bits: test_bits(),
                exclude: Vec::new(),
            },
            None,
            tx3,
            || {},
        );
        wait_ready(&rx3);
        wait_ready(&rx3);
        third.stop();
        assert_eq!(reader.search("big.bin", 10).len(), 1);
    }

    #[test]
    fn should_repaint_filters_unrelated_paths_when_not_interested() {
        let interested = AtomicBool::new(false);
        let watched = Mutex::new(vec![PathBuf::from("/home/ana/Documentos")]);
        assert!(!should_repaint(&interested, &watched, &[PathBuf::from("/home/ana/.cache/foo")]));
        assert!(should_repaint(&interested, &watched, &[PathBuf::from("/home/ana/Documentos/novo")]));
        assert!(should_repaint(&interested, &watched, &[PathBuf::from("/home/ana")]));
        interested.store(true, Ordering::Relaxed);
        assert!(should_repaint(&interested, &watched, &[PathBuf::from("/unrelated")]));
    }

    #[test]
    fn search_filtered_exts_matches_extension_only_queries() {
        let fixture = Fixture::new("ext-only");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("cover.png"), b"png").unwrap();
        std::fs::write(root.join("notes.txt"), b"txt").unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions { roots: vec![root], hidden: false, tag_bits: test_bits(), exclude: Vec::new() },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let reader = IndexReader::open(&db).unwrap();
        let pngs = reader.search_filtered_exts("", &["png".into()], 20, None, &SearchFilter::default());
        assert_eq!(pngs.len(), 1);
        assert_eq!(pngs[0].name, "cover.png");
        let with_text = reader.search_filtered_exts("cover", &["png".into()], 20, None, &SearchFilter::default());
        assert_eq!(with_text.len(), 1);
        assert_eq!(with_text[0].name, "cover.png");
        assert!(reader.search_filtered_exts("notes", &["png".into()], 20, None, &SearchFilter::default()).is_empty());
        handle.stop();
    }

    #[test]
    fn search_filtered_exts_falls_back_to_like_for_substrings_and_checks_tags() {
        let fixture = Fixture::new("ext-like-tags");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let target = root.join("relatorio_mensal.pdf");
        std::fs::write(&target, b"pdf").unwrap();
        std::fs::write(root.join("foobar.rs"), b"rs").unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions { roots: vec![root], hidden: false, tag_bits: test_bits(), exclude: Vec::new() },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let reader = IndexReader::open(&db).unwrap();
        let sub = reader.search_filtered_exts("mensal", &["pdf".into()], 20, None, &SearchFilter::default());
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].name, "relatorio_mensal.pdf");
        let punct = reader.search_filtered_exts("bar", &["rs".into()], 20, None, &SearchFilter::default());
        assert_eq!(punct.len(), 1);
        assert_eq!(punct[0].name, "foobar.rs");

        let tag_filter = SearchFilter { tag_bit: Some(1), ..SearchFilter::default() };
        assert!(!tag_filter.accepts_with_tags(&target, qk_core::EntryKind::File, 3, None, Some(0b0100)));
        assert!(tag_filter.accepts_with_tags(&target, qk_core::EntryKind::File, 3, None, Some(0b0010)));
        assert!(!tag_filter.accepts_with_tags(&target, qk_core::EntryKind::File, 3, None, None));
        handle.stop();
    }

    #[test]
    fn stop_wakes_idle_watcher_promptly() {
        let fixture = Fixture::new("stop-prompt");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db,
            IndexerOptions { roots: vec![root], hidden: false, tag_bits: test_bits(), exclude: Vec::new() },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let started = std::time::Instant::now();
        handle.stop();
        assert!(started.elapsed() < Duration::from_millis(500), "stop took {:?}", started.elapsed());
    }

    #[test]
    fn fts_sanitize_strips_nul_and_high_tag_bit_is_empty() {
        let clean = fts_sanitize("rel\0atorio\0");
        assert!(!clean.contains('\0'));

        let fixture = Fixture::new("high-tag-bit");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("nota.txt"), b"ok").unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx, rx) = mpsc::channel();
        let handle = spawn_indexer(
            db.clone(),
            IndexerOptions { roots: vec![root], hidden: false, tag_bits: test_bits(), exclude: Vec::new() },
            None,
            tx,
            || {},
        );
        wait_ready(&rx);
        let reader = IndexReader::open(&db).unwrap();
        assert!(reader.tagged(63, 20).is_empty());
        let filter = SearchFilter { tag_bit: Some(63), ..SearchFilter::default() };
        assert!(reader.search_filtered("nota", 20, None, &filter).is_empty());
        handle.stop();
    }

    #[test]
    fn tightened_exclude_prunes_previously_indexed_files_on_quick_reconcile() {
        let fixture = Fixture::new("prune-exclude");
        let root = fixture.0.join("root");
        std::fs::create_dir_all(root.join("cache_dir")).unwrap();
        let keep = root.join("keep.txt");
        let drop_me = root.join("cache_dir/temp.bin");
        std::fs::write(&keep, b"1").unwrap();
        std::fs::write(&drop_me, b"2").unwrap();
        let db = fixture.0.join("index.sqlite");
        let (tx1, rx1) = mpsc::channel();
        let h1 = spawn_indexer(
            db.clone(),
            IndexerOptions { roots: vec![root.clone()], hidden: false, tag_bits: test_bits(), exclude: Vec::new() },
            None,
            tx1,
            || {},
        );
        wait_ready(&rx1);
        let reader = IndexReader::open(&db).unwrap();
        assert_eq!(reader.search("temp.bin", 10).len(), 1);
        h1.stop();

        let (tx2, rx2) = mpsc::channel();
        let h2 = spawn_indexer(
            db.clone(),
            IndexerOptions {
                roots: vec![root],
                hidden: false,
                tag_bits: test_bits(),
                exclude: vec!["cache_dir".into()],
            },
            None,
            tx2,
            || {},
        );
        wait_ready(&rx2);
        wait_ready(&rx2);
        h2.stop();
        assert!(reader.search("temp.bin", 10).is_empty(), "newly excluded file must be pruned");
        assert_eq!(reader.search("keep.txt", 10).len(), 1);
    }
