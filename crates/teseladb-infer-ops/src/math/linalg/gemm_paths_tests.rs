//! The paths of Gemm (026 T250, T374) against a plain product: the shapes the helper takes and refuses (a vector A, a
//! B of another rank, a K that does not match, every broadcast of C), double weights the kernel does not pack, B
//! packed as a weight with A transposed and without C, and products with no rows or no K.

use teseladb_infer::tensor::TensorShape;

use super::gemm::GemmHelper;
use crate::tests::support::{OpTester, uniform};

fn shape(dims: &[usize]) -> TensorShape {
    TensorShape::new(dims).unwrap()
}

fn helper(
    a: &[usize],
    trans_a: bool,
    b: &[usize],
    c: &[usize],
) -> Result<(usize, usize, usize), String> {
    GemmHelper::new(&shape(a), trans_a, &shape(b), false, &shape(c))
        .map(|h| (h.m, h.n, h.k))
        .map_err(|e| e.to_string())
}

#[test]
fn the_helper_takes_vectors_and_every_broadcast_of_c_and_refuses_the_rest() {
    assert_eq!(helper(&[4], false, &[4, 5], &[5]), Ok((1, 5, 4)));
    assert_eq!(helper(&[3], true, &[1, 5], &[1]), Ok((3, 5, 1)));
    for c in [&[][..], &[1], &[5], &[3, 1], &[3, 5], &[1, 5], &[1, 1]] {
        assert_eq!(helper(&[3, 4], false, &[4, 5], c), Ok((3, 5, 4)), "C {c:?}");
    }
    for c in [&[1, 3, 5][..], &[4], &[3, 2], &[2, 5], &[2, 1]] {
        let refused = helper(&[3, 4], false, &[4, 5], c).unwrap_err();
        assert!(refused.contains("Invalid bias shape for broadcast"), "C {c:?}: {refused}");
    }
    for (a, b) in [(&[2, 3, 4][..], &[4, 5][..]), (&[3, 4], &[20]), (&[3, 4], &[1, 4, 5])] {
        let refused = helper(a, false, b, &[]).unwrap_err();
        assert!(refused.contains("are not matrices"), "{a:?} {b:?}: {refused}");
    }
    let refused = helper(&[3, 4], false, &[3, 5], &[]).unwrap_err();
    assert!(refused.contains("Dimension mismatch"), "{refused}");
}

/// `alpha · op(A) · B + beta · C` of `(m, k)` by `(k, n)` with C of `n`, A read transposed when `trans_a`.
fn product(
    a: &[f64],
    b: &[f64],
    c: Option<&[f64]>,
    (m, n, k): (usize, usize, usize),
    trans_a: bool,
) -> Vec<f64> {
    let mut y = vec![0.0f64; m * n];
    for i in 0..m {
        for j in 0..n {
            let sum: f64 = (0..k)
                .map(|p| {
                    let x = if trans_a { a[p * m + i] } else { a[i * k + p] };
                    x * b[p * n + j]
                })
                .sum();
            y[i * n + j] = 0.5 * sum + c.map_or(0.0, |c| 2.0 * c[j]);
        }
    }
    y
}

fn assert_close(got: &[f64], want: &[f64], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!((g - w).abs() <= 1e-5 * w.abs().max(1.0), "{what} element {i}: {g} vs {w}");
    }
}

#[test]
fn double_weights_stay_unpacked_and_give_the_product() {
    let (m, n, k) = (3, 5, 4);
    let a: Vec<f64> = uniform(1, m * k, -2.0, 2.0).into_iter().map(f64::from).collect();
    let b: Vec<f64> = uniform(2, k * n, -2.0, 2.0).into_iter().map(f64::from).collect();
    let c: Vec<f64> = uniform(3, n, -1.0, 1.0).into_iter().map(f64::from).collect();
    let mut t = OpTester::with_opset("Gemm", 13);
    t.add_attribute_float("alpha", 0.5);
    t.add_attribute_float("beta", 2.0);
    t.add_input::<f64>(&[m, k], &a);
    // B and C as weights of double: the kernel packs neither.
    t.add_input_initializer::<f64>(&[k, n], &b, true);
    t.add_input_initializer::<f64>(&[n], &c, true);
    t.add_output::<f64>(&[m, n], &[0.0; 15]);
    let got = t.outputs().unwrap()[0].as_slice::<f64>().unwrap().to_vec();
    assert_close(&got, &product(&a, &b, Some(&c), (m, n, k), false), "Gemm of double");
}

/// Gemm of float with B a weight, so packed, A transposed when `trans_a`, with C when `with_c`.
fn packed(trans_a: bool, with_c: bool, (m, n, k): (usize, usize, usize)) -> Vec<f64> {
    let a = uniform(4, m * k, -2.0, 2.0);
    let b = uniform(5, k * n, -2.0, 2.0);
    let c = uniform(6, n, -1.0, 1.0);
    let mut t = OpTester::with_opset("Gemm", 13);
    t.add_attribute_int("transA", i64::from(trans_a));
    t.add_attribute_float("alpha", 0.5);
    t.add_attribute_float("beta", 2.0);
    let a_dims = if trans_a { [k, m] } else { [m, k] };
    t.add_input::<f32>(&a_dims, &a);
    t.add_input_initializer::<f32>(&[k, n], &b, true);
    if with_c {
        t.add_input::<f32>(&[n], &c);
    }
    t.add_output::<f32>(&[m, n], &vec![0.0; m * n]);
    let got: Vec<f64> =
        t.outputs().unwrap()[0].as_slice::<f32>().unwrap().iter().copied().map(f64::from).collect();
    let wide = |v: &[f32]| v.iter().copied().map(f64::from).collect::<Vec<_>>();
    let want = product(&wide(&a), &wide(&b), with_c.then_some(&wide(&c)[..]), (m, n, k), trans_a);
    assert_close(&got, &want, &format!("packed trans_a={trans_a} with_c={with_c}"));
    got
}

#[test]
fn a_packed_b_with_a_transposed_or_without_c_is_the_product() {
    for trans_a in [false, true] {
        for with_c in [false, true] {
            packed(trans_a, with_c, (3, 5, 4));
        }
    }
    // No rows, and no K: an empty output, and C broadcast (or zeros without it).
    assert!(packed(false, true, (0, 5, 4)).is_empty());
    assert_eq!(packed(false, false, (2, 3, 0)), vec![0.0; 6]);
}
