use super::*;
use crate::dirsize::dir_size;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::time::Duration;

fn fixture() -> tempfile::TempDir {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir_all(root.join("inner/deeper")).unwrap();
    fs::create_dir(root.join("sibling")).unwrap();
    fs::write(root.join("a.bin"), [0; 1000]).unwrap();
    fs::write(root.join("inner/b.bin"), [0; 250]).unwrap();
    fs::write(root.join("inner/deeper/c.bin"), [0; 5]).unwrap();
    fs::write(root.join("sibling/d.bin"), [0; 17]).unwrap();
    fixture
}

// Deliberately independent, direct recursive reference walk for small fixtures.
fn reference(dir: &Path, device: u64) -> u64 {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let md = fs::symlink_metadata(entry.path()).unwrap();
            if md.is_file() {
                md.len()
            } else if md.is_dir() && md.dev() == device {
                reference(&entry.path(), device)
            } else {
                0
            }
        })
        .sum()
}

pub(super) fn measure(tree: &mut SizeTree, root: &Path) {
    let device = fs::metadata(root).unwrap().dev();
    while let Some(path) = tree.next_reads(&[root.to_path_buf()], 1).pop() {
        tree.apply(&path, read_level(&path, device));
    }
}

pub(super) fn level(bytes: u64, subdirs: &[&str]) -> LevelRead {
    LevelRead {
        mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(42)),
        own_bytes: bytes,
        subdirs: subdirs.iter().map(PathBuf::from).collect(),
        unreadable: false,
    }
}

#[test]
fn counts_without_an_entry_ceiling() {
    let fixture = tempfile::tempdir().unwrap();
    for name in ["a", "b", "c"] {
        fs::write(fixture.path().join(name), [0; 7]).unwrap();
    }
    assert_eq!(
        dir_size(fixture.path()),
        DirSize {
            bytes: 21,
            capped: false
        }
    );
}

#[test]
fn sum_matches_reference_with_file_and_directory_links() {
    let fixture = fixture();
    let root = fixture.path();
    symlink(root.join("a.bin"), root.join("file-link")).unwrap();
    symlink(root.join("inner"), root.join("dir-link")).unwrap();
    symlink(root, root.join("inner/deeper/loop")).unwrap();
    let mut tree = SizeTree::new();
    measure(&mut tree, root);
    let expected = reference(root, fs::metadata(root).unwrap().dev());
    assert_eq!(expected, 1272);
    assert_eq!(
        tree.get(root),
        Some(DirSize {
            bytes: expected,
            capped: false
        })
    );
    assert_eq!(dir_size(root), tree.get(root).unwrap());
    assert!(tree.get(&root.join("dir-link")).is_none());
}

#[test]
fn requested_root_link_is_followed_but_entry_links_are_not() {
    let fixture = fixture();
    let alias = tempfile::tempdir().unwrap();
    let link = alias.path().join("root-link");
    symlink(fixture.path(), &link).unwrap();
    assert_eq!(
        dir_size(&link),
        DirSize {
            bytes: 1272,
            capped: false
        }
    );
}

#[test]
fn read_level_only_counts_immediate_files_and_preserves_mtime() {
    let fixture = fixture();
    let root = fixture.path();
    let md = fs::metadata(root).unwrap();
    let mut read = read_level(root, md.dev());
    assert_eq!(read.own_bytes, 1000);
    assert_eq!(read.mtime, md.modified().ok());
    assert!(!read.unreadable);
    read.subdirs.sort();
    assert_eq!(read.subdirs, [root.join("inner"), root.join("sibling")]);
}

#[test]
fn foreign_device_subdirectories_are_ignored() {
    let fixture = fixture();
    let root = fixture.path();
    let read = read_level(root, fs::metadata(root).unwrap().dev().wrapping_add(1));
    assert!(read.subdirs.is_empty());
    let mut tree = SizeTree::new();
    tree.apply(root, read);
    assert_eq!(
        tree.get(root),
        Some(DirSize {
            bytes: 1000,
            capped: false
        })
    );
}

