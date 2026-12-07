//! The size of the CPU's second-level cache, which sizes the blocks of the attention by blocks
//! ([`crate::func::FlashAttention`]): the original's kernel of MultiHeadAttention runs it only when the size is known.
//!
//! The original's `PosixEnv::GetL2CacheSize` (`core/platform/posix/env.cc`, lines 308 to 341) asks, on Linux,
//! `sysconf(_SC_LEVEL2_CACHE_SIZE)`, which glibc answers on x86 from the identification words of the CPU and with 0
//! on aarch64, and then its CPU library, which reads the caches of sysfs (lines 310 to 328); on macOS, which has no
//! `_SC_LEVEL2_CACHE_SIZE`, `sysctl` of `{CTL_HW, HW_L2CACHESIZE}`, the name `hw.l2cachesize` (lines 331 to 339).
//!
//! This crate reads no file and makes no system call (principle II). It reads the identification words glibc reads
//! on x86 and x86_64 itself, leaf 4 (the deterministic cache parameters) and, on AMD and Hygon CPUs, leaf
//! `0x8000_0006` ([`l2_cache_size`]); the sysfs files and the `sysctl` value are read by the program that runs the
//! executor, which gives them to [`l2_from_sysfs`] or [`l2_from_sysctl`], as [`super::cores`] takes the text of the
//! files of the cores, and the size to the runs of the kernels (`KernelContext::with_l2_cache_size` of
//! `teseladb-infer`). A size of 0 (unknown) turns the attention by blocks off, as in the original on a system that
//! does not report its cache.

/// The `type` of a sysfs cache that holds data: a unified cache or a data cache.
const SYSFS_DATA_TYPES: [&str; 2] = ["Unified", "Data"];

/// One cache of sysfs (`/sys/devices/system/cpu/cpu0/cache/index<N>/`): the text of its `level`, `type` and `size`
/// files.
#[derive(Clone, Copy, Debug)]
pub struct SysfsCache<'a> {
    /// The text of `level`, such as `2`.
    pub level: &'a str,
    /// The text of `type`: `Data`, `Instruction` or `Unified`.
    pub cache_type: &'a str,
    /// The text of `size`, such as `2048K`.
    pub size: &'a str,
}

/// The size in bytes of a sysfs `size` text: a number with an optional `K`, `M` or `G`.
fn sysfs_size(text: &str) -> Option<usize> {
    let text = text.trim();
    let (digits, unit) = match text.char_indices().last()? {
        (i, 'K') => (&text[..i], 1 << 10),
        (i, 'M') => (&text[..i], 1 << 20),
        (i, 'G') => (&text[..i], 1 << 30),
        _ => (text, 1),
    };
    digits.parse::<usize>().ok()?.checked_mul(unit)
}

