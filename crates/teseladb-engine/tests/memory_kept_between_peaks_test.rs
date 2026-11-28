//! A shard keeps resident, for a while, the memory a peak touched: a span that is free now is
//! often taken again within seconds, and giving it back in between costs its pages' faults.
//! With the period at a second the one-node load gave 57 GiB back to the system in a run of
//! 190 s and took 7.9 million page faults; with the memory that stayed free 30 s given back, 3.4
//! million, and the node's CPU for each operation went from 1,302 to 1,180 µs (002 series s2).
//! A program with its own `main`: one shard with the engine's own period, which does not poll
//! before it sleeps. Residency is read with mincore(2).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::time::Duration;

use teseladb::engine::core::sleep::sleep_steady;
use teseladb::engine_thread_test_case;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
    fn mincore(addr: *mut c_void, length: usize, vec: *mut u8) -> i32;
}

const PAGE: usize = 4096;
const SIZE: usize = 64 << 20;
/// Sleeps of the shard after the block is freed, each one a chance to give memory back: three
/// seconds and a half in all, more than three periods of a second.
const SLEEPS: u32 = 35;
const SLEEP: Duration = Duration::from_millis(100);

/// Resident pages of `[start, start + len)`, counted in `vec`.
fn resident(start: *mut u8, len: usize, vec: &mut [u8]) -> usize {
    let pages = len.div_ceil(PAGE);
    // SAFETY: the range lies in the shard's mapping, page aligned, and `vec` has a byte per page.
    let r = unsafe { mincore(start.cast(), len, vec.as_mut_ptr()) };
    assert_eq!(r, 0, "mincore failed");
    vec[..pages].iter().filter(|&&b| b & 1 != 0).count()
}

engine_thread_test_case!(a_shard_keeps_for_seconds_the_memory_a_peak_touched, {
    let mut vec = vec![0u8; SIZE / PAGE];
    // SAFETY: malloc has no preconditions.
    let big = unsafe { malloc(SIZE) } as *mut u8;
    assert!(!big.is_null(), "malloc({SIZE}) failed");
    // SAFETY: `big` is a fresh block of `SIZE` bytes.
    unsafe { std::ptr::write_bytes(big, 0x5a, SIZE) };
    assert_eq!(resident(big, SIZE, &mut vec), SIZE / PAGE);
    // SAFETY: a live block, freed once.
    unsafe { free(big.cast()) };
    for _ in 0..SLEEPS {
        sleep_steady(SLEEP).get().unwrap();
    }
    // Free for three seconds and a half: the next peak finds its pages.
    assert_eq!(resident(big, SIZE, &mut vec), SIZE / PAGE, "pages of the free span given back");
});

pub(crate) fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    args.push("--smp=1".to_string());
    args.push("--idle-poll-time-us=0".to_string());
    // A run told the period the engine had, a second, shows the test fail without building the
    // engine twice: the span is given back before the next peak.
    if let Ok(ms) = std::env::var("TESELADB_TEST_MEMORY_RELEASE_MS") {
        args.push(format!("--memory-release-period-ms={ms}"));
    }
    std::process::exit(teseladb::engine::testing::entry_point::testing::entry_point(args));
}
