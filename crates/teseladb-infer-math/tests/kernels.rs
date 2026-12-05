//! The math kernels the CPU of a run has, and those a gate expects (026 T222, FR-009, FR-081).
//!
//! With `TESELADB_EXPECT_MATH_KERNELS` (names separated by commas, the fastest last), each named kernel of the
//! floating-point products has to be available and the last one has to be the one chosen at start, so that a gate
//! cannot pass without running them: `scripts/test-x86_64.sh` asks for SSE2, AVX and FMA3, and `scripts/test-linux.sh`
//! for NEON on aarch64. The variable is read here, outside the crate's sources, which read no environment.

use teseladb_infer_math::platform::FloatKernel;

const EXPECTED: &str = "TESELADB_EXPECT_MATH_KERNELS";

#[test]
fn the_kernel_chosen_at_start_is_available_and_the_one_the_gate_expects() {
    let available: Vec<&str> =
        FloatKernel::available().into_iter().map(FloatKernel::name).collect();
    assert_eq!(available.first(), Some(&"scalar"));
    assert_eq!(available.last(), Some(&FloatKernel::detect().name()));
    let Ok(expected) = std::env::var(EXPECTED) else {
        return;
    };
    let names: Vec<&str> = expected.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
    for name in &names {
        assert!(available.contains(name), "no {name} kernel on this CPU, only {available:?}");
    }
    if let Some(fastest) = names.last() {
        assert_eq!(FloatKernel::detect().name(), *fastest, "the kernel chosen at start");
    }
}
