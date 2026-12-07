//! The auxiliary operations of Einsum (026 T250, T374): the refusals of their contracts (a permutation of another
//! rank, matrices of another batch or inner size or that do not hold their elements, a diagonal of one axis, of two
//! unequal axes or of a rank below two), the diagonal along every pair of axes in either order against its definition,
//! and the sums of the integer types, through the operator.

use teseladb_infer_math::parallel::CallingThread;
use teseladb_infer_math::platform::FloatKernel;

use super::einsum_auxiliary_ops::{diagonal, is_transpose_required, mat_mul, transpose};
use crate::tests::support::OpTester;

fn message<T: std::fmt::Debug>(r: Result<T, teseladb_infer::exec::KernelError>) -> String {
    format!("{:?}", r.unwrap_err())
}

#[test]
fn refuses_what_breaks_the_contract_of_each_operation() {
    let rank = message(is_transpose_required(3, &[0, 1]));
    assert!(rank.contains("must match permutation size"), "{rank}");
    let rank = message(transpose(&[1.0f32; 6], &[2, 3], &[0]));
    assert!(rank.contains("Length of permutation must match"), "{rank}");
    let product = |left: [usize; 3], right: [usize; 3], len: usize| {
        let (a, b) = (vec![1.0f32; len], vec![1.0f32; 8]);
        message(mat_mul(&CallingThread, FloatKernel::scalar(), (&a, left), (&b, right)))
    };
    assert!(product([1, 2, 2], [2, 2, 2], 4).contains("Batch dimension should match"));
    assert!(product([1, 2, 3], [1, 2, 2], 6).contains("Incompatible matrix dimensions"));
    assert!(product([1, 2, 2], [1, 2, 2], 3).contains("Exception during MatMul"));
    assert!(product([1, 2, 2], [1, 2, 3], 4).contains("Exception during MatMul"));
    for (dims, d1, d2) in [(&[4][..], 0, 0), (&[2, 2][..], 1, 1), (&[2, 3][..], 0, 1)] {
        let refused = message(diagonal(&[0.0f32; 6], dims, d1, d2));
        assert!(refused.contains("Cannot parse the diagonal elements"), "{refused}");
    }
}

/// The diagonal of `dims` along `d1` and `d2` by its definition: the element where both indices are equal, in the
/// lesser axis, the greater one dropped.
fn diagonal_by_definition(
    input: &[i32],
    dims: &[usize],
    d1: usize,
    d2: usize,
) -> (Vec<i32>, Vec<usize>) {
    let (lo, hi) = (d1.min(d2), d1.max(d2));
    let out_dims: Vec<usize> = (0..dims.len()).filter(|&d| d != hi).map(|d| dims[d]).collect();
    let strides: Vec<usize> = (0..dims.len()).map(|d| dims[d + 1..].iter().product()).collect();
    let total: usize = out_dims.iter().product();
    let mut out = Vec::with_capacity(total);
    for flat in 0..total {
        let mut rest = flat;
        let mut index = vec![0usize; out_dims.len()];
        for d in (0..out_dims.len()).rev() {
            index[d] = rest % out_dims[d];
            rest /= out_dims[d];
        }
        let mut full: Vec<usize> = index.clone();
        full.insert(hi, index[lo]);
        out.push(input[full.iter().zip(&strides).map(|(i, s)| i * s).sum::<usize>()]);
    }
    (out, out_dims)
}

#[test]
fn the_diagonal_along_any_pair_of_axes_is_its_definition() {
    let dims = [3, 2, 3, 3];
    let input: Vec<i32> = (0..54).collect();
    for d1 in 0..4 {
        for d2 in 0..4 {
            if d1 == d2 || dims[d1] != dims[d2] {
                continue;
            }
            let got = diagonal(&input, &dims, d1, d2).unwrap();
            let (want, want_dims) = diagonal_by_definition(&input, &dims, d1, d2);
            let mut got_dims = got.dims.clone();
            // The diagonal keeps the greater axis as one where the original's reshape leaves it.
            got_dims.retain(|&d| d != 1);
            let mut kept = want_dims.clone();
            kept.retain(|&d| d != 1);
            assert_eq!(got_dims, kept, "axes {d1} and {d2}");
            assert_eq!(got.data.as_ref(), want.as_slice(), "axes {d1} and {d2}");
        }
    }
}

#[test]
fn integers_sum_along_their_axes_wrapping() {
    for (equation, out_dims, want) in
        [("ij->i", vec![2], vec![3, i32::MIN + 9]), ("ij->", vec![], vec![i32::MIN + 12])]
    {
        let mut t = OpTester::with_opset("Einsum", 12);
        t.add_attribute_string("equation", equation);
        t.add_input::<i32>(&[2, 3], &[0, 1, 2, i32::MAX, 5, 5]);
        t.add_output::<i32>(&out_dims, &want);
        t.run();
    }
    let mut t = OpTester::with_opset("Einsum", 12);
    t.add_attribute_string("equation", "ij->j");
    t.add_input::<i64>(&[2, 2], &[i64::MAX, 1, 1, 2]);
    t.add_output::<i64>(&[2], &[i64::MIN, 3]);
    t.run();
}