#[test]
fn unreadable_directory_is_capped() {
    let fixture = fixture();
    let blocked = fixture.path().join("inner/deeper");
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o0)).unwrap();
    let device = fs::metadata(fixture.path()).unwrap().dev();
    let read = read_level(&blocked, device);
    // Restore first so a failed assertion still leaves the fixture removable.
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(read.unreadable);
    let mut tree = SizeTree::new();
    tree.apply(&blocked, read);
    assert_eq!(
        tree.get(&blocked),
        Some(DirSize {
            bytes: 0,
            capped: true
        })
    );
}

#[test]
fn missing_directory_is_capped_and_not_retried_forever() {
    let fixture = tempfile::tempdir().unwrap();
    let missing = fixture.path().join("gone");
    let mut tree = SizeTree::new();
    tree.apply(&missing, read_level(&missing, 0));
    assert_eq!(
        tree.get(&missing),
        Some(DirSize {
            bytes: 0,
            capped: true
        })
    );
    assert!(tree.next_reads(std::slice::from_ref(&missing), 10).is_empty());
    assert_eq!(
        dir_size(&missing),
        DirSize {
            bytes: 0,
            capped: true
        }
    );
}

#[test]
fn unread_children_produce_a_lower_bound_until_applied() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/root"), level(10, &["/root/child"]));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 10,
            capped: true
        })
    );
    tree.apply(Path::new("/root/child"), level(7, &[]));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 17,
            capped: false
        })
    );
}

#[test]
fn invalidate_deep_file_only_stales_its_parent_and_clears_ancestor_totals() {
    let fixture = fixture();
    let root = fixture.path();
    let mut tree = SizeTree::new();
    measure(&mut tree, root);
    let inner = root.join("inner");
    let deeper = inner.join("deeper");
    let sibling = root.join("sibling");
    let before = tree.get(&deeper);
    tree.invalidate(&deeper.join("c.bin"));
    assert_eq!(tree.node(tree.find(&deeper).unwrap()).state, State::Stale);
    for path in [root, &inner, &sibling] {
        assert_eq!(tree.node(tree.find(path).unwrap()).state, State::Read);
    }
    assert!(tree.node(tree.find(root).unwrap()).total.get().is_none());
    assert!(tree.node(tree.find(&inner).unwrap()).total.get().is_none());
    assert_eq!(
        tree.node(tree.find(&sibling).unwrap()).total.get(),
        Some(DirSize {
            bytes: 17,
            capped: false
        })
    );
    assert_eq!(tree.get(&deeper), before);
    assert_eq!(tree.next_reads(&[root.to_path_buf()], 10), [deeper]);
    assert_eq!(
        tree.get(root),
        Some(DirSize {
            bytes: 1272,
            capped: true
        })
    );
}

#[test]
fn applying_only_the_changed_level_repairs_the_top_total() {
    let fixture = fixture();
    let root = fixture.path();
    let mut tree = SizeTree::new();
    measure(&mut tree, root);
    let file = root.join("inner/deeper/c.bin");
    fs::write(&file, [0; 90]).unwrap();
    tree.invalidate(&file);
    let reads = tree.next_reads(&[root.to_path_buf()], 100);
    assert_eq!(reads, [root.join("inner/deeper")]);
    tree.apply(
        &reads[0],
        read_level(&reads[0], fs::metadata(root).unwrap().dev()),
    );
    assert!(tree.next_reads(&[root.to_path_buf()], 100).is_empty());
    assert_eq!(
        tree.get(root),
        Some(DirSize {
            bytes: 1357,
            capped: false
        })
    );
    assert_eq!(
        tree.get(root).unwrap().bytes,
        reference(root, fs::metadata(root).unwrap().dev())
    );
}

#[test]
fn stale_preserves_the_last_value_including_its_capped_flag() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/root"), level(99, &[]));
    tree.invalidate(Path::new("/root/deleted-file"));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 99,
            capped: false
        })
    );
    let mut partial = level(13, &[]);
    partial.unreadable = true;
    tree.apply(Path::new("/root"), partial);
    tree.invalidate(Path::new("/root/new-file"));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 13,
            capped: true
        })
    );
}

