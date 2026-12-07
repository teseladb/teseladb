//! LayerNormalization with a scale and a bias that broadcast (026 T252, T374): the original's `GetBroadcastParam` cases
//! (a scale by batch, by the first axis or shared over it, a bias of another shape, a scale of lower rank) against the
//! normalization by its definition, the statistics of double, and the refusals of the shapes (no elements to
//! normalize, a rank above the input's, a scale or bias that does not broadcast).

use teseladb_infer::tensor::Tensor;

use crate::tests::support::{OpTester, uniform};

const X: [usize; 3] = [2, 3, 4];
const EPSILON: f64 = 1e-5;

/// The element of `values` of `dims` (right-aligned to `X`) that broadcasts to position `at` of `X`.
fn broadcast(values: &[f32], dims: &[usize], at: [usize; 3]) -> f64 {
    let lead = 3 - dims.len();
    let index = dims
        .iter()
        .enumerate()
        .fold(0, |acc, (axis, &d)| acc * d + if d == 1 { 0 } else { at[lead + axis] });
    f64::from(values[index])
}

/// The normalization over the last axis of `x` of `X`, by its definition.
fn reference(x: &[f32], scale: (&[usize], &[f32]), bias: Option<(&[usize], &[f32])>) -> Vec<f64> {
    let mut y = Vec::with_capacity(x.len());
    for (row, values) in x.chunks(X[2]).enumerate() {
        let n = X[2] as f64;
        let mean = values.iter().map(|&v| f64::from(v)).sum::<f64>() / n;
        let var = values.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / n;
        for (k, &v) in values.iter().enumerate() {
            let at = [row / X[1], row % X[1], k];
            let b = bias.map_or(0.0, |(dims, values)| broadcast(values, dims, at));
            y.push(
                (f64::from(v) - mean) / (var + EPSILON).sqrt() * broadcast(scale.1, scale.0, at)
                    + b,
            );
        }
    }
    y
}

fn tester(scale: (&[usize], &[f32]), bias: Option<(&[usize], &[f32])>) -> OpTester {
    let mut t = OpTester::with_opset("LayerNormalization", 17);
    t.add_attribute_int("axis", 2);
    t.add_input::<f32>(&X, &uniform(1, 24, -2.0, 2.0));
    t.add_input::<f32>(scale.0, scale.1);
    if let Some((dims, values)) = bias {
        t.add_input::<f32>(dims, values);
    }
    t
}

#[test]
fn scales_and_biases_that_broadcast_normalize_as_the_definition() {
    let x = uniform(1, 24, -2.0, 2.0);
    let full = uniform(2, 24, 0.5, 1.5);
    let by_batch = uniform(3, 8, 0.5, 1.5);
    let by_axis = uniform(4, 12, 0.5, 1.5);
    let small_bias = uniform(5, 4, -0.5, 0.5);
    type Operand<'a> = (&'a [usize], &'a [f32]);
    let cases: [(Operand<'_>, Option<Operand<'_>>); 6] = [
        ((&[2, 1, 4], &by_batch), None),
        ((&[1, 3, 4], &by_axis), None),
        ((&[2, 1, 4], &by_batch), Some((&[2, 1, 4], &by_batch))),
        ((&[2, 3, 4], &full), Some((&[1, 1, 4], &small_bias))),
        ((&[3, 4], &by_axis), None),
        ((&[1, 1, 4], &small_bias), Some((&[2, 3, 4], &full))),
    ];
    for (scale, bias) in cases {
        let mut t = tester(scale, bias);
        t.add_output::<f32>(&X, &[0.0; 24]);
        let out = t.outputs().unwrap_or_else(|e| panic!("{scale:?}: {e}"));
        let want = reference(&x, scale, bias);
        for (i, (&g, w)) in out[0].as_slice::<f32>().unwrap().iter().zip(&want).enumerate() {
            assert!(
                (f64::from(g) - w).abs() <= 1e-4,
                "scale {:?} element {i}: {g} vs {w}",
                scale.0
            );
        }
    }
}

