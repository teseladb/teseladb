//! OneHot's negative indices of `int32` and `float`, and the refusals of the kernel (026 T374): a depth that is not a
//! scalar, values that are not a pair, scalar indices and an axis outside the output.

use crate::tests::support::OpTester;

fn fails_in_kernel(t: &mut OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "{e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

/// Indices `[-1, 0]` of depth 3: the last position and the first.
const WANT: [f32; 6] = [0.0, 0.0, 1.0, 1.0, 0.0, 0.0];

#[test]
fn negative_int32_indices_count_from_the_depth() {
    let mut t = OpTester::with_opset("OneHot", 11);
    t.add_input::<i32>(&[2], &[-1, 0]);
    t.add_input::<i32>(&[1], &[3]);
    t.add_input::<f32>(&[2], &[0.0, 1.0]);
    t.add_output::<f32>(&[2, 3], &WANT);
    t.run();
}

#[test]
fn negative_float_indices_count_from_the_depth() {
    let mut t = OpTester::with_opset("OneHot", 11);
    t.add_input::<f32>(&[2], &[-1.0, 0.0]);
    t.add_input::<f32>(&[], &[3.0]);
    t.add_input::<f32>(&[2], &[0.0, 1.0]);
    t.add_output::<f32>(&[2, 3], &WANT);
    t.run();
}

/// The node with indices of `index_dims`, a depth of `depth_dims` and values of `value_dims`, int64 throughout.
fn node(index_dims: &[usize], depth_dims: &[usize], value_dims: &[usize], axis: i64) -> OpTester {
    let mut t = OpTester::with_opset("OneHot", 11);
    t.add_attribute_int("axis", axis);
    t.add_input::<i64>(index_dims, &vec![0; index_dims.iter().product()]);
    t.add_input::<i64>(depth_dims, &vec![3; depth_dims.iter().product()]);
    t.add_input::<i64>(value_dims, &vec![1; value_dims.iter().product()]);
    t.add_output::<i64>(&[2, 3], &[0; 6]);
    t
}

#[test]
fn a_depth_that_is_not_a_scalar_is_refused() {
    fails_in_kernel(&mut node(&[2], &[2], &[2], -1), "Invalid argument for depth");
}

#[test]
fn values_that_are_not_a_pair_are_refused() {
    for values in [&[3][..], &[1, 2]] {
        fails_in_kernel(&mut node(&[2], &[], values, -1), "Invalid argument for values");
    }
}

#[test]
fn scalar_indices_are_refused() {
    fails_in_kernel(&mut node(&[], &[], &[2], -1), "indices tensor must have rank >= 1");
}

#[test]
fn an_axis_outside_the_output_is_refused() {
    for axis in [2, -3] {
        fails_in_kernel(&mut node(&[2], &[], &[2], axis), "is not in valid range [-2,1]");
    }
}
