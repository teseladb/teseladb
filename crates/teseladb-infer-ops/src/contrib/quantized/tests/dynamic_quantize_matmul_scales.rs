//! The scales of MatMulIntegerToFloat and DynamicQuantizeMatMul on every layout the kernels take (026 T263, T374):
//! a scale of A by row, scales given the other way round (the original's `FixupScaleTensor`), and scales B's
//! parameters cannot carry, which scale the output after the product (`ScaleOutput`), each against the product
//! computed element by element; and the zero points the kernels refuse.

use teseladb_infer::tensor::Tensor;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, uniform};

const M: usize = 3;
const K: usize = 4;
const N: usize = 5;

fn a_values() -> Vec<u8> {
    (0..M * K).map(|i| (i * 37 % 251) as u8).collect()
}

fn b_values() -> Vec<u8> {
    (0..K * N).map(|i| (i * 53 % 241) as u8).collect()
}

/// The product `(M, N)` of A and B less their zero points, each element times `scale(m, n)`.
fn reference(a_zero: u8, b_zero: u8, scale: &dyn Fn(usize, usize) -> f32) -> Vec<f32> {
    let (a, b) = (a_values(), b_values());
    let mut y = vec![0.0f32; M * N];
    for m in 0..M {
        for n in 0..N {
            let sum: i32 = (0..K)
                .map(|k| {
                    (i32::from(a[m * K + k]) - i32::from(a_zero))
                        * (i32::from(b[k * N + n]) - i32::from(b_zero))
                })
                .sum();
            y[m * N + n] = sum as f32 * scale(m, n);
        }
    }
    y
}

/// MatMulIntegerToFloat with the scales `(dims, values)` given as its third and fourth inputs, and A's zero point.
fn to_float(
    a_scale: (&[usize], &[f32]),
    b_scale: (&[usize], &[f32]),
    a_zero: (&[usize], &[u8]),
) -> OpTester {
    let mut t = OpTester::with_domain("MatMulIntegerToFloat", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<u8>(&[M, K], &a_values());
    t.add_input::<u8>(&[K, N], &b_values());
    t.add_input::<f32>(a_scale.0, a_scale.1);
    t.add_input::<f32>(b_scale.0, b_scale.1);
    t.add_input::<u8>(a_zero.0, a_zero.1);
    t
}

fn assert_close(got: &[f32], want: &[f32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!((g - w).abs() <= 1e-4 * w.abs().max(1.0), "{what} element {i}: {g} vs {w}");
    }
}

fn output(mut t: OpTester, what: &str) -> Vec<f32> {
    t.add_output::<f32>(&[M, N], &[0.0; M * N]);
    let out: Vec<Tensor<'static>> = t.outputs().unwrap_or_else(|e| panic!("{what}: {e}"));
    out[0].as_slice::<f32>().unwrap().to_vec()
}

#[test]
fn scales_of_every_layout_scale_the_product_as_the_definition() {
    let rows = uniform(1, M, 0.01, 0.05);
    let columns = uniform(2, N, 0.01, 0.05);
    let scalar = [0.03f32];
    type Case<'a> = (&'a str, (&'a [usize], &'a [f32]), (&'a [usize], &'a [f32]));
    let cases: [Case<'_>; 5] = [
        ("A by row", (&[M, 1], &rows), (&[], &scalar)),
        ("B by column", (&[], &scalar), (&[N], &columns)),
        // Given the other way round: a vector or a row as A's scale, a column as B's.
        ("vector as A's", (&[N], &columns), (&[], &scalar)),
        ("row as A's", (&[1, N], &columns), (&[1], &scalar)),
        ("column as B's", (&[1], &scalar), (&[M, 1], &rows)),
    ];
    for (what, a_scale, b_scale) in cases {
        let scale = |m: usize, n: usize| {
            let pick = |(dims, values): (&[usize], &[f32])| match dims {
                [d] if *d == N => values[n],
                [1, d] if *d == N => values[n],
                [d, 1] if *d == M => values[m],
                _ => values[0],
            };
            pick(a_scale) * pick(b_scale)
        };
        let got = output(to_float(a_scale, b_scale, (&[], &[7])), what);
        assert_close(&got, &reference(7, 0, &scale), what);
    }
}

#[test]
fn refuses_zero_points_by_row_or_of_another_shape() {
    let scalar = [0.03f32];
    let mut t = to_float((&[], &scalar), (&[], &scalar), (&[M], &[1, 2, 3]));
    t.add_output::<f32>(&[M, N], &[0.0; M * N]);
    t.run_expect_failure("input a zero point must be a scalar or 1D tensor of size 1");

    let mut t = OpTester::with_domain("DynamicQuantizeMatMul", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<f32>(&[M, K], &uniform(3, M * K, -1.0, 1.0));
    t.add_input::<u8>(&[K, N], &b_values());
    t.add_input::<f32>(&[], &scalar);
    t.add_input::<u8>(&[K, 2], &[0; K * 2]);
    t.add_output::<f32>(&[M, N], &[0.0; M * N]);
    t.run_expect_failure("MatmulInteger : b zero point is not valid");
}

/// DynamicQuantizeMatMul of a fixed A with B's scale `(dims, values)`.
fn dynamic(scale: (&[usize], &[f32])) -> Vec<f32> {
    let mut t = OpTester::with_domain("DynamicQuantizeMatMul", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<f32>(&[M, K], &uniform(4, M * K, -1.0, 1.0));
    t.add_input::<u8>(&[K, N], &b_values());
    t.add_input::<f32>(scale.0, scale.1);
    output(t, "dynamic")
}

#[test]
fn a_scale_by_row_of_b_scales_the_output_after_the_product() {
    // B's parameters cannot carry a scale by row of the output: the kernel scales the output of a scale of one.
    let rows = uniform(5, M, 0.5, 2.0);
    let by_row = dynamic((&[M, 1], &rows));
    let unit = dynamic((&[], &[1.0]));
    let want: Vec<f32> = unit.iter().enumerate().map(|(i, y)| y * rows[i / N]).collect();
    assert_eq!(by_row, want);
}
