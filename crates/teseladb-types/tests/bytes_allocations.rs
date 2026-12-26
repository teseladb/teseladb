//! A buffer takes memory once, for the bytes it keeps, and an empty one takes none: a copy of a slice went through a
//! `Vec`, so it took memory twice and copied the bytes twice, on each value written to a memtable and each entry
//! read from a message.
// The counting allocator implements `GlobalAlloc`, an unsafe trait.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

use teseladb_types::Bytes;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: every call forwards to the system allocator with the same arguments; the thread-local counter has a constant
// initializer and no destructor, so counting never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: forwarded as received.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded as received.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: forwarded as received.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// How many times `make` takes memory; the value it gives is dropped after the count.
fn allocations<T>(make: impl FnOnce() -> T) -> usize {
    let before = ALLOCATIONS.with(Cell::get);
    let value = black_box(make());
    let after = ALLOCATIONS.with(Cell::get);
    drop(value);
    after - before
}

#[test]
fn a_copy_of_a_slice_takes_memory_once() {
    let bytes: Vec<u8> = (0u8..=255).collect();
    for len in [1, 7, 8, 64, 256] {
        assert_eq!(allocations(|| Bytes::copy_from_slice(&bytes[..len])), 1, "{len} bytes");
        assert_eq!(allocations(|| Bytes::from(&bytes[..len])), 1, "{len} bytes");
    }
    assert_eq!(allocations(|| Bytes::from("ping")), 1);
    // A `Vec` keeps no room for the count, so its bytes move once.
    let owned = bytes.clone();
    assert_eq!(allocations(|| Bytes::from_vec(owned)), 1);
}

#[test]
fn an_empty_buffer_takes_no_memory() {
    assert_eq!(allocations(Bytes::new), 0);
    assert_eq!(allocations(Bytes::default), 0);
    assert_eq!(allocations(|| Bytes::copy_from_slice(&[])), 0);
    assert_eq!(allocations(|| Bytes::from_vec(Vec::new())), 0);
    assert_eq!(allocations(|| Bytes::from("")), 0);
}

#[test]
fn sharing_and_slicing_take_no_memory() {
    let b = Bytes::from("0123456789");
    assert_eq!(allocations(|| b.clone()), 0);
    assert_eq!(allocations(|| b.slice(2..5)), 0);
    assert_eq!(allocations(|| b.slice(4..4)), 0);
}
