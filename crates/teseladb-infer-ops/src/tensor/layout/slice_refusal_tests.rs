//! The refusals of Slice (026 T249, T374): the attributes of opset 1 (missing, of unequal lengths, axes of another
//! length or out of the rank), the inputs of opset 10 (bounds not vectors or of unequal shapes, axes and steps of
//! another shape, a step of zero), and a plan that reads outside its axis.

use super::slice::{Plan, check_indices};
use crate::tests::support::OpTester;

/// A Slice of opset 9 (the kernel of opsets 1 to 9) of a `(2, 3)` input with `attrs`.
fn slice1(attrs: &[(&str, &[i64])]) -> OpTester {
    let mut t = OpTester::with_opset("Slice", 9);
    for (name, values) in attrs {
        t.add_attribute_ints(name, values);
    }
    t.add_input::<f32>(&[2, 3], &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

fn refused_at_creation(t: &OpTester, message: &str) {
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains(message), "{refusal}");
}

#[test]
fn opset_1_refuses_missing_bounds_and_axes_that_do_not_match() {
    let missing = "Missing or invalid starts and ends attribute";
    refused_at_creation(&slice1(&[("ends", &[1])]), missing);
    refused_at_creation(&slice1(&[("starts", &[0])]), missing);
    refused_at_creation(&slice1(&[("starts", &[0]), ("ends", &[1, 2])]), missing);
    refused_at_creation(
        &slice1(&[("starts", &[0]), ("ends", &[1]), ("axes", &[0, 1])]),
        "axes attribute (if present) should have the same size as starts/ends",
    );
    slice1(&[("starts", &[0]), ("ends", &[1]), ("axes", &[2])])
        .run_expect_failure("axis 2 is not in valid range [-2,1]");
    slice1(&[("starts", &[0]), ("ends", &[1]), ("axes", &[-3])])
        .run_expect_failure("axis -3 is not in valid range [-2,1]");
}

/// A Slice of opset 13 of a `(2, 3)` input with the bounds, axes and steps of `(dims, values)`.
fn slice13(
    starts: (&[usize], &[i64]),
    ends: (&[usize], &[i64]),
    axes: Option<(&[usize], &[i64])>,
    steps: Option<(&[usize], &[i64])>,
) -> OpTester {
    let mut t = OpTester::with_opset("Slice", 13);
    t.add_input::<f32>(&[2, 3], &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    t.add_input::<i64>(starts.0, starts.1);
    t.add_input::<i64>(ends.0, ends.1);
    match axes {
        Some((dims, values)) => t.add_input::<i64>(dims, values),
        None => t.add_optional_input_edge::<i64>(),
    };
    if let Some((dims, values)) = steps {
        t.add_input::<i64>(dims, values);
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

#[test]
fn opset_13_refuses_bounds_of_other_shapes_and_a_step_of_zero() {
    let one: (&[usize], &[i64]) = (&[1], &[0]);
    let two: (&[usize], &[i64]) = (&[2], &[0, 0]);
    let matrix: (&[usize], &[i64]) = (&[1, 1], &[0]);
    slice13(matrix, one, None, None).run_expect_failure("Starts must be a 1-D array");
    slice13(one, matrix, None, None).run_expect_failure("Ends must be a 1-D array");
    slice13(one, two, None, None).run_expect_failure("Starts and ends shape mismatch");
    slice13(one, one, Some(two), None).run_expect_failure("Starts and axes shape mismatch");
    slice13(one, one, Some(one), Some(two)).run_expect_failure("Starts and steps shape mismatch");
    slice13(one, (&[1], &[2]), Some(one), Some(one)).run_expect_failure("'step' value cannot be 0");
}

#[test]
fn a_plan_that_reads_outside_its_axis_is_refused() {
    let dims = [2, 3];
    let reads_past = Plan { starts: vec![0, 1], steps: vec![1, 1], out: vec![2, 3] };
    let refusal = format!("{:?}", check_indices(&dims, &reads_past).unwrap_err());
    assert!(refusal.contains("index 3 of axis 1 is outside its dimension 3"), "{refusal}");
    let starts_before = Plan { starts: vec![-1, 0], steps: vec![1, 1], out: vec![1, 3] };
    assert!(check_indices(&dims, &starts_before).is_err());
    let empty = Plan { starts: vec![5, 0], steps: vec![1, 1], out: vec![0, 3] };
    assert!(check_indices(&dims, &empty).is_ok());
}
