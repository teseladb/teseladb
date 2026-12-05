//! The math kernels the CPU of a run has, and those a gate expects (026 T222, FR-009, FR-081).
//!
//! With `TESELADB_EXPECT_MATH_KERNELS` (names separated by commas, the fastest last), each named kernel of the
//! floating-point products has to be available and the last one has to be the one chosen at start, so that a gate
//! cannot pass without running them: `scripts/test-x86_64.sh` asks for SSE2, AVX and FMA3, and `scripts/test-linux.sh`
//! for NEON on aarch64. The variable is read here, outside the crate's sources, which read no environment.

use teseladb_infer_math::conv::sym::ConvSym;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::QuantKernel;

const EXPECTED: &str = "TESELADB_EXPECT_MATH_KERNELS";
const EXPECTED_QUANT: &str = "TESELADB_EXPECT_QUANT_KERNELS";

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

/// The same for the kernels of the 8-bit products (026 T224) with `TESELADB_EXPECT_QUANT_KERNELS`: each named kernel
/// has to be available; the fastest of the CPU may be past them.
#[test]
fn the_quant_kernels_the_gate_expects_are_available() {
    let available: Vec<&str> =
        QuantKernel::available().into_iter().map(QuantKernel::name).collect();
    assert_eq!(available.first(), Some(&QuantKernel::scalar().name()));
    assert_eq!(available.last(), Some(&QuantKernel::detect().name()));
    let Ok(expected) = std::env::var(EXPECTED_QUANT) else {
        return;
    };
    for name in expected.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        assert!(available.contains(&name), "no {name} kernel on this CPU, only {available:?}");
    }
}

/// The levels the gate expects that have kernels of the symmetric convolution in the original (from AVX2 up on
/// x86_64, every level from NEON up on aarch64) give them, so that the tests of those kernels run on this CPU.
#[test]
fn the_expected_quant_levels_give_their_symmetric_convolution_kernels() {
    let Ok(expected) = std::env::var(EXPECTED_QUANT) else {
        return;
    };
    let with_kernels = ["neon", "dot", "i8mm", "avx2", "avxvnni", "avx512core", "avx512vnni"];
    for name in expected.split(',').map(str::trim).filter(|n| with_kernels.contains(n)) {
        let kernel = QuantKernel::by_name(name).expect("the level is available");
        assert!(
            ConvSym::new(kernel, false).is_some(),
            "no symmetric convolution kernels for {name}"
        );
    }
}