#[test]
fn double_stores_its_statistics_in_double() {
    let x: Vec<f64> = uniform(6, 24, -2.0, 2.0).into_iter().map(f64::from).collect();
    let mut t = OpTester::with_opset("LayerNormalization", 16);
    t.add_attribute_int("axis", 2);
    t.add_input::<f64>(&X, &x);
    t.add_input::<f64>(&[4], &[1.0; 4]);
    t.add_output::<f64>(&X, &[0.0; 24]);
    t.add_output::<f64>(&[2, 3, 1], &[0.0; 6]);
    let out: Vec<Tensor<'static>> = t.outputs().unwrap();
    let means = out[1].as_slice::<f64>().unwrap();
    for (row, values) in x.chunks(4).enumerate() {
        let want = values.iter().sum::<f64>() / 4.0;
        assert!((means[row] - want).abs() <= 1e-12, "row {row}: {} vs {want}", means[row]);
    }
}

/// Doubles with a scale by batch, by the first axis and shared by every row normalize as the definition (026 T374).
#[test]
fn doubles_with_scales_that_broadcast_normalize_as_the_definition() {
    let x = uniform(1, 24, -2.0, 2.0);
    let by_batch = uniform(3, 8, 0.5, 1.5);
    let by_axis = uniform(4, 12, 0.5, 1.5);
    let shared = uniform(5, 4, 0.5, 1.5);
    for (dims, values) in
        [(&[2, 1, 4][..], &by_batch), (&[1, 3, 4], &by_axis), (&[1, 1, 4], &shared)]
    {
        let wide = |v: &[f32]| v.iter().map(|&e| f64::from(e)).collect::<Vec<f64>>();
        let mut t = OpTester::with_opset("LayerNormalization", 17);
        t.add_attribute_int("axis", 2);
        t.add_input::<f64>(&X, &wide(&x));
        t.add_input::<f64>(dims, &wide(values));
        t.add_output::<f64>(&X, &[0.0; 24]);
        let out = t.outputs().unwrap_or_else(|e| panic!("{dims:?}: {e}"));
        let want = reference(&x, (dims, values), None);
        for (i, (&g, w)) in out[0].as_slice::<f64>().unwrap().iter().zip(&want).enumerate() {
            assert!((g - w).abs() <= 1e-9, "scale {dims:?} element {i}: {g} vs {w}");
        }
    }
    // A scale shared by every row, without bias, in float.
    let mut t = tester((&[1, 1, 4], &shared), None);
    t.add_output::<f32>(&X, &[0.0; 24]);
    let out = t.outputs().unwrap();
    let want = reference(&x, (&[1, 1, 4], &shared), None);
    for (&g, w) in out[0].as_slice::<f32>().unwrap().iter().zip(&want) {
        assert!((f64::from(g) - w).abs() <= 1e-4, "{g} vs {w}");
    }
}

/// The kernel itself refuses a scale of a higher rank and a scale whose first dimension neither matches nor
/// broadcasts (026 T374).
#[test]
fn the_kernel_refuses_scales_that_do_not_normalize() {
    let wrong = [1.0f32; 36];
    for (dims, text) in [
        (&[1, 1, 1, 4][..], "Scale/Bias rank cannot exceed Input rank."),
        (&[3, 3, 4], "scale.shape={3,3,4}"),
    ] {
        let mut t = tester((dims, &wrong[..dims.iter().product()]), None);
        t.add_output::<f32>(&X, &[0.0; 24]);
        let err = t.outputs().expect_err("refused");
        assert!(err.contains(text), "{dims:?}: {err}");
    }
}

#[test]
fn refuses_shapes_that_do_not_normalize() {
    let mismatch = |scale: (&[usize], &[f32]), bias: Option<(&[usize], &[f32])>, text: &str| {
        let mut t = tester(scale, bias);
        t.add_output::<f32>(&X, &[0.0; 24]);
        t.run_expect_failure(text);
    };
    let wrong = [1.0f32; 16];
    mismatch((&[2, 2, 4], &wrong), None, "scale.shape={2,2,4} bias.shape={} and axis=2");
    mismatch((&[1, 1, 4], &wrong[..4]), Some((&[2, 2, 4], &wrong)), "bias.shape={2,2,4}");
    mismatch((&[1, 1, 1, 4], &wrong[..4]), None, "Scale/Bias rank cannot exceed Input rank.");
    let mut t = OpTester::with_opset("LayerNormalization", 17);
    t.add_attribute_int("axis", 2);
    t.add_input::<f32>(&[2, 3, 0], &[]);
    t.add_input::<f32>(&[0], &[]);
    t.add_output::<f32>(&[2, 3, 0], &[]);
    t.run_expect_failure("Size of X.shape[axis:] must be at least 1, got 0");
}
