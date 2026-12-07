//! The detection of the CPU's instructions and the choice of the floating-point product kernels (026 T222, FR-009,
//! FR-081).

use super::{CpuFeatures, FloatKernel, cores};

#[test]
fn the_scalar_kernel_is_always_available_and_first() {
    let available = FloatKernel::available();
    assert_eq!(available.first(), Some(&FloatKernel::scalar()));
    assert_eq!(FloatKernel::scalar().name(), "scalar");
}

#[test]
fn the_kernel_chosen_at_start_is_the_last_available() {
    let available = FloatKernel::available();
    assert_eq!(available.last(), Some(&FloatKernel::detect()));
}

#[test]
fn every_available_kernel_is_forced_by_its_name() {
    for kernel in FloatKernel::available() {
        assert_eq!(FloatKernel::by_name(kernel.name()), Some(kernel), "{}", kernel.name());
    }
}

#[test]
fn an_unknown_name_forces_no_kernel() {
    assert_eq!(FloatKernel::by_name("vector-unit-of-the-future"), None);
    assert_eq!(FloatKernel::by_name(""), None);
}

#[test]
fn the_names_are_unique_and_known() {
    let names: Vec<&str> = FloatKernel::available().into_iter().map(FloatKernel::name).collect();
    for (i, name) in names.iter().enumerate() {
        assert!(FloatKernel::NAMES.contains(name), "{name}");
        assert!(!names[i + 1..].contains(name), "{name} twice");
    }
}

#[test]
fn a_kernel_the_cpu_lacks_is_not_forced() {
    let available: Vec<&str> =
        FloatKernel::available().into_iter().map(FloatKernel::name).collect();
    for name in FloatKernel::NAMES {
        assert_eq!(FloatKernel::by_name(name).is_some(), available.contains(&name), "{name}");
    }
}

