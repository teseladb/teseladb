//! The detection of the CPU's instructions and the choice of the floating-point product kernels (026 T222, FR-009,
//! FR-081).

use super::{CpuFeatures, FloatKernel};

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
