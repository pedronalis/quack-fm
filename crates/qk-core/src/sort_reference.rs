//! Frozen pre-stage-5 comparator, used only as a compatibility oracle.
use super::*;

pub(super) fn legacy_natural(a: &str, b: &str) -> Ordering {
    fn digits(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
        let mut run = String::new();
        while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
            run.push(c);
            it.next();
        }
        run
    }
    let mut ac = a.chars().peekable();
    let mut bc = b.chars().peekable();
    loop {
        match (ac.peek().copied(), bc.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let an = digits(&mut ac);
                    let bn = digits(&mut bc);
                    let ta = an.trim_start_matches('0');
                    let tb = bn.trim_start_matches('0');
                    let ta = if ta.is_empty() { "0" } else { ta };
                    let tb = if tb.is_empty() { "0" } else { tb };
                    let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let xl = crate::entry::fold(x);
                    let yl = crate::entry::fold(y);
                    if xl != yl {
                        return xl.cmp(&yl);
                    }
                    ac.next();
                    bc.next();
                }
            }
        }
    }
}

fn legacy_sort(entries: &mut [Entry], key: SortKey, order: SortOrder, folders_first: bool) {
    entries.sort_by(|a, b| {
        let dirs = b.is_dir().cmp(&a.is_dir());
        if folders_first && dirs != Ordering::Equal {
            return dirs;
        }
        let rank = |e: &Entry| {
            if e.is_dir() {
                (0, String::new())
            } else {
                (1, e.extension().unwrap_or_default())
            }
        };
        let ord = match key {
            SortKey::Name => legacy_natural(&a.display_name(), &b.display_name()),
            SortKey::Kind => rank(a)
                .cmp(&rank(b))
                .then_with(|| legacy_natural(&a.display_name(), &b.display_name())),
            _ => unreachable!(),
        };
        if order == SortOrder::Descending {
            ord.reverse()
        } else {
            ord
        }
    });
}

fn names(count: usize) -> Vec<Entry> {
    use std::os::unix::ffi::OsStringExt;
    let mut seed = 0x349a_cd87_f335_8712u64;
    (0..count)
        .map(|i| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let prefix =
                ["área", "Area", "Ção", "IMG_", ".", "", "İ", "ß", "😀"][seed as usize % 9];
            let ext = [".PDF", ".txt", ".JpG", ".", "", ".tar.zst"][seed as usize / 9 % 6];
            let mut name = format!(
                "{prefix}{:0width$}{ext}",
                seed % 100_000,
                width = seed as usize % 70
            )
            .into_bytes();
            if i % 7 == 0 {
                name.push(0xff);
            }
            let name = std::ffi::OsString::from_vec(name);
            Entry::new(
                name.clone(),
                std::path::PathBuf::from(name),
                if i % 13 == 0 {
                    crate::EntryKind::Dir
                } else {
                    crate::EntryKind::File
                },
            )
        })
        .collect()
}

#[test]
fn randomized_sort_preserves_legacy_order_including_non_utf8() {
    use std::os::unix::ffi::OsStringExt;
    let mut entries = names(4000);
    // Different filesystem bytes may share the same lossy display key. Both
    // algorithms must preserve their input order when every sort key is equal.
    for bytes in [b"a\xff10.txt".to_vec(), b"a\xfe10.txt".to_vec(), b"a\x8010.txt".to_vec()] {
        let name = std::ffi::OsString::from_vec(bytes);
        entries.push(Entry::new(name.clone(), name.into(), crate::EntryKind::File));
    }
    for key in [SortKey::Name, SortKey::Kind] {
        for order in [SortOrder::Ascending, SortOrder::Descending] {
            for first in [false, true] {
                let (mut old, mut new) = (entries.clone(), entries.clone());
                legacy_sort(&mut old, key, order, first);
                sort_entries(&mut new, key, order, first);
                assert_eq!(
                    old.iter().map(|e| &e.name).collect::<Vec<_>>(),
                    new.iter().map(|e| &e.name).collect::<Vec<_>>()
                );
            }
        }
    }
    for pair in entries.windows(2) {
        let (a, b) = (
            pair[0].name.to_string_lossy(),
            pair[1].name.to_string_lossy(),
        );
        assert_eq!(legacy_natural(&a, &b), natural_cmp(&a, &b));
    }
}

#[test]
#[ignore = "100k-name benchmark; run under /tmp/quack-bench.lock"]
fn benchmark_sort_100k() {
    let fixture = std::env::var_os("QUACK_SORT_FIXTURE")
        .expect("set QUACK_SORT_FIXTURE to the 100k-name directory");
    let entries: Vec<_> = std::fs::read_dir(fixture)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            Entry::new(e.file_name(), e.path(), crate::EntryKind::File)
        })
        .collect();
    assert_eq!(entries.len(), 100_000);
    for key in [SortKey::Name, SortKey::Kind] {
        for pass in 0..3 {
            for legacy in [true, false] {
                let mut values = entries.clone();
                let start = std::time::Instant::now();
                if legacy {
                    legacy_sort(&mut values, key, SortOrder::Ascending, true);
                } else {
                    sort_entries(&mut values, key, SortOrder::Ascending, true);
                }
                println!(
                    "sort key={key:?} legacy={legacy} pass={pass} ms={:.3}",
                    start.elapsed().as_secs_f64() * 1000.0
                );
            }
        }
    }
}