#[cfg(target_arch = "aarch64")]
#[test]
fn neon_is_part_of_every_aarch64_cpu() {
    let features = CpuFeatures::detect();
    assert!(features.neon);
    assert_eq!(FloatKernel::by_name("neon").map(FloatKernel::name), Some("neon"));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn sse2_is_part_of_every_x86_64_cpu() {
    let features = CpuFeatures::detect();
    assert!(features.sse2);
    assert_eq!(FloatKernel::by_name("sse2").map(FloatKernel::name), Some("sse2"));
}

#[test]
fn the_kernels_follow_the_ladder_of_the_original() {
    // The original takes AVX only with the OS saving its registers, FMA3 only with AVX2 besides, and AVX-512F only
    // inside the FMA3 branch: a CPU model that announces a later step without the earlier one gets the earlier one.
    let f = CpuFeatures::detect();
    assert!(!f.fma3 || f.avx, "fma3 without avx");
    assert!(!f.avx512f || f.fma3, "avx512f without fma3");
    let available: Vec<&str> =
        FloatKernel::available().into_iter().map(FloatKernel::name).collect();
    assert_eq!(available.contains(&"avx"), f.avx);
    assert_eq!(available.contains(&"fma3"), f.fma3);
    assert_eq!(available.contains(&"avx512f"), f.avx512f);
}

#[test]
fn features_without_any_instruction_choose_the_scalar_kernel() {
    let none = CpuFeatures::default();
    assert_eq!(FloatKernel::available_with(none), vec![FloatKernel::scalar()]);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn a_cpu_with_avx512f_but_no_fma3_stops_at_the_step_it_reaches() {
    let partial =
        CpuFeatures { sse2: true, avx: true, fma3: false, avx512f: true, ..CpuFeatures::default() };
    let names: Vec<&str> =
        FloatKernel::available_with(partial).into_iter().map(FloatKernel::name).collect();
    let expected: &[&str] =
        if CpuFeatures::detect().avx { &["scalar", "sse2", "avx"] } else { &["scalar", "sse2"] };
    assert_eq!(names, expected);
}

#[test]
fn the_kernels_of_a_cpu_are_never_more_than_it_has() {
    // `available_with` is how a test asks for less than the CPU has; it never gives more.
    let all = CpuFeatures { neon: true, sse2: true, avx: true, fma3: true, avx512f: true };
    assert_eq!(FloatKernel::available_with(all), FloatKernel::available());
}

// ---------------------------------------------------------------------------------------------------------------------
// The cores with narrow loads (the original's `IsCoreArmv8NarrowLd` and `IsCurrentCoreArmv8NarrowLd`).

/// A MIDR from its fields, as the kernel builds the register of an ARMv8 core (architecture field 0xF).
fn midr(implementer: u32, variant: u32, part: u32, revision: u32) -> u32 {
    (implementer << 24) | (variant << 20) | (0xf << 16) | (part << 4) | revision
}

#[test]
fn the_narrow_load_cores_are_the_cortex_a53_and_a55_and_their_kryo_forms() {
    // Arm: Cortex-A53 (0xd03) and Cortex-A55 (0xd05), first variant or later.
    assert!(cores::is_narrow_load_midr(0x410f_d034));
    assert!(cores::is_narrow_load_midr(midr(0x41, 0, 0xd05, 0)));
    assert!(cores::is_narrow_load_midr(midr(0x41, 1, 0xd05, 0)));
    // Qualcomm's low-power Kryo cores built on them: 0x801 (A53), 0x803 (A55 r0), 0x805 (A55).
    for part in [0x801, 0x803, 0x805] {
        assert!(cores::is_narrow_load_midr(midr(0x51, 0xa, part, 4)), "{part:#x}");
    }
    // Wide cores: Cortex-A72, Cortex-A76, Neoverse N1, Qualcomm's Kryo "Gold", Apple's cores and an unknown one.
    for wide in [
        midr(0x41, 0, 0xd08, 3),
        midr(0x41, 4, 0xd0b, 1),
        0x413f_d0c1,
        midr(0x51, 0xa, 0x804, 14),
        midr(0x61, 0, 0x022, 1),
        midr(0, 0, 0, 0),
    ] {
        assert!(!cores::is_narrow_load_midr(wide), "{wide:#x}");
    }
    // The part number of a narrow core under another implementer is another core.
    assert!(!cores::is_narrow_load_midr(midr(0x48, 0, 0xd03, 0)));
}

#[test]
fn the_midr_of_a_core_is_read_from_its_sysfs_file() {
    assert_eq!(cores::midr_from_sysfs("0x00000000410fd034\n"), Some(0x410f_d034));
    assert_eq!(cores::midr_from_sysfs("0x413fd0c1"), Some(0x413f_d0c1));
    assert_eq!(cores::midr_from_sysfs(""), None);
    assert_eq!(cores::midr_from_sysfs("410fd034"), None);
    assert_eq!(cores::midr_from_sysfs("0xzz"), None);
}

#[test]
fn the_midr_of_each_core_is_read_from_the_cpuinfo_text() {
    let text = "processor\t: 0\nBogoMIPS\t: 38.40\nCPU implementer\t: 0x41\nCPU architecture: 8\n\
                CPU variant\t: 0x0\nCPU part\t: 0xd05\nCPU revision\t: 0\n\n\
                processor\t: 1\nCPU implementer\t: 0x41\nCPU architecture: 8\nCPU variant\t: 0x4\n\
                CPU part\t: 0xd0b\nCPU revision\t: 1\n\n\
                processor\t: 5\nCPU implementer\t: 0x51\nCPU variant\t: 0xa\nCPU part\t: 0x801\nCPU revision\t: 4\n\n\
                processor\t: 6\nCPU implementer\t: 0x41\n\n\
                Hardware\t: some board\n";
    let found = cores::midrs_from_cpuinfo(text);
    assert_eq!(
        found,
        vec![
            (0, midr(0x41, 0, 0xd05, 0)),
            (1, midr(0x41, 4, 0xd0b, 1)),
            (5, midr(0x51, 0xa, 0x801, 4))
        ]
    );
    let table = cores::CoreTable::from_midrs(&found);
    assert!(table.is_core_narrow_load(0));
    assert!(!table.is_core_narrow_load(1));
    assert!(table.is_core_narrow_load(5));
    // A core the text does not describe, or past the table, is not narrow, as in the original.
    assert!(!table.is_core_narrow_load(2));
    assert!(!table.is_core_narrow_load(64));
    assert!(!cores::CoreTable::from_midrs(&[]).is_core_narrow_load(0));
}

#[test]
fn the_current_core_answers_as_the_original_on_this_system() {
    let current = cores::current_core_midr();
    if cfg!(all(target_os = "linux", target_arch = "aarch64", not(miri))) {
        // Linux serves the core's own MIDR to the program.
        assert!(current.is_some());
    } else {
        // macOS and the other systems have no MIDR for a program, and the original leaves its table empty there.
        assert_eq!(current, None);
    }
    assert_eq!(
        cores::is_current_core_narrow_load(),
        current.is_some_and(cores::is_narrow_load_midr)
    );
}

/// On aarch64 Linux the MIDR the current core gives is one of those the kernel publishes for the cores, in sysfs and
/// in `/proc/cpuinfo`, the files the original's CPU library reads.
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[cfg(all(target_os = "linux", target_arch = "aarch64", not(miri)))]
mod linux_cores {
    use super::cores;

    #[test]
    fn the_current_core_midr_is_one_the_kernel_publishes() {
        let text = std::fs::read_to_string("/proc/cpuinfo").expect("cpuinfo");
        let published = cores::midrs_from_cpuinfo(&text);
        assert!(!published.is_empty(), "{text}");
        for &(core, midr) in &published {
            let path = format!("/sys/devices/system/cpu/cpu{core}/regs/identification/midr_el1");
            if let Ok(sysfs) = std::fs::read_to_string(&path) {
                assert_eq!(cores::midr_from_sysfs(&sysfs), Some(midr), "{path}");
            }
        }
        let current = cores::current_core_midr().expect("Linux serves MIDR_EL1");
        assert!(published.iter().any(|&(_, m)| m == current), "{current:#x} {published:x?}");
    }
}
