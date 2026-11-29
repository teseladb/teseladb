//! A large allocation takes the pages it asks for (023 FR-056), not the power of two above
//! them: the rest of the buddy span it starts stays free. One that shrinks keeps the pages that
//! hold what is left. Whatever their sizes and the order they are freed in, every page comes
//! back and the blocks keep their bytes meanwhile.

#![cfg(target_os = "linux")]
// This file calls the allocator's C entry points directly; every `unsafe` block states why it
// is sound in a `// SAFETY:` comment.
#![allow(unsafe_code)]

use std::ffi::c_void;

use teseladb::engine::core::future::make_ready_future;
use teseladb::engine::core::memory;
use teseladb::engine_test_case;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

const PAGE: usize = 4096;
const KIB: usize = 1 << 10;

/// `size` bytes, each written with `byte`.
fn filled(size: usize, byte: u8) -> *mut u8 {
    // SAFETY: malloc has no preconditions.
    let p = unsafe { malloc(size) } as *mut u8;
    assert!(!p.is_null(), "malloc({size}) failed");
    // SAFETY: `p` is a fresh block of `size` bytes.
    unsafe { std::ptr::write_bytes(p, byte, size) };
    p
}

/// Whether the `size` bytes at `p` all read `byte`.
fn holds(p: *mut u8, size: usize, byte: u8) -> bool {
    // SAFETY: `p` is a live block of at least `size` bytes.
    unsafe { std::slice::from_raw_parts(p, size) }.iter().all(|&b| b == byte)
}

engine_test_case!(a_large_allocation_takes_the_pages_it_asks_for, {
    let before = memory::free_memory();
    // 20 KiB are five pages; the buddy span that holds them has eight.
    let p = filled(20 * KIB, 0x5a);
    assert_eq!(memory::object_size(p.cast()), 5 * PAGE);
    assert_eq!(before - memory::free_memory(), 5 * PAGE);
    // A whole number of pages that is a power of two takes its buddy span, as before.
    let q = filled(32 * KIB, 0x6b);
    assert_eq!(memory::object_size(q.cast()), 8 * PAGE);
    assert_eq!(before - memory::free_memory(), 13 * PAGE);
    assert!(holds(p, 20 * KIB, 0x5a) && holds(q, 32 * KIB, 0x6b));
    // SAFETY: live blocks, each freed once.
    unsafe {
        free(p.cast());
        free(q.cast());
    }
    assert_eq!(memory::free_memory(), before, "every page came back");
    make_ready_future(())
});

// An object of more than three pages takes the pages it needs, and they go back when it is
// freed. From a pool of objects of 16 KiB it took a place in a span of four of them, which
// went back only once the four were free.
engine_test_case!(an_object_of_more_than_three_pages_takes_pages, {
    let before = memory::free_memory();
    let p = filled(14 * KIB, 0x4d);
    assert_eq!(memory::object_size(p.cast()), 4 * PAGE);
    assert_eq!(before - memory::free_memory(), 4 * PAGE, "the pages of one object");
    let q = filled(16 * KIB, 0x4e);
    assert_eq!(before - memory::free_memory(), 8 * PAGE);
    // SAFETY: a live block, freed once.
    unsafe { free(p.cast()) };
    assert_eq!(before - memory::free_memory(), 4 * PAGE, "its pages came back with it");
    assert!(holds(q, 16 * KIB, 0x4e));
    // SAFETY: a live block, freed once.
    unsafe { free(q.cast()) };
    assert_eq!(memory::free_memory(), before);
    // Three pages or less still come from a pool: the object has the size of its class.
    let small = filled(12 * KIB, 0x4f);
    assert_eq!(memory::object_size(small.cast()), 12 * KIB);
    // SAFETY: a live block, freed once.
    unsafe { free(small.cast()) };
    make_ready_future(())
});

