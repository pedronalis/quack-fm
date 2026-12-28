//! Deterministic property and adversarial tests (inline xorshift64, zero external crates).

use qk_core::batch_rename::{self, RenameMode};
use qk_core::paths::{percent_decode_bytes, percent_encode_bytes, uri_to_path};
use qk_core::search_query::parse as parse_query;
use qk_core::sizetree::{LevelRead, SizeTree};
use qk_core::{sort_entries, Entry, EntryKind, SortKey, SortOrder};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, max: usize) -> usize {
        (self.next_u64() as usize) % max
    }
}

#[test]
fn sort_entries_is_deterministic_and_total_across_random_inputs() {
    let mut rng = Rng(0x51a7_c0de_f00d_cafe);
    let alphabet = ["a", "B", "10", "2", "á", "z", "foto", ".", "dir", "File"];
    for key in [SortKey::Name, SortKey::Size, SortKey::Modified, SortKey::Created, SortKey::Kind] {
        for order in [SortOrder::Ascending, SortOrder::Descending] {
            let mut entries = Vec::with_capacity(40);
            for i in 0..40 {
                let name = format!("{}{}_{i}", alphabet[rng.range(alphabet.len())], rng.range(20));
                let kind = match rng.range(4) {
                    0 => EntryKind::Dir,
                    1 => EntryKind::Symlink,
                    _ => EntryKind::File,
                };
                let mut e = Entry::new(OsString::from(&name), format!("/r/{name}").into(), kind);
                e.size = (rng.range(3) != 0).then_some(rng.next_u64() % 1_000_000);
                e.mtime = (rng.range(3) != 0)
                    .then_some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(rng.next_u64() % 2_000_000_000));
                entries.push(e);
            }
            let mut reversed = entries.clone();
            reversed.reverse();
            sort_entries(&mut entries, key, order, true);
            sort_entries(&mut reversed, key, order, true);
            if matches!(key, SortKey::Name | SortKey::Kind) {
                assert_eq!(
                    entries.iter().map(|e| &e.path).collect::<Vec<_>>(),
                    reversed.iter().map(|e| &e.path).collect::<Vec<_>>(),
                    "sort must be order-independent for {key:?} {order:?}"
                );
            } else {
                // Non-name sorts are stable without a name/path tie-breaker: assert key sequence matches.
                let key_of = |e: &Entry| (
                    !e.is_dir(),
                    match key {
                        SortKey::Size => Some(e.size.unwrap_or(0)),
                        SortKey::Modified => e.mtime.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()),
                        SortKey::Created => e.created.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()),
                        _ => None,
                    },
                );
                assert_eq!(
                    entries.iter().map(key_of).collect::<Vec<_>>(),
                    reversed.iter().map(key_of).collect::<Vec<_>>(),
                    "sort keys must be order-independent for {key:?} {order:?}"
                );
            }
            let snapshot = entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
            sort_entries(&mut entries, key, order, true);
            assert_eq!(
                entries.iter().map(|e| &e.path).collect::<Vec<_>>(),
                snapshot.iter().collect::<Vec<_>>(),
                "sort must be idempotent for {key:?} {order:?}"
            );
        }
    }
}

#[test]
fn sizetree_survives_random_mutations_and_corrupted_snapshots() {
    let mut rng = Rng(0xbad5_eed1_2345_6789);
    let mut tree = SizeTree::new();
    let root = Path::new("/root");
    let children: Vec<_> = (0..12).map(|i| root.join(format!("d{i}"))).collect();
    tree.apply(
        root,
        LevelRead {
            own_bytes: 128,
            subdirs: children.clone(),
            mtime: None,
            unreadable: false,
        },
    );
    for child in &children {
        tree.apply(
            child,
            LevelRead {
                own_bytes: rng.next_u64() % 10_000,
                subdirs: Vec::new(),
                mtime: None,
                unreadable: rng.range(4) == 0,
            },
        );
    }
    for _ in 0..6 {
        let p = &children[rng.range(children.len())];
        tree.forget(p);
    }

    let tmp = std::env::temp_dir().join(format!("quack-prop-qksz-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let file = tmp.join("sizes.bin");
    tree.save(&file).expect("save QKSZ1");
    let valid = std::fs::read(&file).unwrap();
    assert_eq!(&valid[..5], b"QKSZ1");

    // Truncated snapshots must fail cleanly without panicking.
    for cut in [0, 1, 4, 5, 8, valid.len() / 2, valid.len().saturating_sub(1)] {
        std::fs::write(&file, &valid[..cut.min(valid.len())]).unwrap();
        assert!(SizeTree::load(&file).is_err(), "truncated snapshot of {cut} bytes must fail");
    }
    // Single-byte corruptions must never panic and must be rejected by BLAKE3.
    for i in (0..valid.len()).step_by(3.max(valid.len() / 20)) {
        let mut flipped = valid.clone();
        flipped[i] ^= 0xff;
        std::fs::write(&file, &flipped).unwrap();
        assert!(SizeTree::load(&file).is_err(), "corrupted byte at {i} must fail");
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn paths_queries_and_batch_rename_reject_adversarial_inputs() {
    let mut rng = Rng(0x0ddc_0ffe_e123_4567);
    for _ in 0..64 {
        let len = rng.range(32);
        let bytes: Vec<u8> = (0..len).map(|_| rng.next_u64() as u8).collect();
        let encoded = percent_encode_bytes(&bytes);
        assert_eq!(percent_decode_bytes(&encoded), bytes);
    }
    assert_eq!(uri_to_path("file://%2Fetc%2Fpasswd"), None);
    assert_eq!(uri_to_path("file://localhost/tmp/ok"), Some("/tmp/ok".into()));
    assert_eq!(uri_to_path("file://LOCALHOST/tmp/ok"), Some("/tmp/ok".into()));
    assert_eq!(percent_decode_bytes("%+5"), b"%+5");
    assert_eq!(uri_to_path("file:///tmp/a%00b"), None);

    let now = std::time::SystemTime::now();
    for input in ["", "   ", "ext:", "tam:>99999999999999999999TB", "data:hoje \"unclosed", "a\\b\\c"] {
        let _ = parse_query(input, now);
    }

    let items = vec![(OsString::from("a.txt"), false)];
    let existing = HashSet::new();
    assert!(batch_rename::plan(&items, &RenameMode::Append { text: "x\0y".into(), at_start: false }, &existing).is_err());
    assert!(batch_rename::plan(&items, &RenameMode::Append { text: "x/y".into(), at_start: true }, &existing).is_err());
    let huge_pad = "0".repeat(120) + "1";
    let res = batch_rename::plan(&items, &RenameMode::Number { base: "f".into(), start: huge_pad }, &existing);
    assert!(res.is_ok());
}
