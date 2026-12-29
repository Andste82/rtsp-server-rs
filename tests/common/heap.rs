//! Counts the heap use of everything except the test itself.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

struct Counting;

/// Allocations so far.
pub static COUNT: AtomicUsize = AtomicUsize::new(0);
/// Bytes in use.
pub static BYTES: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    /// The test client allocates as it likes. Its thread is not counted.
    static IGNORED: Cell<bool> = const { Cell::new(false) };
}

fn count(bytes: isize, allocations: usize) {
    if !IGNORED.try_with(Cell::get).unwrap_or(false) {
        COUNT.fetch_add(allocations, Ordering::Relaxed);
        BYTES.fetch_add(bytes, Ordering::Relaxed);
    }
}

// SAFETY: every call is forwarded unchanged to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize, 1);
        System.alloc(layout)
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size as isize - layout.size() as isize, 1);
        System.realloc(ptr, layout, new_size)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-(layout.size() as isize), 0);
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `f` without counting its allocations.
pub fn uncounted<T>(f: impl FnOnce() -> T) -> T {
    let before = IGNORED.replace(true);
    let result = f();
    IGNORED.set(before);
    result
}
