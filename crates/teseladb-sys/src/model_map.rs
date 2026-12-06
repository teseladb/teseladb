//! A model file mapped read-only, once per process (026 FR-013, FR-014, `contracts/model-catalog.md`, «Copia en cada
//! nodo»): its pages are the file's and do not count in a shard's memory. [`ModelMap::page_in`] reads one byte of each
//! page so that no reactor later waits for the disk on one, and [`ModelMap::lock`] fixes the pages with `mlock`; both
//! block, and the server runs them in the pool of blocking calls (023 FR-029). The mapping goes, unlocked, when the
//! value drops.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

unsafe extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn mlock(addr: *const u8, len: usize) -> i32;
    fn munlock(addr: *const u8, len: usize) -> i32;
    fn madvise(addr: *mut u8, len: usize, advice: i32) -> i32;
}

const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;
const MADV_WILLNEED: i32 = 3;
/// The step of [`ModelMap::page_in`]: the smallest page of the platforms the server runs on.
const PAGE: usize = 4096;

/// A file mapped read-only.
#[derive(Debug)]
pub struct ModelMap {
    ptr: *mut u8,
    len: usize,
    locked: bool,
}

// SAFETY: the mapping is read-only and never written through; its bytes may be read from any thread, and it is
// unmapped only by its owner's drop.
unsafe impl Send for ModelMap {}
// SAFETY: as above, shared reads of read-only memory.
unsafe impl Sync for ModelMap {}

impl ModelMap {
    /// Maps the whole file at `path` read-only.
    ///
    /// # Errors
    ///
    /// When the file cannot be opened, is empty, or the system refuses the mapping.
    pub fn open(path: &Path) -> io::Result<ModelMap> {
        let file = File::open(path)?;
        let len = usize::try_from(file.metadata()?.len())
            .map_err(|_| io::Error::other("the file does not fit in the address space"))?;
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "an empty model file"));
        }
        // SAFETY: a new mapping of `len` bytes of an open file, read-only and shared; the kernel picks the address.
        let ptr =
            unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_SHARED, file.as_raw_fd(), 0) };
        if ptr as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(ModelMap { ptr, len, locked: false })
    }

    /// The bytes of the file.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `ptr` maps `len` readable bytes for as long as `self` lives, and nothing writes through them.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// Its length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it is empty; never, since [`ModelMap::open`] refuses an empty file.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Brings every page of the file into memory: the kernel is told it will be needed, and one byte of each page is
    /// read. Returns a sum of those bytes, so that the reads are not left out.
    pub fn page_in(&self) -> u64 {
        // SAFETY: advice on the pages of this mapping; it changes no byte and its failure only loses the hint.
        let _ = unsafe { madvise(self.ptr, self.len, MADV_WILLNEED) };
        let bytes = self.bytes();
        bytes
            .iter()
            .step_by(PAGE)
            .fold(0u64, |s, b| s.wrapping_add(u64::from(std::hint::black_box(*b))))
    }

    /// Locks the pages of the file in memory (`mlock`).
    ///
    /// # Errors
    ///
    /// When the system does not allow it (`RLIMIT_MEMLOCK`, a capability missing): the mapping stays, unlocked.
    pub fn lock(&mut self) -> io::Result<()> {
        if self.locked {
            return Ok(());
        }
        // SAFETY: locks the pages of this mapping, which stay valid while `self` lives.
        if unsafe { mlock(self.ptr, self.len) } != 0 {
            return Err(io::Error::last_os_error());
        }
        self.locked = true;
        Ok(())
    }

    /// Whether its pages are locked.
    #[must_use]
    pub fn locked(&self) -> bool {
        self.locked
    }
}

