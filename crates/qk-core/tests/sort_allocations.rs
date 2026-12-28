use qk_core::{sort_entries, Entry, EntryKind, SortKey, SortOrder};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counted;
thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}
// SAFETY: delegates allocation and deallocation directly to `std::alloc::System`.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ENABLED.with(|on| {
            if on.get() {
                COUNT.with(|n| n.set(n.get() + 1));
            }
        });
        // SAFETY: forwards valid allocation request to System allocator.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwards valid allocation pointer and layout to System deallocator.
        unsafe {
            System.dealloc(ptr, layout);
        }
    }
}
#[global_allocator]
static ALLOCATOR: Counted = Counted;

fn allocations(f: impl FnOnce()) -> usize {
    COUNT.with(|n| n.set(0));
    ENABLED.with(|on| on.set(true));
    f();
    ENABLED.with(|on| on.set(false));
    COUNT.with(Cell::get)
}

#[test]
fn displaying_valid_file_names_allocates_nothing() {
    let entry = Entry::new("Relatório.JPG".into(), "/files/Relatório.JPG".into(), EntryKind::File);
    let count = allocations(|| {
        assert_eq!(std::hint::black_box(entry.display_name()), "Relatório.JPG");
    });
    assert_eq!(count, 0, "valid UTF-8 names must borrow their filesystem bytes");
}

#[test]
fn natural_comparison_allocates_nothing_for_long_digits() {
    let count = allocations(|| {
        assert!(qk_core::entry::natural_cmp(
            "área0000000009999999999999999",
            "Area10000000000000000"
        )
        .is_lt());
    });
    assert_eq!(count, 0, "digit runs must be borrowed slices");
}

#[test]
fn sorting_allocations_grow_with_entries_instead_of_comparisons() {
    for key in [SortKey::Name, SortKey::Kind] {
        let mut entries: Vec<_> = (0..4096)
            .map(|i| {
                let name = format!("área{:08}.JPG", (i * 7919) % 4096);
                Entry::new(name.clone().into(), name.into(), EntryKind::File)
            })
            .collect();
        let count = allocations(|| sort_entries(&mut entries, key, SortOrder::Ascending, true));
        println!(
            "sort key={key:?} entries={} allocations={count}",
            entries.len()
        );
        assert!(
            count <= entries.len() * 2 + 10,
            "{key:?}: {count} allocations for {} entries",
            entries.len()
        );
    }
}
