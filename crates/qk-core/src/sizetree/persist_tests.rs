use super::persist::MAX_FILE;
use super::*;
use crate::sizetree::tests::{level, measure};
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::time::Duration;

#[test]
fn persist_compacts_only_when_needed_and_rereads_omitted_children() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    fs::create_dir(&root).unwrap();
    let large = root.join("large");
    fs::File::create(&large)
        .unwrap()
        .set_len(2_000_000)
        .unwrap();
    for n in 0..20 {
        fs::create_dir(root.join(n.to_string())).unwrap();
        fs::write(root.join(n.to_string()).join("file"), [0; 7]).unwrap();
    }
    let mut tree = SizeTree::new();
    measure(&mut tree, &root);
    let cache = tmp.path().join("cache.bin");
    tree.save_bounded(&cache, 800).unwrap();
    assert!(fs::metadata(&cache).unwrap().len() <= 800);
    let mut loaded = SizeTree::load(&cache).unwrap();
    assert_eq!(loaded.get(&root), tree.get(&root));
    assert_eq!(loaded.dirs_under(&root).len(), 1);
    assert_eq!(
        loaded.next_reads(std::slice::from_ref(&root), 10),
        std::slice::from_ref(&root)
    );
    loaded.verify_level(&root);
    assert_eq!(
        loaded.next_reads(std::slice::from_ref(&root), 1),
        std::slice::from_ref(&root)
    );
    measure(&mut loaded, &root);
    assert_eq!(
        loaded.get(&root),
        Some(DirSize {
            bytes: 2_000_140,
            capped: false
        })
    );
}

#[test]
fn persist_failed_save_preserves_previous_file_and_cleans_temporary() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache.bin");
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/data"), level(7, &[]));
    tree.save(&cache).unwrap();
    let old = fs::read(&cache).unwrap();
    tree.apply(Path::new("/data"), level(13, &[]));
    assert!(tree.save_bounded(&cache, 20).is_err());
    assert_eq!(fs::read(&cache).unwrap(), old);
    // Rename onto a directory fails after writing the temporary file.
    let directory = tmp.path().join("directory");
    fs::create_dir(&directory).unwrap();
    assert!(tree.save(&directory).is_err());
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    tree.save(&cache).unwrap();
    assert_eq!(
        SizeTree::load(&cache)
            .unwrap()
            .get(Path::new("/data"))
            .unwrap()
            .bytes,
        13
    );
}

#[test]
fn persist_parser_rejects_corrupt_records_even_with_valid_digest() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache.bin");
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/data"), level(7, &[]));
    tree.save(&cache).unwrap();
    let original = fs::read(&cache).unwrap();
    // Unsupported version, excessive count, root parent cycle, root name,
    // unknown timestamp kind and unknown flags, independent of checksum.
    for (offset, value) in [(4, b'2'), (5, 255), (9, 0), (17, b'x'), (18, 9), (47, 255)] {
        let mut payload = original[..original.len() - 32].to_vec();
        payload[offset] = value;
        let digest = blake3::hash(&payload);
        payload.extend(digest.as_bytes());
        fs::write(&cache, payload).unwrap();
        assert!(SizeTree::load(&cache).is_err(), "invalid byte at {offset}");
    }
    fs::File::create(&cache)
        .unwrap()
        .set_len((MAX_FILE + 1) as u64)
        .unwrap();
    assert!(SizeTree::load(&cache).is_err());
}
#[test]
fn persist_roundtrip_preserves_totals_raw_names_and_stamps() {
    let tmp = tempfile::tempdir().unwrap();
    let root = PathBuf::from("/saved");
    let child = root.join(OsString::from_vec(b"raw-\xff".to_vec()));
    let mut tree = SizeTree::new();
    let stamp = SystemTime::UNIX_EPOCH - Duration::from_nanos(1234);
    tree.apply(
        &root,
        LevelRead {
            mtime: Some(stamp),
            own_bytes: 7,
            subdirs: vec![child.clone()],
            unreadable: false,
        },
    );
    tree.apply(&child, level(23, &[]));
    let cache = tmp.path().join("sizes.bin");
    tree.save(&cache).unwrap();
    assert_eq!(&fs::read(&cache).unwrap()[..5], b"QKSZ1");
    let loaded = SizeTree::load(&cache).unwrap();
    assert_eq!(
        loaded.get(&root),
        Some(DirSize {
            bytes: 30,
            capped: false
        })
    );
    assert_eq!(loaded.get(&child), tree.get(&child));
    assert_eq!(loaded.level_mtime(&root), Some(Some(stamp)));
    assert_eq!(
        loaded.node(loaded.find(&child).unwrap()).state,
        State::Unverified
    );
}

#[test]
fn persist_truncated_file_is_rejected_at_every_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("sizes.bin");
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/saved"), level(23, &[]));
    tree.save(&cache).unwrap();
    let bytes = fs::read(&cache).unwrap();
    for end in 0..bytes.len() {
        fs::write(&cache, &bytes[..end]).unwrap();
        assert!(SizeTree::load(&cache).is_err(), "truncation at {end}");
    }
}