#[test]
fn changed_directory_stales_itself_and_its_parent_even_after_deletion() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/root"), level(1, &["/root/child"]));
    tree.apply(Path::new("/root/child"), level(9, &[]));
    tree.invalidate(Path::new("/root/child"));
    assert_eq!(
        tree.next_reads(&[PathBuf::from("/root")], 10),
        [PathBuf::from("/root"), PathBuf::from("/root/child")]
    );
    assert_eq!(
        tree.get(Path::new("/root/child")),
        Some(DirSize {
            bytes: 9,
            capped: false
        })
    );
    tree.apply(Path::new("/root"), level(1, &[]));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 1,
            capped: false
        })
    );
    assert!(tree.get(Path::new("/root/child")).is_none());
}

#[test]
fn forget_removes_the_subtree_and_can_read_it_again() {
    let fixture = fixture();
    let root = fixture.path();
    let mut tree = SizeTree::new();
    measure(&mut tree, root);
    let inner = root.join("inner");
    tree.forget(&inner);
    assert!(tree.get(&inner).is_none());
    assert!(tree.get(&inner.join("deeper")).is_none());
    assert!(tree.dirs_under(&inner).is_empty());
    assert_eq!(
        tree.get(&root.join("sibling")),
        Some(DirSize {
            bytes: 17,
            capped: false
        })
    );
    assert_eq!(
        tree.next_reads(std::slice::from_ref(&inner), 1),
        std::slice::from_ref(&inner)
    );
    measure(&mut tree, root);
    assert_eq!(
        tree.get(root),
        Some(DirSize {
            bytes: 1272,
            capped: false
        })
    );
    tree.forget(root);
    assert!(tree.get(root).is_none());
    assert!(tree.dirs_under(root).is_empty());
}

#[test]
fn next_reads_prioritizes_root_order_then_breadth_and_deduplicates() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/first"), level(0, &["/first/a", "/first/b"]));
    tree.apply(Path::new("/first/a"), level(0, &["/first/a/deep"]));
    tree.invalidate(Path::new("/first/a/file"));
    tree.apply(Path::new("/second"), level(0, &["/second/c"]));
    let roots = [
        PathBuf::from("/first"),
        PathBuf::from("/first/a"),
        PathBuf::from("/second"),
    ];
    let expected: Vec<_> = ["/first/a", "/first/b", "/first/a/deep", "/second/c"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    assert_eq!(tree.next_reads(&roots, 10), expected);
    assert_eq!(tree.next_reads(&roots, 2), expected[..2]);
    assert!(tree.next_reads(&roots, 0).is_empty());
    assert_eq!(
        tree.next_reads(&[PathBuf::from("/unknown"), PathBuf::from("/unknown")], 10),
        [PathBuf::from("/unknown")]
    );
}

#[test]
fn dirs_under_keeps_mtimes_without_reading_the_filesystem() {
    let mut tree = SizeTree::new();
    let epoch = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(42));
    tree.apply(Path::new("/nonexistent"), level(3, &["/nonexistent/child"]));
    assert_eq!(
        tree.dirs_under(Path::new("/nonexistent")),
        [
            (PathBuf::from("/nonexistent"), epoch),
            (PathBuf::from("/nonexistent/child"), None)
        ]
    );
    assert!(tree.dirs_under(Path::new("/other")).is_empty());
}

#[test]
fn non_utf8_names_are_preserved() {
    let fixture = tempfile::tempdir().unwrap();
    let child = fixture.path().join(OsString::from_vec(vec![b'd', 0xff]));
    fs::create_dir(&child).unwrap();
    fs::write(child.join(OsString::from_vec(vec![0xfe])), [0; 23]).unwrap();
    let mut tree = SizeTree::new();
    measure(&mut tree, fixture.path());
    assert_eq!(
        tree.get(&child),
        Some(DirSize {
            bytes: 23,
            capped: false
        })
    );
    assert!(tree
        .dirs_under(fixture.path())
        .iter()
        .any(|(path, _)| path == &child));
}

