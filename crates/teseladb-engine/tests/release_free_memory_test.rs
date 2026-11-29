//! A shard gives back to the system the memory a peak touched and no longer uses
//! (`memory::release_free_memory`): what stayed unused from one call to the next leaves the
//! resident set, whatever became of the spans that held it, and the next allocation of it
//! works. A block in use, or memory taken again between two calls, keeps its pages. Residency
//! is read with mincore(2).

#![cfg(target_os = "linux")]
// This file calls the allocator's C entry points and mincore(2) directly; every `unsafe` block
// states why it is sound in a `// SAFETY:` comment.
#![allow(unsafe_code)]

use std::ffi::c_void;

use teseladb::engine::core::future::make_ready_future;
use teseladb::engine::core::memory;
use teseladb::engine_test_case;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
    fn mincore(addr: *mut c_void, length: usize, vec: *mut u8) -> i32;
}

const PAGE: usize = 4096;
const MIB: usize = 1 << 20;
const SIZE: usize = 64 * MIB;

/// Resident pages of `[start, start + len)`, counted in `vec` (allocated before, so that
/// counting allocates nothing between two calls of the release).
fn resident(start: *mut u8, len: usize, vec: &mut [u8]) -> usize {
    let pages = len.div_ceil(PAGE);
    // SAFETY: the range lies in the shard's mapping, page aligned, and `vec` has a byte per page.
    let r = unsafe { mincore(start.cast(), len, vec.as_mut_ptr()) };
    assert_eq!(r, 0, "mincore failed");
    vec[..pages].iter().filter(|&&b| b & 1 != 0).count()
}

/// `size` bytes, every page written.
fn touched(size: usize) -> *mut u8 {
    // SAFETY: malloc has no preconditions.
    let p = unsafe { malloc(size) } as *mut u8;
    assert!(!p.is_null(), "malloc({size}) failed");
    // SAFETY: `p` is a fresh block of `size` bytes.
    unsafe { std::ptr::write_bytes(p, 0x5a, size) };
    p
}

/// Brings the shard to rest before a test, whatever ran before it: after two calls everything
/// that is free and large was given back, and the calls that follow give back only what a
/// test frees.
fn settled() {
    memory::release_free_memory();
    memory::release_free_memory();
}

/// Whether the `size` bytes at `p` all read `0x5a`.
fn intact(p: *mut u8, size: usize) -> bool {
    // SAFETY: `p` is a live block of `size` bytes.
    unsafe { std::slice::from_raw_parts(p, size) }.iter().all(|&b| b == 0x5a)
}

engine_test_case!(memory_free_since_the_last_call_goes_back_to_the_system, {
    let mut vec = vec![0u8; SIZE / PAGE];
    settled();
    let kept = touched(16 * MIB);
    let big = touched(SIZE);
    assert_eq!(resident(big, SIZE, &mut vec), SIZE / PAGE);
    // SAFETY: a live block, freed once.
    unsafe { free(big.cast()) };
    // Nothing goes at the first call: the block was in use in the period it ends.
    let before = memory::released_bytes();
    memory::release_free_memory();
    assert_eq!(resident(big, SIZE, &mut vec), SIZE / PAGE, "nothing goes at the first call");
    assert_eq!(memory::released_bytes(), before, "nothing counted at the first call");
    let released = memory::release_free_memory();
    assert!(released >= SIZE, "the freed 64 MiB are among the spans given back: {released}");
    // The shard counts what it gave back.
    assert_eq!(memory::released_bytes() - before, released as u64);
    assert_eq!(resident(big, SIZE, &mut vec), 0, "the freed block left the resident set");
    // What was given back once is not given back again while it stays free.
    assert_eq!(memory::release_free_memory(), 0);
    // The block in use kept its pages and its bytes.
    assert_eq!(resident(kept, 16 * MIB, &mut vec), 16 * MIB / PAGE);
    assert!(intact(kept, 16 * MIB));
    // The memory given back is allocated again and used as any other.
    let again = touched(SIZE);
    assert!(intact(again, SIZE));
    memory::release_free_memory();
    memory::release_free_memory();
    assert_eq!(resident(again, SIZE, &mut vec), SIZE / PAGE, "a block in use stays");
    assert!(intact(again, SIZE));
    // SAFETY: live blocks, each freed once.
    unsafe {
        free(again.cast());
        free(kept.cast());
    }
    make_ready_future(())
});

engine_test_case!(a_span_taken_again_between_two_calls_keeps_its_pages, {
    let mut vec = vec![0u8; SIZE / PAGE];
    settled();
    let first = touched(SIZE);
    // SAFETY: a live block, freed once.
    unsafe { free(first.cast()) };
    memory::release_free_memory();
    // Taken and written between the two calls: the second call must not drop what it holds.
    let second = touched(SIZE);
    memory::release_free_memory();
    assert!(intact(second, SIZE));
    assert_eq!(resident(second, SIZE, &mut vec), SIZE / PAGE);
    // SAFETY: a live block, freed once.
    unsafe { free(second.cast()) };
    make_ready_future(())
});

// Half of a span stayed unused for a whole period, and the other half was freed in it and
// joined the first: the span that holds both was not there at the last call. As much as
// stayed unused goes back all the same (023 FR-055); by the spans that stay the same from one
// call to the next, nothing of it would. The counts leave a mebibyte of room: a call may take
// a page or two for its own lists.
engine_test_case!(memory_that_stayed_unused_goes_back_though_its_span_changed, {
    const HALF: usize = SIZE / 2;
    let mut vec = vec![0u8; SIZE / PAGE];
    settled();
    // Two blocks that are the two halves of one span: one right after the other, the first
    // where a span of both starts.
    let mut blocks: Vec<*mut u8> = Vec::new();
    let (a, b) = loop {
        let p = touched(HALF);
        let pair = blocks.iter().copied().find_map(|q| {
            let (lo, hi) = if (q as usize) < (p as usize) { (q, p) } else { (p, q) };
            let halves = hi as usize == lo as usize + HALF && (lo as usize).is_multiple_of(SIZE);
            halves.then_some((lo, hi))
        });
        blocks.push(p);
        if let Some(pair) = pair {
            break pair;
        }
        assert!(blocks.len() < 32, "no two halves of one span in 32 blocks");
    };
    for p in blocks {
        if p != a && p != b {
            // SAFETY: a live block, freed once.
            unsafe { free(p.cast()) };
        }
    }
    assert_eq!(resident(a, SIZE, &mut vec), SIZE / PAGE);
    // SAFETY: a live block, freed once.
    unsafe { free(a.cast()) };
    // A period ends: both halves were in use in it, and nothing of them goes.
    assert_eq!(memory::release_free_memory(), 0);
    assert_eq!(resident(a, SIZE, &mut vec), SIZE / PAGE);
    // The second half is freed and joins the first into a span that was not there before.
    // SAFETY: a live block, freed once.
    unsafe { free(b.cast()) };
    let released = memory::release_free_memory();
    assert!(released >= HALF - MIB, "what stayed unused goes back: {released}");
    let left = resident(a, SIZE, &mut vec);
    assert!(left <= (HALF + MIB) / PAGE, "half of the span leaves: {left} pages stay");
    // The next period nothing is taken: the rest goes too.
    memory::release_free_memory();
    let left = resident(a, SIZE, &mut vec);
    assert!(left <= MIB / PAGE, "the rest of the span leaves: {left} pages stay");
    // The memory given back is allocated again and used as any other.
    let again = touched(SIZE);
    assert!(intact(again, SIZE));
    // SAFETY: a live block, freed once.
    unsafe { free(again.cast()) };
    make_ready_future(())
});
