//! The second-level cache of the machine the tests run on, read as the original's `PosixEnv::GetL2CacheSize` reads
//! it (`core/platform/posix/env.cc`, lines 308 to 341): on Linux the caches of sysfs, which its CPU library reads when
//! `sysconf` gives nothing (as on aarch64); on macOS `sysctl` of `hw.l2cachesize`. The crate reads neither (principle
//! II): the program that runs the executor does, as this test does, and gives the size to the runs of the kernels.

use teseladb_infer_math::platform::cache::l2_cache_size;

/// The caches of the first core in sysfs, `index0`, `index1`… until the first that is not there.
#[cfg(target_os = "linux")]
fn system_l2_cache_size() -> Option<usize> {
    use teseladb_infer_math::platform::cache::{SysfsCache, l2_from_sysfs};
    const CACHE_DIR: &str = "/sys/devices/system/cpu/cpu0/cache";
    let read = |index: usize, file: &str| {
        std::fs::read_to_string(format!("{CACHE_DIR}/index{index}/{file}"))
    };
    let mut texts = Vec::new();
    for index in 0.. {
        let (Ok(level), Ok(cache_type), Ok(size)) =
            (read(index, "level"), read(index, "type"), read(index, "size"))
        else {
            break;
        };
        texts.push((level, cache_type, size));
    }
    let caches: Vec<SysfsCache<'_>> = texts
        .iter()
        .map(|(level, cache_type, size)| SysfsCache { level, cache_type, size })
        .collect();
    let size = l2_from_sysfs(&caches);
    // A system that lists a second-level cache gives its size; a virtual machine may list no cache at all (the
    // Linux of Docker on macOS has no `cache` folders), and then the size is unknown, as for the original.
    if caches.iter().any(|c| c.level.trim() == "2") {
        assert!(size > 0, "sysfs lists a second-level cache and its size reads as 0");
    }
    Some(size)
}

/// `sysctl -n hw.l2cachesize`, the name of `{CTL_HW, HW_L2CACHESIZE}`; nothing under Miri, which runs no other
/// process on macOS, so that the interpreter still checks the identification words below.
#[cfg(target_os = "macos")]
fn system_l2_cache_size() -> Option<usize> {
    use teseladb_infer_math::platform::cache::l2_from_sysctl;
    if cfg!(miri) {
        return None;
    }
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.l2cachesize"])
        .output()
        .expect("sysctl of the system");
    Some(l2_from_sysctl(&String::from_utf8_lossy(&out.stdout)))
}

#[test]
fn the_system_reports_its_second_level_cache() {
    // macOS always reports it.
    if let Some(size) = system_l2_cache_size() {
        assert!(!cfg!(target_os = "macos") || size > 0, "the system reports no second-level cache");
    }
    // On x86 the identification words give one too, as glibc's sysconf does; elsewhere they give none.
    let identified = l2_cache_size();
    assert!(cfg!(any(target_arch = "x86", target_arch = "x86_64")) || identified == 0);
}
