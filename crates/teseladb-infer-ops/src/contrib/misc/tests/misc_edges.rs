//! The edges of the small operators of the original's own domain (026 T374): Unique's NaN and signed zeros, CDist's,
//! Inverse's and ExpandDims' refusals, Inverse of singular and empty matrices, and AttnLSTM's attribute refusals.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

fn contrib(op: &'static str) -> OpTester {
    OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB)
}

fn refusal(mut t: OpTester) -> String {
    t.outputs().expect_err("a refusal")
}

/// A NaN equals no value, not even another NaN; -0 is 0.
#[test]
fn unique_keeps_each_nan_and_takes_minus_zero_as_zero() {
    let mut t = contrib("Unique");
    t.add_input::<f32>(&[6], &[1.0, f32::NAN, 0.0, -0.0, f32::NAN, 1.0]);
    t.add_output::<f32>(&[4], &[0.0; 4]);
    t.add_output::<i64>(&[6], &[0; 6]);
    t.add_output::<i64>(&[4], &[0; 4]);
    let out = t.outputs().expect("Unique runs");
    let uniques = out[0].as_slice::<f32>().unwrap();
    assert_eq!(uniques.len(), 4);
    assert!(uniques[1].is_nan() && uniques[3].is_nan());
    assert_eq!((uniques[0], uniques[2]), (1.0, 0.0));
    assert_eq!(out[1].as_slice::<i64>().unwrap(), [0, 1, 2, 2, 3, 0]);
    assert_eq!(out[2].as_slice::<i64>().unwrap(), [2, 1, 2, 1]);
}

#[test]
fn unique_refuses_an_input_of_two_dimensions() {
    let mut t = contrib("Unique");
    t.add_input::<f32>(&[1, 2], &[1.0, 2.0]);
    t.add_output::<f32>(&[2], &[0.0; 2]);
    t.add_output::<i64>(&[1, 2], &[0; 2]);
    t.add_output::<i64>(&[2], &[0; 2]);
    assert!(refusal(t).contains("Input tensor to Unique op should be 1D"));
}

#[test]
fn cdist_refuses_operands_that_are_not_matrices_of_one_width() {
    for (a, b) in [(&[3][..], &[2, 3][..]), (&[2, 0], &[2, 0]), (&[2, 3], &[3]), (&[2, 3], &[2, 4])]
    {
        let mut t = contrib("CDist");
        t.add_input::<f32>(a, &vec![1.0; a.iter().product()]);
        t.add_input::<f32>(b, &vec![1.0; b.iter().product()]);
        t.add_output::<f32>(&[1], &[0.0]);
        assert!(!refusal(t).is_empty(), "{a:?} {b:?}");
    }
}

#[test]
fn inverse_of_singular_and_empty_matrices() {
    // A singular matrix divides by its zero pivot: infinities or NaN, not a refusal.
    let mut t = contrib("Inverse");
    t.add_input::<f32>(&[2, 2], &[1.0, 2.0, 2.0, 4.0]);
    t.add_output::<f32>(&[2, 2], &[0.0; 4]);
    let out = t.outputs().expect("singular");
    assert!(out[0].as_slice::<f32>().unwrap().iter().any(|v| !v.is_finite()));
    let mut t = contrib("Inverse");
    t.add_input::<f32>(&[3, 0, 0], &[]);
    t.add_output::<f32>(&[3, 0, 0], &[]);
    t.run();
}

#[test]
fn inverse_refuses_a_vector_and_a_matrix_that_is_not_square() {
    for (dims, text) in [(&[3][..], "Input tensor rank must be >= 2"), (&[2, 3], "not square")] {
        let mut t = contrib("Inverse");
        t.add_input::<f32>(dims, &vec![1.0; dims.iter().product()]);
        t.add_output::<f32>(dims, &vec![0.0; dims.iter().product()]);
        let err = refusal(t);
        assert!(err.contains(text), "{dims:?}: {err}");
    }
}

#[test]
fn expand_dims_refuses_an_absent_axis_or_input_and_an_axis_that_is_not_a_scalar() {
    let mut t = contrib("ExpandDims");
    t.add_input::<f32>(&[2], &[1.0, 2.0]);
    t.add_optional_input_edge::<i32>();
    t.add_output::<f32>(&[1, 2], &[0.0; 2]);
    assert!(refusal(t).contains("input count mismatch"));
    let mut t = contrib("ExpandDims");
    t.add_optional_input_edge::<f32>();
    t.add_input::<i32>(&[], &[0]);
    t.add_output::<f32>(&[1], &[0.0]);
    assert!(refusal(t).contains("input count mismatch"));
    let mut t = contrib("ExpandDims");
    t.add_input::<f32>(&[2], &[1.0, 2.0]);
    t.add_input::<i32>(&[2], &[0, 1]);
    t.add_output::<f32>(&[1, 2], &[0.0; 2]);
    assert!(refusal(t).contains("An axis tensor must be a scalar tensor."));
}

#[test]
fn attn_lstm_refuses_no_cells_and_a_clip_of_zero() {
    for (hidden, clip, text) in [
        (0i64, 1.0f32, "hidden_size must be greater than 0"),
        (2, 0.0, "clip must be greater than 0"),
    ] {
        let mut t = contrib("AttnLSTM");
        t.add_attribute_string("direction", "forward");
        t.add_attribute_int("hidden_size", hidden);
        t.add_attribute_float("clip", clip);
        t.add_input::<f32>(&[1, 1, 1], &[0.5]);
        t.add_output::<f32>(&[1], &[0.0]);
        let err = refusal(t);
        assert!(err.contains(text), "{text}: {err}");
    }
}
