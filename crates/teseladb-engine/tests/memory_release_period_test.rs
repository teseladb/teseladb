//! A shard told to give no free memory back keeps resident what a peak touched
//! (`--memory-release-period-ms=0`). By default an idle shard gives back, at most once a second
//! and before a sleep, the spans that stayed free a whole period, and the next allocation of
//! them faults their pages in again: on the one-node load the node took 17,700 page faults a
//! second where its resident memory grew by 2,300 pages a second (002 runs n2bp and n11). A run
//! measures the load without those faults with the period at zero. A program with its own
//! `main`: one shard that does not poll before it sleeps. Residency is read with mincore(2).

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
/// Sleeps of the shard after the block is freed, each one a chance to give memory back: more
/// than three of the default periods in all.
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

engine_thread_test_case!(a_shard_told_not_to_gives_no_free_memory_back, {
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
    // The span stayed free for more than three periods and the shard slept many times.
    assert_eq!(resident(big, SIZE, &mut vec), SIZE / PAGE, "pages of the free span given back");
});

pub(crate) fn main() {
    let mut args: Vec<String> = std::env::args().collect();
    args.push("--smp=1".to_string());
    args.push("--idle-poll-time-us=0".to_string());
    args.push("--memory-release-period-ms=0".to_string());
    std::process::exit(teseladb::engine::testing::entry_point::testing::entry_point(args));
}
