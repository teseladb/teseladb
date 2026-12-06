//! The tests of the linear algebra operators (026 T249, FR-117, FR-128): the original's tests, translated one file each
//! with its name (`matmul_test.cc`, `gemm_test.cc`, `einsum_test.cc` and `det_op_test.cc`), and after them every kernel
//! of `import/runtime-ops.tsv` at the first and last opset of its range for each type, and the weights of MatMul and
//! Gemm with and without their reordering before the run.

use teseladb_infer::tensor::Element;

use crate::tests::support::{LATEST_OPSET, OpTester};

/// The first opset of the standard domain whose schemas the executor has: a range that starts before it runs from it.
const FIRST_SCHEMA_OPSET: i64 = 7;

/// The first and the last opset of a range.
fn opsets(since: i64, until: Option<i64>) -> [i64; 2] {
    [since.max(FIRST_SCHEMA_OPSET), until.unwrap_or(LATEST_OPSET)]
}

/// `[[1, 2], [3, 4]]` by `[[5, 6], [7, 8]]` with MatMul, B a weight when `b_weight`.
fn mat_mul_case<T: Element>(opset: i64, of: fn(i64) -> T, b_weight: bool, pre_pack: bool) -> usize {
    let mut test = OpTester::with_opset("MatMul", opset);
    test.set_pre_pack(pre_pack);
    test.add_input::<T>(&[2, 2], &[of(1), of(2), of(3), of(4)]);
    test.add_input_initializer::<T>(&[2, 2], &[of(5), of(6), of(7), of(8)], b_weight);
    test.add_output::<T>(&[2, 2], &[of(19), of(22), of(43), of(50)]).run();
    test.pre_packed_weights()
}

/// The same product with Gemm, `alpha` 1 and C `[1, 1]` broadcast over the rows.
fn gemm_case<T: Element>(opset: i64, of: fn(i64) -> T, b_weight: bool, pre_pack: bool) -> usize {
    let mut test = OpTester::with_opset("Gemm", opset);
    test.set_pre_pack(pre_pack);
    test.add_input::<T>(&[2, 2], &[of(1), of(2), of(3), of(4)]);
    test.add_input_initializer::<T>(&[2, 2], &[of(5), of(6), of(7), of(8)], b_weight);
    test.add_input::<T>(&[2], &[of(1), of(1)]);
    test.add_output::<T>(&[2, 2], &[of(20), of(23), of(44), of(51)]).run();
    test.pre_packed_weights()
}

fn einsum_case<T: Element>(opset: i64, of: fn(i64) -> T) {
    let mut test = OpTester::with_opset("Einsum", opset);
    test.add_attribute_string("equation", "ij,jk->ik");
    test.add_input::<T>(&[2, 2], &[of(1), of(2), of(3), of(4)]);
    test.add_input::<T>(&[2, 2], &[of(5), of(6), of(7), of(8)]);
    test.add_output::<T>(&[2, 2], &[of(19), of(22), of(43), of(50)]).run();
}

#[test]
fn every_kernel_of_the_family_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for (since, until) in [(1, Some(8)), (9, Some(12)), (13, None)] {
        for opset in opsets(since, until) {
            mat_mul_case::<f32>(opset, |v| v as f32, false, true);
            mat_mul_case::<f64>(opset, |v| v as f64, false, true);
            if since >= 9 {
                mat_mul_case::<i32>(opset, |v| v as i32, false, true);
                mat_mul_case::<u32>(opset, |v| v as u32, false, true);
                mat_mul_case::<i64>(opset, |v| v, false, true);
                mat_mul_case::<u64>(opset, |v| v as u64, false, true);
            }
        }
    }
    for (since, until) in [(7, Some(8)), (9, Some(10)), (11, Some(12)), (13, None)] {
        for opset in opsets(since, until) {
            gemm_case::<f32>(opset, |v| v as f32, false, true);
            gemm_case::<f64>(opset, |v| v as f64, false, true);
        }
    }
    for opset in opsets(12, None) {
        einsum_case::<f32>(opset, |v| v as f32);
        einsum_case::<f64>(opset, |v| v as f64);
        einsum_case::<i32>(opset, |v| v as i32);
        einsum_case::<i64>(opset, |v| v);
    }
    for (since, until) in [(11, Some(21)), (22, None)] {
        for opset in opsets(since, until) {
            let mut test = OpTester::with_opset("Det", opset);
            test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
            test.add_output::<f32>(&[], &[-2.0]).run();
        }
    }
}

#[test]
fn the_float_weight_of_mat_mul_and_gemm_gives_the_same_result_reordered_or_not() {
    for opset in [9, 13] {
        assert_eq!(mat_mul_case::<f32>(opset, |v| v as f32, true, true), 1);
        assert_eq!(mat_mul_case::<f32>(opset, |v| v as f32, true, false), 0);
        assert_eq!(mat_mul_case::<f32>(opset, |v| v as f32, false, true), 0);
        assert_eq!(gemm_case::<f32>(opset, |v| v as f32, true, true), 1);
        assert_eq!(gemm_case::<f32>(opset, |v| v as f32, true, false), 0);
        assert_eq!(gemm_case::<f32>(opset, |v| v as f32, false, true), 0);
    }
}

/// `bij,bjk->bik` of 4 batches of 64 × 128 by 128 × 32 (2 of 4 × 8 by 8 × 4 under Miri), as the original's pairwise
/// step computes it: the one pair of operands goes through one call of its matrix product, and every element is the
/// exact sum of its products.
#[test]
fn a_large_contraction_of_einsum_goes_through_one_matrix_product() {
    use teseladb_infer::exec::Sequential;
    use teseladb_infer::tensor::TensorShape;
    use teseladb_infer_math::platform::FloatKernel;

    use crate::tests::miri_sample::size;

    let (b, i, j, k) = (size(4, 2), size(64, 4), size(128, 8), size(32, 4));
    let left: Vec<i64> = (0..b * i * j).map(|v| (v % 13) as i64 - 6).collect();
    let right: Vec<i64> = (0..b * j * k).map(|v| (v % 7) as i64 - 3).collect();
    let left_shape = TensorShape::new(&[b, i, j]).expect("shape");
    let right_shape = TensorShape::new(&[b, j, k]).expect("shape");
    let before = super::einsum::mat_mul_calls();
    let (dims, y) = super::einsum::einsum::<i64>(
        b"bij,bjk->bik",
        &[(&left, &left_shape), (&right, &right_shape)],
        &Sequential,
        FloatKernel::detect(),
    )
    .expect("einsum");
    assert_eq!(super::einsum::mat_mul_calls() - before, 1);
    assert_eq!(dims, [b, i, k]);
    for bb in 0..b {
        for ii in 0..i {
            for kk in 0..k {
                let expected: i64 = (0..j)
                    .map(|jj| left[(bb * i + ii) * j + jj] * right[(bb * j + jj) * k + kk])
                    .sum();
                assert_eq!(y[(bb * i + ii) * k + kk], expected);
            }
        }
    }
}

mod det;
mod einsum;
mod gemm;
mod matmul;