#[test]
fn applying_parent_retains_measured_children_and_recycles_removed_nodes() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/root/child"), level(7, &["/root/child/deeper"]));
    tree.apply(Path::new("/root/child/deeper"), level(2, &[]));
    tree.apply(Path::new("/root"), level(5, &["/root/child"]));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 14,
            capped: false
        })
    );
    let slots = tree.slot_len();
    tree.apply(Path::new("/root"), level(5, &[]));
    tree.apply(Path::new("/root"), level(5, &["/root/new"]));
    assert_eq!(tree.slot_len(), slots);
    assert!(tree.get(Path::new("/root/child/deeper")).is_none());
}

#[test]
fn relative_paths_work_without_canonicalization() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("root"), level(3, &["root/child"]));
    tree.apply(Path::new("root/child"), level(8, &[]));
    assert_eq!(
        tree.get(Path::new("./root")),
        Some(DirSize {
            bytes: 11,
            capped: false
        })
    );
    assert_eq!(tree.dirs_under(Path::new("root")).len(), 2);
}

#[test]
fn separately_requested_link_does_not_inflate_its_parent() {
    let fixture = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("payload"), [0; 99]).unwrap();
    let link = fixture.path().join("alias");
    symlink(outside.path(), &link).unwrap();
    let mut tree = SizeTree::new();
    measure(&mut tree, fixture.path());
    measure(&mut tree, &link);
    assert_eq!(
        tree.get(&link),
        Some(DirSize {
            bytes: 99,
            capped: false
        })
    );
    assert_eq!(
        tree.get(fixture.path()),
        Some(DirSize {
            bytes: 1272,
            capped: false
        })
    );
    assert!(!tree
        .dirs_under(fixture.path())
        .iter()
        .any(|(path, _)| path == &link));
}

#[test]
fn separately_requested_foreign_device_root_remains_independent() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/root"), level(10, &[]));
    tree.apply(
        Path::new("/root/mount"),
        level(100, &["/root/mount/pending"]),
    );
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 10,
            capped: false
        })
    );
    assert!(tree.next_reads(&[PathBuf::from("/root")], 10).is_empty());
    assert_eq!(
        tree.next_reads(&[PathBuf::from("/root/mount")], 10),
        [PathBuf::from("/root/mount/pending")]
    );
    tree.apply(Path::new("/root"), level(10, &[]));
    assert_eq!(
        tree.get(Path::new("/root/mount")),
        Some(DirSize {
            bytes: 100,
            capped: true
        })
    );
}

#[test]
fn wide_tree_updates_do_not_rescan_all_siblings() {
    let mut tree = SizeTree::new();
    let root = Path::new("/wide");
    let children: Vec<_> = (0..4096)
        .map(|i| root.join(format!("child-{i:04}")))
        .collect();
    tree.apply(
        root,
        LevelRead {
            mtime: None,
            own_bytes: 1,
            subdirs: children.clone(),
            unreadable: false,
        },
    );
    tree.visits.set(0);
    for (i, child) in children.iter().enumerate() {
        let next = tree.next_reads(&[root.to_path_buf()], 1);
        assert_eq!(next, std::slice::from_ref(child));
        tree.apply(child, level(1, &[]));
        assert_eq!(tree.get(root).unwrap().bytes, i as u64 + 2);
    }
    assert_eq!(
        tree.get(root),
        Some(DirSize {
            bytes: 4097,
            capped: false
        })
    );
    // An operation budget detects quadratic rescans without wall-clock flakes.
    assert!(
        tree.visits.get() < children.len() * 256,
        "{} node visits for {} leaves",
        tree.visits.get(),
        children.len()
    );
}