// An aligned request is served with its size rounded up to a power of two when it comes from a
// pool. One of more than two pages would be rounded past the last pool, which is of three: it
// takes pages, aligned as it asks, and its sized free gives them back. A buffer of three
// blocks for direct I/O is such a request.
engine_test_case!(an_aligned_request_past_the_last_power_of_two_pool_takes_pages, {
    let before = memory::free_memory();
    for size in [9 * KIB, 12 * KIB, 13 * KIB, 16 * KIB] {
        let p = memory::allocate_aligned(PAGE, size) as *mut u8;
        assert!(!p.is_null());
        assert_eq!(p as usize % PAGE, 0, "{size} bytes aligned to a page");
        assert_eq!(memory::object_size(p.cast()), size.div_ceil(PAGE) * PAGE);
        // SAFETY: a fresh block of `size` bytes.
        unsafe { std::ptr::write_bytes(p, 0x77, size) };
        assert!(holds(p, size, 0x77));
        memory::free_aligned(p.cast(), PAGE, size);
    }
    assert_eq!(memory::free_memory(), before, "every page came back");
    // Two pages or less, aligned, still come from a pool of a power of two.
    let small = memory::allocate_aligned(PAGE, 5 * KIB) as *mut u8;
    assert_eq!(small as usize % PAGE, 0);
    assert_eq!(memory::object_size(small.cast()), 8 * KIB);
    memory::free_aligned(small.cast(), PAGE, 5 * KIB);
    make_ready_future(())
});

engine_test_case!(a_large_allocation_that_shrinks_keeps_the_pages_it_needs, {
    let before = memory::free_memory();
    let p = filled(300 * KIB, 0x3c);
    assert_eq!(memory::object_size(p.cast()), 75 * PAGE);
    // SAFETY: a live block; the result replaces it.
    let r = unsafe { realloc(p.cast(), 100 * KIB) } as *mut u8;
    assert_eq!(r, p, "it shrinks where it is");
    assert_eq!(memory::object_size(r.cast()), 25 * PAGE);
    assert_eq!(before - memory::free_memory(), 25 * PAGE);
    assert!(holds(r, 100 * KIB, 0x3c));
    // SAFETY: a live block, freed once.
    unsafe { free(r.cast()) };
    assert_eq!(memory::free_memory(), before, "every page came back");
    make_ready_future(())
});

// Blocks of every number of pages from 5 to 80, some of them shrunk, freed in an order that is
// not the one they were made in: each keeps its bytes while it lives, the pieces left free
// between them are taken by the blocks that fit, and at the end every page is free again and
// joined into the spans there were before.
engine_test_case!(blocks_of_any_number_of_pages_come_and_go, {
    // Its own list is made first, so that the counts below see only the blocks.
    let mut blocks: Vec<(*mut u8, usize, u8)> = Vec::with_capacity(1024);
    let before = (memory::free_memory(), memory::free_spans_by_size());
    for round in 0..4usize {
        for pages in 5..=80usize {
            let size = pages * PAGE - (pages * 37 + round * 101) % PAGE;
            let byte = (pages + round * 7) as u8;
            let mut p = filled(size, byte);
            let mut size = size;
            if (pages + round) % 5 == 0 {
                size = size / 3 + 1;
                // SAFETY: a live block; the result replaces it.
                p = unsafe { realloc(p.cast(), size) } as *mut u8;
                assert!(!p.is_null());
            }
            blocks.push((p, size, byte));
        }
        // Every third block goes now, the rest stay through the next rounds.
        let mut k = 0;
        blocks.retain(|&(p, size, byte)| {
            k += 1;
            if k % 3 != round % 3 {
                return true;
            }
            assert!(holds(p, size, byte), "a block of {size} bytes lost its bytes");
            // SAFETY: a live block, freed once.
            unsafe { free(p.cast()) };
            false
        });
    }
    for &(p, size, byte) in blocks.iter().rev() {
        assert!(holds(p, size, byte), "a block of {size} bytes lost its bytes");
        // SAFETY: a live block, freed once.
        unsafe { free(p.cast()) };
    }
    blocks.clear();
    let after = (memory::free_memory(), memory::free_spans_by_size());
    assert_eq!(after.0, before.0, "every page came back");
    assert_eq!(after.1, before.1, "the pages joined again into the spans they were cut from");
    make_ready_future(())
});
