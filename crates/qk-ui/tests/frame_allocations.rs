use qk_core::{Entry, EntryKind};
use qk_ui::{icons, theme::Palette};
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
fn icons_and_warm_font_helpers_allocate_nothing() {
    let palette = Palette::new(true);
    // Lazy families allocate once, never once per row/frame.
    for size in [12.0, 17.0] {
        std::hint::black_box(palette.text_font(size));
        std::hint::black_box(palette.medium_font(size));
        std::hint::black_box(palette.strong_font(size));
        std::hint::black_box(palette.mono_medium_font(size));
    }
    for name in [
        "Relatório.JPG",
        "Cargo.toml",
        "DOCKERFILE.dev",
        ".GiTiGnOrE",
        "arquivo.muitoextenso1234567890",
        "a.日本",
    ] {
        let entry = Entry::new(name.into(), name.into(), EntryKind::File);
        let count = allocations(|| {
            std::hint::black_box(icons::icon_for(&entry));
            std::hint::black_box(palette.text_font(13.0));
            std::hint::black_box(palette.medium_font(17.0));
            std::hint::black_box(palette.strong_font(13.0));
            std::hint::black_box(palette.mono_medium_font(13.0));
        });
        assert_eq!(count, 0, "{name}");
    }
}