#[test]
fn reading_parent_after_separately_requested_link_keeps_both_totals() {
    let fixture = fixture();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("payload"), [0; 99]).unwrap();
    let link = fixture.path().join("alias");
    symlink(outside.path(), &link).unwrap();
    let mut tree = SizeTree::new();
    measure(&mut tree, &link);
    // Until read_level confirms membership, an inferred ancestor must not
    // include a separately requested entry (which might be a link or mount).
    assert_eq!(tree.get(fixture.path()).unwrap().bytes, 0);
    measure(&mut tree, fixture.path());
    assert_eq!(
        tree.get(fixture.path()),
        Some(DirSize {
            bytes: 1272,
            capped: false
        })
    );
    assert_eq!(
        tree.get(&link),
        Some(DirSize {
            bytes: 99,
            capped: false
        })
    );
}

#[test]
fn stale_parent_retains_its_value_while_a_child_is_reapplied() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/root"), level(1, &["/root/child"]));
    tree.apply(Path::new("/root/child"), level(9, &[]));
    tree.invalidate(Path::new("/root/child"));
    tree.apply(Path::new("/root/child"), level(3, &[]));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 10,
            capped: false
        })
    );
    assert_eq!(
        tree.next_reads(&[PathBuf::from("/root")], 10),
        [PathBuf::from("/root")]
    );
    tree.apply(Path::new("/root"), level(1, &["/root/child"]));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 4,
            capped: false
        })
    );
}

#[test]
fn invalidating_twice_then_deleting_a_file_repairs_the_total() {
    let fixture = fixture();
    let root = fixture.path();
    let mut tree = SizeTree::new();
    measure(&mut tree, root);
    let file = root.join("inner/deeper/c.bin");
    tree.invalidate(&file);
    tree.get(root);
    tree.invalidate(&file);
    fs::remove_file(&file).unwrap();
    measure(&mut tree, root);
    assert_eq!(
        tree.get(root),
        Some(DirSize {
            bytes: 1267,
            capped: false
        })
    );
}

#[test]
fn saturated_totals_can_decrease_after_an_incremental_update() {
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/root"), level(1, &["/root/a", "/root/b"]));
    tree.apply(Path::new("/root/a"), level(u64::MAX, &[]));
    tree.apply(Path::new("/root/b"), level(10, &[]));
    assert_eq!(tree.get(Path::new("/root")).unwrap().bytes, u64::MAX);
    tree.apply(Path::new("/root/a"), level(2, &[]));
    assert_eq!(
        tree.get(Path::new("/root")),
        Some(DirSize {
            bytes: 13,
            capped: false
        })
    );
}

#[test]
fn name_pool_compacts_dead_bytes_and_live_node_count_ignores_free_slots() {
    let mut tree = SizeTree::new();
    let root = Path::new("/pool");
    let children: Vec<String> = (0..120)
        .map(|i| format!("/pool/dir_{i:04}_{}", "x".repeat(40)))
        .collect();
    let refs: Vec<&str> = children.iter().map(String::as_str).collect();
    tree.apply(root, level(10, &refs));
    let before_total = tree.names.total_bytes();
    assert!(before_total > 4_000);
    tree.forget(root);
    tree.compact_names();
    assert_eq!(tree.names.total_bytes(), 1);
    assert_eq!(tree.slot_len().saturating_sub(tree.free.len()), 1);
    tree.forget(Path::new("/"));
    tree.compact_names();
    assert_eq!(tree.names.total_bytes(), 0);
    assert_eq!(tree.slot_len().saturating_sub(tree.free.len()), 0);
    assert!(tree.slot_len() >= 120, "free slots remain even though live nodes are zero");
}

#[test]
fn read_level_tolerates_missing_directory_silently() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("present");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("ok.bin"), [1u8; 5]).unwrap();
    use std::os::unix::fs::MetadataExt;
    let dev = fs::metadata(&dir).unwrap().dev();
    let read = read_level(&dir, dev);
    assert_eq!(read.own_bytes, 5);
    assert!(!read.unreadable);
    // Dangling symlink inside dir triggers NotFound on metadata and is skipped.
    std::os::unix::fs::symlink(tmp.path().join("gone"), dir.join("dangling")).unwrap();
    let read2 = read_level(&dir, dev);
    assert_eq!(read2.own_bytes, 5);
}
