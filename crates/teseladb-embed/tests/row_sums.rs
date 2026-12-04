//! The kernels of the static model's row sums that the CPU of a run has, and those a gate expects (026 T074, FR-027).
//!
//! With `TESELADB_EXPECT_ROW_SUMS` (names separated by commas, the fastest last), each named kernel has to be available
//! and the last one has to be the one chosen at start, so that a gate cannot pass without running them:
//! `scripts/test-x86_64.sh` asks for SSE2 and AVX2. The variable is read here, outside the crate's sources, which
//! read no environment.

use teseladb_embed::static_model::kernels::RowSums;

const EXPECTED: &str = "TESELADB_EXPECT_ROW_SUMS";

#[test]
fn the_kernel_chosen_at_start_is_available_and_the_one_the_gate_expects() {
    let available: Vec<&str> = RowSums::available().into_iter().map(RowSums::name).collect();
    assert_eq!(available.first(), Some(&"scalar"));
    assert_eq!(available.last(), Some(&RowSums::detect().name()));
    expected_kernels_run(&available);
}

/// The kernels of `TESELADB_EXPECT_ROW_SUMS` are among those available and the last is the one chosen at start.
fn expected_kernels_run(available: &[&str]) {
    let Ok(expected) = std::env::var(EXPECTED) else {
        return;
    };
    let names: Vec<&str> = expected.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
    for name in &names {
        assert!(available.contains(name), "no {name} kernel on this CPU, only {available:?}");
    }
    if let Some(fastest) = names.last() {
        assert_eq!(RowSums::detect().name(), *fastest, "the kernel chosen at start");
    }
}