/// The size in bytes of the second-level cache among the caches of sysfs: the first of level 2 that holds data; 0
/// when there is none.
pub fn l2_from_sysfs(caches: &[SysfsCache<'_>]) -> usize {
    caches
        .iter()
        .filter(|c| c.level.trim() == "2" && SYSFS_DATA_TYPES.contains(&c.cache_type.trim()))
        .find_map(|c| sysfs_size(c.size))
        .unwrap_or(0)
}

/// The size in bytes of the second-level cache of the text `sysctl` gives for `hw.l2cachesize`; 0 when it is not
/// a positive number.
pub fn l2_from_sysctl(text: &str) -> usize {
    text.trim().parse::<usize>().unwrap_or(0)
}

/// The size in bytes of the second-level cache in the identification words of the CPU (x86 and x86_64), 0 elsewhere
/// or when they do not give it.
pub fn l2_cache_size() -> usize {
    identified_l2_cache_size()
}

/// The vendors whose second-level cache is in the extended leaf `0x8000_0006`, as glibc reads it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const EXTENDED_LEAF_VENDORS: [&[u8; 12]; 2] = [b"AuthenticAMD", b"HygonGenuine"];
/// The leaf of the deterministic cache parameters.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const CACHE_PARAMETERS_LEAF: u32 = 4;
/// The extended leaf of the second-level cache of AMD and Hygon.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const AMD_L2_LEAF: u32 = 0x8000_0006;
/// The last sub-leaf of leaf 4 read: no CPU describes more caches.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
const MAX_CACHE_SUBLEAVES: u32 = 64;
/// The level of the second-level cache.
const LEVEL_2: u32 = 2;

/// The size in bytes of the cache leaf 4 describes in `eax`, `ebx` and `ecx` when it is a second-level cache;
/// `Some(0)` ends the list (a null cache), `None` is a cache of another level.
pub fn l2_from_cache_parameters(eax: u32, ebx: u32, ecx: u32) -> Option<usize> {
    let cache_type = eax & 0x1f;
    if cache_type == 0 {
        return Some(0);
    }
    let level = (eax >> 5) & 0x7;
    if level != LEVEL_2 {
        return None;
    }
    let ways = ((ebx >> 22) & 0x3ff) as usize + 1;
    let partitions = ((ebx >> 12) & 0x3ff) as usize + 1;
    let line_size = (ebx & 0xfff) as usize + 1;
    let sets = ecx as usize + 1;
    Some(ways * partitions * line_size * sets)
}

/// The size in bytes of the second-level cache that leaf `0x8000_0006` gives in `ecx`: its 16 high bits in KiB.
pub fn l2_from_amd_leaf(ecx: u32) -> usize {
    ((ecx >> 16) as usize) * 1024
}

/// The size in bytes of the second-level cache in the identification words of the CPU, 0 when they do not give it.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn identified_l2_cache_size() -> usize {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::__cpuid_count;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::__cpuid_count;

    let vendor_leaf = __cpuid_count(0, 0);
    let mut vendor = [0u8; 12];
    vendor[..4].copy_from_slice(&vendor_leaf.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&vendor_leaf.edx.to_le_bytes());
    vendor[8..].copy_from_slice(&vendor_leaf.ecx.to_le_bytes());
    if EXTENDED_LEAF_VENDORS.contains(&&vendor) {
        let max_extended = __cpuid_count(0x8000_0000, 0).eax;
        return if max_extended >= AMD_L2_LEAF {
            l2_from_amd_leaf(__cpuid_count(AMD_L2_LEAF, 0).ecx)
        } else {
            0
        };
    }
    if vendor_leaf.eax < CACHE_PARAMETERS_LEAF {
        return 0;
    }
    for sub_leaf in 0..MAX_CACHE_SUBLEAVES {
        let r = __cpuid_count(CACHE_PARAMETERS_LEAF, sub_leaf);
        if let Some(size) = l2_from_cache_parameters(r.eax, r.ebx, r.ecx) {
            return size;
        }
    }
    0
}

/// The size in bytes of the second-level cache in the identification words of the CPU: none outside x86.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn identified_l2_cache_size() -> usize {
    0
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn cache_parameters_give_the_size_of_the_second_level() {
        // A unified cache of level 2, 16 ways, 1 partition, lines of 64 bytes, 1024 sets: 1 MiB.
        let eax = (2 << 5) | 3;
        let ebx = (15 << 22) | 63;
        assert_eq!(l2_from_cache_parameters(eax, ebx, 1023), Some(1 << 20));
    }

    #[test]
    fn cache_parameters_of_another_level_or_null() {
        // A data cache of level 1, then the null cache that ends the list.
        assert_eq!(l2_from_cache_parameters((1 << 5) | 1, 63, 63), None);
        assert_eq!(l2_from_cache_parameters(0, 0, 0), Some(0));
    }

    #[test]
    fn sysfs_gives_the_first_level_2_cache_of_data() {
        let caches = [
            SysfsCache { level: "1\n", cache_type: "Data\n", size: "64K\n" },
            SysfsCache { level: "1\n", cache_type: "Instruction\n", size: "64K\n" },
            SysfsCache { level: "2\n", cache_type: "Unified\n", size: "2048K\n" },
            SysfsCache { level: "3\n", cache_type: "Unified\n", size: "32M\n" },
        ];
        assert_eq!(l2_from_sysfs(&caches), 2048 * 1024);
        assert_eq!(l2_from_sysfs(&caches[..2]), 0);
        assert_eq!(sysfs_size("1G"), Some(1 << 30));
        assert_eq!(sysfs_size("512"), Some(512));
        assert_eq!(sysfs_size("K"), None);
    }

    #[test]
    fn sysctl_gives_bytes() {
        assert_eq!(l2_from_sysctl("4194304\n"), 4 << 20);
        assert_eq!(l2_from_sysctl("-1"), 0);
    }

    #[test]
    fn amd_leaf_gives_kib() {
        assert_eq!(l2_from_amd_leaf((512 << 16) | 0x6140), 512 * 1024);
    }
}
