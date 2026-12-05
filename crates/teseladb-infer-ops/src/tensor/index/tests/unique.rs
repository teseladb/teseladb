// Origin: 6d14feeaa3a449764adf848def864a2b1c1b22510ddd610eab6d8e14fa961b80
//! The original's tests of `test/providers/cpu/tensor/unique_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): Axis0_Unsorted_String,
//! Flatten_Sorted_String.

use crate::tests::support::{OpTester, dims};

macro_rules! run_unique_test_f32 {
    ($x_dims:expr, $x:expr, $axis:expr, $sorted:expr, $y_dims:expr, $y:expr, $indices_dims:expr, $indices:expr, $inverse_indices_dims:expr, $inverse_indices:expr, $counts_dims:expr, $counts:expr) => {{
        let x_dims: &[i64] = $x_dims;
        let x: &[f32] = $x;
        let axis: Option<i64> = $axis;
        let sorted: bool = $sorted;
        let y_dims: &[i64] = $y_dims;
        let y: &[f32] = $y;
        let indices_dims: &[i64] = $indices_dims;
        let indices: &[i64] = $indices;
        let inverse_indices_dims: &[i64] = $inverse_indices_dims;
        let inverse_indices: &[i64] = $inverse_indices;
        let counts_dims: &[i64] = $counts_dims;
        let counts: &[i64] = $counts;
        let mut test = OpTester::with_opset("Unique", 11);
        if let Some(axis) = axis {
            test.add_attribute_int("axis", axis);
        }
        test.add_attribute_int("sorted", i64::from(sorted));
        test.add_input::<f32>(&dims(x_dims), x);
        test.add_output::<f32>(&dims(y_dims), y);
        test.add_output::<i64>(&dims(indices_dims), indices);
        test.add_output::<i64>(&dims(inverse_indices_dims), inverse_indices);
        test.add_output::<i64>(&dims(counts_dims), counts);
        test.run();
    }};
}

macro_rules! run_unique_test_f64 {
    ($x_dims:expr, $x:expr, $axis:expr, $sorted:expr, $y_dims:expr, $y:expr, $indices_dims:expr, $indices:expr, $inverse_indices_dims:expr, $inverse_indices:expr, $counts_dims:expr, $counts:expr) => {{
        let x_dims: &[i64] = $x_dims;
        let x: &[f64] = $x;
        let axis: Option<i64> = $axis;
        let sorted: bool = $sorted;
        let y_dims: &[i64] = $y_dims;
        let y: &[f64] = $y;
        let indices_dims: &[i64] = $indices_dims;
        let indices: &[i64] = $indices;
        let inverse_indices_dims: &[i64] = $inverse_indices_dims;
        let inverse_indices: &[i64] = $inverse_indices;
        let counts_dims: &[i64] = $counts_dims;
        let counts: &[i64] = $counts;
        let mut test = OpTester::with_opset("Unique", 11);
        if let Some(axis) = axis {
            test.add_attribute_int("axis", axis);
        }
        test.add_attribute_int("sorted", i64::from(sorted));
        test.add_input::<f64>(&dims(x_dims), x);
        test.add_output::<f64>(&dims(y_dims), y);
        test.add_output::<i64>(&dims(indices_dims), indices);
        test.add_output::<i64>(&dims(inverse_indices_dims), inverse_indices);
        test.add_output::<i64>(&dims(counts_dims), counts);
        test.run();
    }};
}

macro_rules! run_unique_test_i8 {
    ($x_dims:expr, $x:expr, $axis:expr, $sorted:expr, $y_dims:expr, $y:expr, $indices_dims:expr, $indices:expr, $inverse_indices_dims:expr, $inverse_indices:expr, $counts_dims:expr, $counts:expr) => {{
        let x_dims: &[i64] = $x_dims;
        let x: &[i8] = $x;
        let axis: Option<i64> = $axis;
        let sorted: bool = $sorted;
        let y_dims: &[i64] = $y_dims;
        let y: &[i8] = $y;
        let indices_dims: &[i64] = $indices_dims;
        let indices: &[i64] = $indices;
        let inverse_indices_dims: &[i64] = $inverse_indices_dims;
        let inverse_indices: &[i64] = $inverse_indices;
        let counts_dims: &[i64] = $counts_dims;
        let counts: &[i64] = $counts;
        let mut test = OpTester::with_opset("Unique", 11);
        if let Some(axis) = axis {
            test.add_attribute_int("axis", axis);
        }
        test.add_attribute_int("sorted", i64::from(sorted));
        test.add_input::<i8>(&dims(x_dims), x);
        test.add_output::<i8>(&dims(y_dims), y);
        test.add_output::<i64>(&dims(indices_dims), indices);
        test.add_output::<i64>(&dims(inverse_indices_dims), inverse_indices);
        test.add_output::<i64>(&dims(counts_dims), counts);
        test.run();
    }};
}

