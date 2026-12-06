//! The inputs of MatMulInteger as constants of the graph or as inputs of the run (026 T260). The original's
//! `MatMulIntegerBase` (`matmul_integer_base.h`) packs a constant `B` before the first run (`PrePack` with
//! `MlasGemmPackB`) and reads its zero point, scale and bias as constants only for the KleidiAI dynamic quantization,
//! a library the copy does not carry; the zero points are read at each run. Every combination gives the same values,
//! and `B` is packed exactly when it is a constant.

use crate::tests::support::OpTester;

const M: usize = 3;
const K: usize = 5;
const N: usize = 4;

fn a() -> Vec<u8> {
    (0..M * K).map(|i| ((i * 37 + 11) % 251) as u8).collect()
}

fn b() -> Vec<u8> {
    (0..K * N).map(|i| ((i * 53 + 5) % 241) as u8).collect()
}

const A_ZERO_POINT: u8 = 12;
const B_ZERO_POINT: u8 = 130;

/// The plain triple loop over `(a - zero point of A) · (b - zero point of B)`.
fn reference() -> Vec<i32> {
    let (a, b) = (a(), b());
    (0..M)
        .flat_map(|i| {
            let (a, b) = (&a, &b);
            (0..N).map(move |j| {
                (0..K)
                    .map(|k| {
                        (i32::from(a[i * K + k]) - i32::from(A_ZERO_POINT))
                            * (i32::from(b[k * N + j]) - i32::from(B_ZERO_POINT))
                    })
                    .sum()
            })
        })
        .collect()
}

/// Runs the node with `B` and the zero points constant or not; the weights packed before the run.
fn run(b_constant: bool, zero_points_constant: bool) -> usize {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[M, K], &a());
    test.add_input_initializer::<u8>(&[K, N], &b(), b_constant);
    test.add_input_initializer::<u8>(&[], &[A_ZERO_POINT], zero_points_constant);
    test.add_input_initializer::<u8>(&[], &[B_ZERO_POINT], zero_points_constant);
    test.add_output::<i32>(&[M, N], &reference());
    test.run();
    test.pre_packed_weights()
}

#[test]
fn constant_and_run_time_inputs_give_the_same_values_and_a_constant_b_is_packed() {
    for b_constant in [true, false] {
        for zero_points_constant in [true, false] {
            let packed = run(b_constant, zero_points_constant);
            assert_eq!(packed, usize::from(b_constant), "{b_constant} {zero_points_constant}");
        }
    }
}