/// Brings the pages of `bytes`, a table the binary carries, into memory and locks them, as [`ModelMap::page_in`] and
/// [`ModelMap::lock`] do with a file: the sum of one byte per page, or why the system refused the lock.
///
/// # Errors
///
/// When the system does not allow the lock; the pages are in memory all the same.
pub fn pin_static(bytes: &'static [u8]) -> io::Result<u64> {
    let sum = bytes
        .iter()
        .step_by(PAGE)
        .fold(0u64, |s, b| s.wrapping_add(u64::from(std::hint::black_box(*b))));
    if bytes.is_empty() {
        return Ok(sum);
    }
    // SAFETY: locks the pages of a slice that lives as long as the process; it is never unlocked.
    if unsafe { mlock(bytes.as_ptr(), bytes.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(sum)
}

/// Memory of the process locked with `mlock` by [`lock_ranges`], unlocked when the value drops. The owner of the
/// memory drops it before the memory goes.
#[derive(Debug)]
pub struct LockedRanges {
    /// The address and length of each range.
    ranges: Vec<(usize, usize)>,
}

impl LockedRanges {
    /// The bytes locked, as the ranges give them (the system locks whole pages).
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.ranges.iter().map(|&(_, len)| len as u64).sum()
    }
}

/// Brings the pages of each of `ranges` into memory and locks them (`mlock`), as [`ModelMap::lock`] does with a file:
/// the memory of a prepared model that lives on the heap. Empty ranges are left out.
///
/// # Errors
///
/// When the system does not allow a lock: those already locked are unlocked again.
pub fn lock_ranges(ranges: &[&[u8]]) -> io::Result<LockedRanges> {
    let mut locked = LockedRanges { ranges: Vec::with_capacity(ranges.len()) };
    for range in ranges.iter().filter(|r| !r.is_empty()) {
        // SAFETY: locks the pages of a slice that is valid now; the caller keeps it alive until the value drops.
        if unsafe { mlock(range.as_ptr(), range.len()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        locked.ranges.push((range.as_ptr() as usize, range.len()));
    }
    Ok(locked)
}

impl Drop for LockedRanges {
    fn drop(&mut self) {
        for &(at, len) in &self.ranges {
            // SAFETY: unlocks pages this value locked; `munlock` changes no byte and only fails for an unmapped range.
            let _ = unsafe { munlock(at as *const u8, len) };
        }
    }
}

impl Drop for ModelMap {
    fn drop(&mut self) {
        // SAFETY: the mapping of `open`, unlocked if it was locked and unmapped once; no view of it outlives `self`.
        unsafe {
            if self.locked {
                let _ = munlock(self.ptr, self.len);
            }
            let _ = munmap(self.ptr, self.len);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{ModelMap, lock_ranges};

    #[test]
    fn ranges_of_the_heap_are_locked_and_unlocked() {
        let a = vec![7u8; 10_000];
        let b = vec![1u8; 3];
        // A container may refuse the lock; then nothing stays locked.
        if let Ok(locked) = lock_ranges(&[&a, &[], &b]) {
            assert_eq!(locked.bytes(), 10_003);
            drop(locked);
        }
        assert_eq!(a[9_999], 7);
    }

    #[test]
    fn a_file_is_mapped_paged_in_and_locked() {
        let path = std::env::temp_dir().join(format!("teseladb-model-map-{}", std::process::id()));
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let mut m = ModelMap::open(&path).unwrap();
        assert_eq!(m.bytes(), data.as_slice());
        assert_eq!((m.len(), m.is_empty()), (data.len(), false));
        let want: u64 = data.iter().step_by(4096).map(|b| u64::from(*b)).sum();
        assert_eq!(m.page_in(), want);
        // A container may refuse the lock; the mapping stays readable either way.
        let locked = m.lock().is_ok();
        assert_eq!(m.locked(), locked);
        assert_eq!(m.bytes()[9_999], data[9_999]);
        drop(m);
        std::fs::write(&path, b"").unwrap();
        assert!(ModelMap::open(&path).is_err(), "an empty file");
        let _ = std::fs::remove_file(&path);
    }
}
