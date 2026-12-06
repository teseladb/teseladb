//! What the node reads of its CPU at the start for the math kernels (026 FR-009): the instructions they use and the
//! size of the second-level cache.
//!
//! - [`instructions`]: on aarch64 NEON, the dot product of integers and I8MM; on x86_64 SSE4.1, AVX2, FMA3, AVX-512,
//!   VNNI. AMX needs the tiles the system allows the process, which the math crate asks for when it picks its 8-bit
//!   kernel, so the node takes AMX from that kernel. The node announces them in its inference capability, with the
//!   kernels it picked with them.
//! - [`cache_files`], for the size of the second-level cache: the original's `PosixEnv::GetL2CacheSize` (`core/platform/posix/env.cc`, lines 308 to 341)
//!   asks `sysconf(_SC_LEVEL2_CACHE_SIZE)`, which glibc answers on x86 from the identification words of the CPU (the
//!   math crate reads those itself), and then its CPU library, which reads the caches of the first core in sysfs
//!   (lines 310 to 328). This reads those sysfs files; the math crate turns their text into the size. The node gives
//!   the size to every job of the graph executor (`Job::l2_cache_size`).

/// The text of the `level`, `type` and `size` files of one cache of the first core in sysfs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheFiles {
    /// `level`, such as `2`.
    pub level: String,
    /// `type`: `Data`, `Instruction` or `Unified`.
    pub cache_type: String,
    /// `size`, such as `2048K`.
    pub size: String,
}

/// The folder of the caches of the first core.
const CACHE_DIR: &str = "/sys/devices/system/cpu/cpu0/cache";

/// The caches of the first core in sysfs, `index0`, `index1`… until the first that is not there; none on a system
/// that lists none (a virtual machine may not).
#[must_use]
pub fn cache_files() -> Vec<CacheFiles> {
    let read = |index: usize, file: &str| {
        std::fs::read_to_string(format!("{CACHE_DIR}/index{index}/{file}"))
    };
    let mut caches = Vec::new();
    for index in 0.. {
        let (Ok(level), Ok(cache_type), Ok(size)) =
            (read(index, "level"), read(index, "type"), read(index, "size"))
        else {
            break;
        };
        caches.push(CacheFiles { level, cache_type, size });
    }
    caches
}

/// The instructions of FR-009 this CPU has, by the names the node announces.
#[must_use]
pub fn instructions() -> Vec<&'static str> {
    let mut have = Vec::new();
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::is_aarch64_feature_detected as has;
        for (name, on) in
            [("neon", has!("neon")), ("dotprod", has!("dotprod")), ("i8mm", has!("i8mm"))]
        {
            if on {
                have.push(name);
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::is_x86_feature_detected as has;
        let found = [
            ("sse4.1", has!("sse4.1")),
            ("avx2", has!("avx2")),
            ("fma", has!("fma")),
            ("avx512f", has!("avx512f")),
            ("avx512vnni", has!("avx512vnni")),
            ("avxvnni", has!("avxvnni")),
        ];
        for (name, on) in found {
            if on {
                have.push(name);
            }
        }
    }
    have
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{cache_files, instructions};

    #[test]
    fn the_cpu_reports_the_instructions_of_its_architecture() {
        let have = instructions();
        // Every aarch64 CPU the node runs on has NEON, and every x86_64 one SSE4.1.
        #[cfg(target_arch = "aarch64")]
        assert!(have.contains(&"neon"), "{have:?}");
        #[cfg(target_arch = "x86_64")]
        assert!(have.contains(&"sse4.1"), "{have:?}");
        let mut sorted = have.clone();
        sorted.dedup();
        assert_eq!(sorted, have, "each once");
    }

    #[test]
    fn the_caches_of_sysfs_are_read_until_the_first_missing_one() {
        let caches = cache_files();
        for c in &caches {
            assert!(!c.level.trim().is_empty() && !c.size.trim().is_empty(), "{c:?}");
        }
        // As many as sysfs lists for the first core.
        let listed = (0..)
            .take_while(|i| {
                std::path::Path::new(&format!("{}/index{i}/size", super::CACHE_DIR)).exists()
            })
            .count();
        assert_eq!(caches.len(), listed);
    }
}