macro_rules! run_unique_test_i64 {
    ($x_dims:expr, $x:expr, $axis:expr, $sorted:expr, $y_dims:expr, $y:expr, $indices_dims:expr, $indices:expr, $inverse_indices_dims:expr, $inverse_indices:expr, $counts_dims:expr, $counts:expr) => {{
        let x_dims: &[i64] = $x_dims;
        let x: &[i64] = $x;
        let axis: Option<i64> = $axis;
        let sorted: bool = $sorted;
        let y_dims: &[i64] = $y_dims;
        let y: &[i64] = $y;
        let indices_dims: &[i64] = $indices_dims;
        let indices: &[i64] = $indices;
        let inverse_indices_dims: &[i64] = $inverse_indices_dims;
        let inverse_indices: &[i64] = $inverse_indices;
        let counts_dims: &[i64] = $counts_dims;
        let counts: &[i64] = $counts;
        let mut test = OpTester::with_opset("Unique", 11);
        if let Some(axis) = axis {
            test.add_attribute_int("axis", axis);
        }
        test.add_attribute_int("sorted", i64::from(sorted));
        test.add_input::<i64>(&dims(x_dims), x);
        test.add_output::<i64>(&dims(y_dims), y);
        test.add_output::<i64>(&dims(indices_dims), indices);
        test.add_output::<i64>(&dims(inverse_indices_dims), inverse_indices);
        test.add_output::<i64>(&dims(counts_dims), counts);
        test.run();
    }};
}

