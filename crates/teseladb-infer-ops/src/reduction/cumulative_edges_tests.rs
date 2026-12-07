//! CumSum and CumProd on the inputs the kernels refuse or leave empty (026 T374): axes that are not one value, a
//! scalar input, an absent axis, and an empty input whose axis is not read.

use crate::tests::support::OpTester;

fn node(
    op: &'static str,
    opset: i64,
    x_dims: &[usize],
    axis: Option<(&[usize], &[i64])>,
) -> OpTester {
    let mut t = OpTester::with_opset(op, opset);
    let count = x_dims.iter().product();
    t.add_input::<f32>(x_dims, &vec![1.0; count]);
    match axis {
        Some((dims, values)) => t.add_input::<i64>(dims, values),
        None => t.add_optional_input_edge::<i64>(),
    };
    t.add_output::<f32>(x_dims, &vec![0.0; count]);
    t
}

fn refusal(mut t: OpTester) -> String {
    t.outputs().expect_err("a refusal")
}

#[test]
fn axes_that_are_not_one_value_are_refused() {
    for (dims, values) in [(&[1, 1][..], &[0][..]), (&[2], &[0, 0])] {
        let err = refusal(node("CumProd", 26, &[3], Some((dims, values))));
        assert!(
            err.contains(
                "Axis tensor must be a scalar (0-D) or 1-D tensor with exactly one element"
            ),
            "{err}"
        );
    }
    let err = refusal(node("CumSum", 14, &[3], Some((&[1, 1], &[0]))));
    assert!(err.contains("Axis tensor should be 0D or 1D"), "{err}");
}

#[test]
fn a_scalar_input_and_an_absent_axis_are_refused() {
    let err = refusal(node("CumSum", 14, &[], Some((&[], &[0]))));
    assert!(err.contains("Cannot apply CumSum operator on a scalar"), "{err}");
    let err = refusal(node("CumSum", 14, &[3], None));
    assert!(err.contains("Axis tensor must be provided to the CumSum op"), "{err}");
}

/// ReduceLogSumExp of rows with infinities and NaN: the largest infinity or the NaN, as the sum of the exponentials.
#[test]
fn log_sum_exp_of_infinities_and_nan() {
    let rows = [
        [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY],
        [1.0, f32::INFINITY, 2.0],
        [f32::NAN, 1.0, 2.0],
        [3.0, 1.0, 2.0],
    ];
    let x: Vec<f32> = rows.iter().flatten().copied().collect();
    let mut t = OpTester::with_opset("ReduceLogSumExp", 18);
    t.add_attribute_int("keepdims", 0);
    t.add_input::<f32>(&[4, 3], &x);
    t.add_input::<i64>(&[1], &[1]);
    t.add_output::<f32>(&[4], &[0.0; 4]);
    let out = t.outputs().expect("ReduceLogSumExp runs");
    let y = out[0].as_slice::<f32>().unwrap();
    assert_eq!(y[0], f32::NEG_INFINITY);
    assert_eq!(y[1], f32::INFINITY);
    assert!(y[2].is_nan());
    let want = (3.0f32.exp() + 1.0f32.exp() + 2.0f32.exp()).ln();
    assert!((y[3] - want).abs() <= 1e-5, "{}", y[3]);
}

#[test]
fn an_empty_input_does_not_read_its_axis() {
    let out = node("CumSum", 14, &[0, 2], Some((&[2], &[0, 1]))).outputs().expect("empty");
    assert!(out[0].as_slice::<f32>().unwrap().is_empty());
}