#[test]
fn persist_wrong_version_and_trailing_garbage_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("sizes.bin");
    let mut tree = SizeTree::new();
    tree.apply(Path::new("/saved"), level(23, &[]));
    tree.save(&cache).unwrap();
    let mut bytes = fs::read(&cache).unwrap();
    bytes[4] = b'2';
    fs::write(&cache, &bytes).unwrap();
    assert!(SizeTree::load(&cache).is_err());
    bytes[4] = b'1';
    bytes.push(0);
    fs::write(&cache, &bytes).unwrap();
    assert!(SizeTree::load(&cache).is_err());
}

#[test]
fn persist_waiting_for_validation_does_not_walk_all_saved_descendants() {
    let tmp = tempfile::tempdir().unwrap();
    let root = PathBuf::from("/wide");
    let children: Vec<_> = (0..4096).map(|n| root.join(format!("child-{n}"))).collect();
    let mut tree = SizeTree::new();
    tree.apply(
        &root,
        LevelRead {
            mtime: None,
            own_bytes: 7,
            subdirs: children.clone(),
            unreadable: false,
        },
    );
    for child in children {
        tree.apply(&child, level(11, &[]));
    }
    let cache = tmp.path().join("cache.bin");
    tree.save(&cache).unwrap();
    let loaded = SizeTree::load(&cache).unwrap();
    loaded.visits.set(0);
    assert_eq!(loaded.next_reads(&[root], 3).len(), 3);
    assert!(
        loaded.visits.get() < 100,
        "validation wait scanned {} nodes",
        loaded.visits.get()
    );
}

#[test]
fn persist_stale_and_partial_snapshots_cannot_be_confirmed_by_stamp_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache.bin");
    let root = Path::new("/data");
    let child = Path::new("/data/child");
    let mut tree = SizeTree::new();
    tree.apply(root, level(7, &["/data/child"]));
    tree.save(&cache).unwrap();
    let mut loaded = SizeTree::load(&cache).unwrap();
    assert_eq!(
        loaded.get(root),
        Some(DirSize {
            bytes: 7,
            capped: true
        })
    );
    loaded.verify_level(root);
    loaded.verify_level(child);
    assert_eq!(loaded.next_reads(&[root.to_path_buf()], 3), [child]);
    loaded.apply(child, level(11, &[]));
    assert_eq!(
        loaded.get(root),
        Some(DirSize {
            bytes: 18,
            capped: false
        })
    );
    loaded.invalidate_level(root);
    loaded.apply(child, level(23, &[]));
    assert_eq!(
        loaded.get(root).unwrap().bytes,
        18,
        "Stale snapshot stays visible"
    );
    loaded.save(&cache).unwrap();
    let mut reopened = SizeTree::load(&cache).unwrap();
    assert_eq!(reopened.get(root).unwrap().bytes, 18);
    reopened.verify_level(root);
    assert_eq!(reopened.next_reads(&[root.to_path_buf()], 1), [root]);
    reopened.apply(root, level(7, &["/data/child"]));
    reopened.verify_level(child);
    assert_eq!(
        reopened.get(root),
        Some(DirSize {
            bytes: 30,
            capped: false
        })
    );
    // Free arena slots and excluded independent roots survive serialization.
    reopened.apply(Path::new("/data/independent"), level(99, &[]));
    reopened.forget(child);
    reopened.apply(root, level(7, &[]));
    reopened.save(&cache).unwrap();
    let roundtrip = SizeTree::load(&cache).unwrap();
    assert_eq!(
        roundtrip.get(root),
        Some(DirSize {
            bytes: 7,
            capped: false
        })
    );
    assert_eq!(
        roundtrip.get(Path::new("/data/independent")).unwrap().bytes,
        99
    );
    assert!(roundtrip.get(child).is_none());
}

#[test]
fn persist_previously_unreadable_level_requires_read_even_with_matching_stamp() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache.bin");
    let root = Path::new("/data");
    let mut tree = SizeTree::new();
    let mut partial = level(7, &[]);
    partial.unreadable = true;
    tree.apply(root, partial);
    tree.save(&cache).unwrap();
    let mut loaded = SizeTree::load(&cache).unwrap();
    loaded.verify_level(root);
    assert!(!loaded.is_unverified(root));
    assert_eq!(loaded.next_reads(&[root.to_path_buf()], 1), [root]);
    loaded.apply(root, level(19, &[]));
    assert_eq!(
        loaded.get(root),
        Some(DirSize {
            bytes: 19,
            capped: false
        })
    );
}

#[test]
fn persist_large_arena_compacts_even_below_file_limit() {
    // The real-home benchmark exceeded the RSS budget well before a 40 MB file.
    // Keep the large root but fold small descendants into its saved own bytes.
    let root = Path::new("/memory-budget");
    let children: Vec<_> = (0..100_001).map(|n| root.join(n.to_string())).collect();
    let mut tree = SizeTree::new();
    tree.apply(root, LevelRead {
        mtime: None, own_bytes: 2_000_000,
        subdirs: children.clone(), unreadable: false,
    });
    for child in children {
        tree.apply(&child, level(7, &[]));
    }
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache.bin");
    tree.save(&cache).unwrap();
    let loaded = SizeTree::load(&cache).unwrap();
    assert_eq!(loaded.get(root), tree.get(root));
    assert_eq!(loaded.dirs_under(root).len(), 1,
        "large arenas must compact without waiting for the disk budget");
    assert!(fs::metadata(&cache).unwrap().len() < 1000);
}