// Unique.Flatten_Unsorted
#[test]
fn flatten_unsorted() {
    let x_dims: Vec<i64> = vec![2, 3];
    let x: Vec<f32> = vec![1.0, 4.0, 1.0, 2.0, 2.0, 0.0];
    let axis: Option<i64> = None;
    let sorted: bool = false;
    let y_dims: Vec<i64> = vec![4];
    let y: Vec<f32> = vec![1.0, 4.0, 2.0, 0.0];
    let indices_dims: Vec<i64> = vec![4];
    let indices: Vec<i64> = vec![0, 1, 3, 5];
    let inverse_indices_dims: Vec<i64> = vec![6];
    let inverse_indices: Vec<i64> = vec![0, 1, 0, 2, 2, 3];
    let counts_dims: Vec<i64> = vec![4];
    let counts: Vec<i64> = vec![2, 1, 2, 1];
    run_unique_test_f32!(
        &x_dims,
        &x,
        axis,
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Flatten_Unsorted_Double
#[test]
fn flatten_unsorted_double() {
    let x_dims: Vec<i64> = vec![2, 2];
    let x: Vec<f64> = vec![(314.0 / 100.0), -1.3, (314.0 / 100.0), -1.3];
    let axis: Option<i64> = None;
    let sorted: bool = false;
    let y_dims: Vec<i64> = vec![2];
    let y: Vec<f64> = vec![(314.0 / 100.0), -1.3];
    let indices_dims: Vec<i64> = vec![2];
    let indices: Vec<i64> = vec![0, 1];
    let inverse_indices_dims: Vec<i64> = vec![4];
    let inverse_indices: Vec<i64> = vec![0, 1, 0, 1];
    let counts_dims: Vec<i64> = vec![2];
    let counts: Vec<i64> = vec![2, 2];
    run_unique_test_f64!(
        &x_dims,
        &x,
        axis,
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Flatten_Unsorted_MatchOnnxTest
#[test]
fn flatten_unsorted_match_onnx_test() {
    let x_dims: Vec<i64> = vec![6];
    let x: Vec<f32> = vec![2.0, 1.0, 1.0, 3.0, 4.0, 3.0];
    let axis: Option<i64> = None;
    let sorted: bool = false;
    let y_dims: Vec<i64> = vec![4];
    let y: Vec<f32> = vec![2.0, 1.0, 3.0, 4.0];
    let indices_dims: Vec<i64> = vec![4];
    let indices: Vec<i64> = vec![0, 1, 3, 4];
    let inverse_indices_dims: Vec<i64> = vec![6];
    let inverse_indices: Vec<i64> = vec![0, 1, 1, 2, 3, 2];
    let counts_dims: Vec<i64> = vec![4];
    let counts: Vec<i64> = vec![1, 2, 2, 1];
    run_unique_test_f32!(
        &x_dims,
        &x,
        axis,
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Flatten_Sorted
#[test]
fn flatten_sorted() {
    let x_dims: Vec<i64> = vec![2, 3];
    let x: Vec<f32> = vec![1.0, 4.0, 1.0, 2.0, 2.0, 0.0];
    let axis: Option<i64> = None;
    let sorted: bool = true;
    let y_dims: Vec<i64> = vec![4];
    let y: Vec<f32> = vec![0.0, 1.0, 2.0, 4.0];
    let indices_dims: Vec<i64> = vec![4];
    let indices: Vec<i64> = vec![5, 0, 3, 1];
    let inverse_indices_dims: Vec<i64> = vec![6];
    let inverse_indices: Vec<i64> = vec![1, 3, 1, 2, 2, 0];
    let counts_dims: Vec<i64> = vec![4];
    let counts: Vec<i64> = vec![1, 2, 2, 1];
    run_unique_test_f32!(
        &x_dims,
        &x,
        axis,
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.NoOptionalOutput
#[test]
fn no_optional_output() {
    let x_dims: Vec<i64> = vec![2, 4];
    let x: Vec<i8> = vec![1, 4, -1, 2, 2, 0, -1, 4];
    let sorted: bool = true;
    let y_dims: Vec<i64> = vec![5];
    let y: Vec<i8> = vec![-1, 0, 1, 2, 4];
    let mut test = OpTester::with_opset("Unique", 11);
    test.add_attribute_int("sorted", i64::from(sorted));
    test.add_input::<i8>(&dims(&x_dims), &x);
    test.add_output::<i8>(&dims(&y_dims), &y);
    test.run();
}

// Unique.Axis0_Unsorted
#[test]
fn axis0_unsorted() {
    let x_dims: Vec<i64> = vec![4, 2];
    let x: Vec<f32> = vec![0.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 0.0];
    let axis: i64 = 0;
    let sorted: bool = false;
    let y_dims: Vec<i64> = vec![3, 2];
    let y: Vec<f32> = vec![0.0, 1.0, 1.0, 1.0, 1.0, 0.0];
    let indices_dims: Vec<i64> = vec![3];
    let indices: Vec<i64> = vec![0, 1, 3];
    let inverse_indices_dims: Vec<i64> = vec![4];
    let inverse_indices: Vec<i64> = vec![0, 1, 0, 2];
    let counts_dims: Vec<i64> = vec![3];
    let counts: Vec<i64> = vec![2, 1, 1];
    run_unique_test_f32!(
        &x_dims,
        &x,
        Some(axis),
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Axis0_Sorted
#[test]
fn axis0_sorted() {
    let x_dims: Vec<i64> = vec![4, 2];
    let x: Vec<f32> = vec![0.0, 1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 0.0];
    let axis: i64 = 0;
    let sorted: bool = true;
    let y_dims: Vec<i64> = vec![3, 2];
    let y: Vec<f32> = vec![0.0, 1.0, 1.0, 0.0, 1.0, 1.0];
    let indices_dims: Vec<i64> = vec![3];
    let indices: Vec<i64> = vec![0, 3, 1];
    let inverse_indices_dims: Vec<i64> = vec![4];
    let inverse_indices: Vec<i64> = vec![0, 2, 0, 1];
    let counts_dims: Vec<i64> = vec![3];
    let counts: Vec<i64> = vec![2, 1, 1];
    run_unique_test_f32!(
        &x_dims,
        &x,
        Some(axis),
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Axis1_Unsorted
#[test]
fn axis1_unsorted() {
    let x_dims: Vec<i64> = vec![2, 4, 2];
    let x: Vec<i8> = vec![1, 1, 0, 1, 2, 1, 0, 1, 1, 1, 0, 1, 2, 1, 0, 1];
    let axis: i64 = 1;
    let sorted: bool = false;
    let y_dims: Vec<i64> = vec![2, 3, 2];
    let y: Vec<i8> = vec![1, 1, 0, 1, 2, 1, 1, 1, 0, 1, 2, 1];
    let indices_dims: Vec<i64> = vec![3];
    let indices: Vec<i64> = vec![0, 1, 2];
    let inverse_indices_dims: Vec<i64> = vec![4];
    let inverse_indices: Vec<i64> = vec![0, 1, 2, 1];
    let counts_dims: Vec<i64> = vec![3];
    let counts: Vec<i64> = vec![1, 2, 1];
    run_unique_test_i8!(
        &x_dims,
        &x,
        Some(axis),
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Axis1_Sorted
#[test]
fn axis1_sorted() {
    let x_dims: Vec<i64> = vec![2, 4, 2];
    let x: Vec<i64> = vec![1, 1, 0, 1, 2, 1, 0, 1, 1, 1, 0, 1, 2, 1, 0, 1];
    let axis: i64 = 1;
    let sorted: bool = true;
    let y_dims: Vec<i64> = vec![2, 3, 2];
    let y: Vec<i64> = vec![0, 1, 1, 1, 2, 1, 0, 1, 1, 1, 2, 1];
    let indices_dims: Vec<i64> = vec![3];
    let indices: Vec<i64> = vec![1, 0, 2];
    let inverse_indices_dims: Vec<i64> = vec![4];
    let inverse_indices: Vec<i64> = vec![1, 0, 2, 0];
    let counts_dims: Vec<i64> = vec![3];
    let counts: Vec<i64> = vec![2, 1, 1];
    run_unique_test_i64!(
        &x_dims,
        &x,
        Some(axis),
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Axis2_Unsorted
#[test]
fn axis2_unsorted() {
    let x_dims: Vec<i64> = vec![2, 2, 4];
    let x: Vec<i64> = vec![1, 1, 0, 1, 2, 1, 0, 1, 1, 1, 0, 1, 2, 1, 0, 1];
    let axis: i64 = 2;
    let sorted: bool = false;
    let y_dims: Vec<i64> = vec![2, 2, 3];
    let y: Vec<i64> = vec![1, 1, 0, 2, 1, 0, 1, 1, 0, 2, 1, 0];
    let indices_dims: Vec<i64> = vec![3];
    let indices: Vec<i64> = vec![0, 1, 2];
    let inverse_indices_dims: Vec<i64> = vec![4];
    let inverse_indices: Vec<i64> = vec![0, 1, 2, 1];
    let counts_dims: Vec<i64> = vec![3];
    let counts: Vec<i64> = vec![1, 2, 1];
    run_unique_test_i64!(
        &x_dims,
        &x,
        Some(axis),
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.Axis2_Sorted
#[test]
fn axis2_sorted() {
    let x_dims: Vec<i64> = vec![2, 2, 4];
    let x: Vec<i64> = vec![1, 1, 0, 1, 2, 1, 0, 1, 1, 1, 0, 1, 2, 1, 0, 1];
    let axis: i64 = 2;
    let sorted: bool = true;
    let y_dims: Vec<i64> = vec![2, 2, 3];
    let y: Vec<i64> = vec![0, 1, 1, 0, 1, 2, 0, 1, 1, 0, 1, 2];
    let indices_dims: Vec<i64> = vec![3];
    let indices: Vec<i64> = vec![2, 1, 0];
    let inverse_indices_dims: Vec<i64> = vec![4];
    let inverse_indices: Vec<i64> = vec![2, 1, 0, 1];
    let counts_dims: Vec<i64> = vec![3];
    let counts: Vec<i64> = vec![1, 2, 1];
    run_unique_test_i64!(
        &x_dims,
        &x,
        Some(axis),
        sorted,
        &y_dims,
        &y,
        &indices_dims,
        &indices,
        &inverse_indices_dims,
        &inverse_indices,
        &counts_dims,
        &counts
    );
}

// Unique.InvalidAxis
#[test]
fn invalid_axis() {
    let axis: i64 = 12;
    let x_dims: Vec<i64> = vec![2, 3];
    let x: Vec<f32> = vec![1.0, 4.0, 1.0, 2.0, 2.0, 0.0];
    let y_dims: Vec<i64> = vec![];
    let y: Vec<f32> = vec![0.0];
    let mut test = OpTester::with_opset("Unique", 11);
    test.add_attribute_int("axis", axis);
    test.add_input::<f32>(&dims(&x_dims), &x);
    test.add_output::<f32>(&dims(&y_dims), &y);
    test.run_expect_failure("[ShapeInferenceError] Invalid value for attribute axis");
}

// Unique.EmptyInput
#[test]
fn empty_input() {
    let x_dims: Vec<i64> = vec![0];
    let x: Vec<f32> = vec![];
    let y_dims: Vec<i64> = vec![0];
    let y: Vec<f32> = vec![];
    let indices_dims: Vec<i64> = vec![0];
    let indices: Vec<i64> = vec![];
    let inverse_indices_dims: Vec<i64> = vec![0];
    let inverse_indices: Vec<i64> = vec![];
    let counts_dims: Vec<i64> = vec![0];
    let counts: Vec<i64> = vec![];
    let mut test = OpTester::with_opset("Unique", 11);
    test.add_input::<f32>(&dims(&x_dims), &x);
    test.add_output::<f32>(&dims(&y_dims), &y);
    test.add_output::<i64>(&dims(&indices_dims), &indices);
    test.add_output::<i64>(&dims(&inverse_indices_dims), &inverse_indices);
    test.add_output::<i64>(&dims(&counts_dims), &counts);
    test.run();
}
