// Origin: 0b8c681e29a9822a9f62f10a7c8badd0473d37b145e3ea774d2853f8a0b28cbb
//! The original's tests of `test/providers/cpu/tensor/scatter_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): MLFloat16,
//! MaxReduction_MLFloat16, MinReduction_MLFloat16.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::sample;
use crate::tests::support::{ClockRand, OpTester, dims};

fn scatter_indices_updates_dont_match(op_name: &'static str, op_version: i64) {
    let mut test = OpTester::with_opset(op_name, op_version);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[1, 5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i64>(&[1, 3], &[1, 3, 3]);
    test.add_input::<f32>(&[1, 2], &[1.1, 2.1]);
    test.add_output::<f32>(&[1, 5], &[1.0, 1.1, 3.0, 2.1, 5.0]);
    test.run_expect_failure("Indices vs updates dimensions differs at position=1 3 vs 2");
}

fn scatter_invalid_index(op_name: &'static str, op_version: i64) {
    let mut test = OpTester::with_opset(op_name, op_version);
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(&[4, 2, 1], &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    test.add_input::<i64>(&[1, 1, 1], &[4]);
    test.add_input::<f32>(&[1, 1, 1], &[5.0]);
    test.add_output::<f32>(&[4, 2, 1], &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 5.0, 0.0]);
    test.run_expect_failure(
        "indices element out of data bounds, idx=4 must be within the inclusive range [-4,3]",
    );
}

fn scatter_bool_with_axis_tests(op_name: &'static str, op_version: i64) {
    let mut test = OpTester::with_opset(op_name, op_version);
    test.add_attribute_int("axis", 1);
    test.add_input::<bool>(&[1, 5], &[false, false, false, true, false]);
    test.add_input::<i64>(&[1, 2], &[1, 3]);
    test.add_input::<bool>(&[1, 2], &[true, false]);
    test.add_output::<bool>(&[1, 5], &[false, true, false, false, false]);
    test.run();
}

// Scatter.IndicesUpdatesDontMatch
#[test]
fn indices_updates_dont_match() {
    scatter_indices_updates_dont_match("Scatter", 9);
    scatter_indices_updates_dont_match("ScatterElements", 11);
}

// Scatter.InvalidIndex
#[test]
fn invalid_index() {
    scatter_invalid_index("Scatter", 9);
    scatter_invalid_index("ScatterElements", 11);
}

// Scatter.BoolInputWithAxis
#[test]
fn bool_input_with_axis() {
    scatter_bool_with_axis_tests("Scatter", 9);
    scatter_bool_with_axis_tests("ScatterElements", 11);
}

// ScatterElements.AddReduction
#[test]
fn add_reduction() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 0);
    test.add_attribute_string("reduction", "add");
    test.add_input::<f32>(&[3, 3], &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    test.add_input::<i64>(&[2, 3], &[1, 0, 2, 0, 2, 1]);
    test.add_input::<f32>(&[2, 3], &[1.0, 1.1, 1.2, 2.0, 2.1, 2.2]);
    test.add_output::<f32>(&[3, 3], &[3.0, 1.1, 0.0, 1.0, 0.0, 2.2, 0.0, 2.1, 1.2]);
    test.run();
}

// ScatterElements.AddReductionAxis1
#[test]
fn add_reduction_axis1() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 1);
    test.add_attribute_string("reduction", "add");
    test.add_input::<f32>(&[2, 3], &[9.0, 4.0, 1.0, 7.0, 3.0, 6.0]);
    test.add_input::<i64>(&[2, 4], &[1, 1, 1, 1, 1, 1, 1, 1]);
    test.add_input::<f32>(&[2, 4], &[2.0, 5.0, 3.0, 6.0, 7.0, 9.0, 8.0, 1.0e1]);
    test.add_output::<f32>(
        &[2, 3],
        &[9.0, 4.0 + (2.0 + 5.0 + 3.0 + 6.0), 1.0, 7.0, 3.0 + (7.0 + 9.0 + 8.0 + 1.0e1), 6.0],
    );
    test.run();
}

// ScatterElements.MulReduction
#[test]
fn mul_reduction() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 0);
    test.add_attribute_string("reduction", "mul");
    test.add_input::<f32>(&[2, 3], &[-9.0, -4.0, -1.0, -7.0, -3.0, -6.0]);
    test.add_input::<i64>(&[2, 3], &[1, 1, 1, 1, 1, 1]);
    test.add_input::<f32>(&[2, 3], &[7.0, 3.0, 6.0, 7.0, 3.0, 6.0]);
    test.add_output::<f32>(
        &[2, 3],
        &[-9.0, -4.0, -1.0, -7.0 * 7.0 * 7.0, -3.0 * 3.0 * 3.0, -6.0 * 6.0 * 6.0],
    );
    test.run();
}

// ScatterElements.MulReductionAxis1
#[test]
fn mul_reduction_axis1() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 1);
    test.add_attribute_string("reduction", "mul");
    test.add_input::<f32>(&[2, 3], &[9.0, 4.0, 1.0, 7.0, 3.0, 6.0]);
    test.add_input::<i64>(&[2, 4], &[1, 1, 1, 1, 1, 1, 1, 1]);
    test.add_input::<f32>(&[2, 4], &[2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
    test.add_output::<f32>(
        &[2, 3],
        &[9.0, 4.0 * (2.0 * 3.0 * 4.0 * 5.0), 1.0, 7.0, 3.0 * (6.0 * 7.0 * 8.0 * 9.0), 6.0],
    );
    test.run();
}

// ScatterElements.MaxReduction_Float
#[test]
fn max_reduction_float() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 0);
    test.add_attribute_string("reduction", "max");
    test.add_input::<f32>(&[2, 3], &[-9.0, -4.0, -1.0, -7.0, -3.0, -6.0]);
    test.add_input::<i64>(&[2, 3], &[1, 1, 1, 1, 1, 1]);
    test.add_input::<f32>(&[2, 3], &[1.0, 5.0, 3.0, 7.0, 3.0, 6.0]);
    test.add_output::<f32>(&[2, 3], &[-9.0, -4.0, -1.0, 7.0, 5.0, 6.0]);
    test.run();
}

// ScatterElements.MaxReduction_Double
#[test]
fn max_reduction_double() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 0);
    test.add_attribute_string("reduction", "max");
    test.add_input::<f64>(&[2, 3], &[-9.0, -4.0, -1.0, -7.0, -3.0, -6.0]);
    test.add_input::<i64>(&[2, 3], &[1, 1, 1, 1, 1, 1]);
    test.add_input::<f64>(&[2, 3], &[1.0, 5.0, 3.0, 7.0, 3.0, 6.0]);
    test.add_output::<f64>(&[2, 3], &[-9.0, -4.0, -1.0, 7.0, 5.0, 6.0]);
    test.run();
}

// ScatterElements.MinReduction_Float
#[test]
fn min_reduction_float() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 0);
    test.add_attribute_string("reduction", "min");
    test.add_input::<f32>(&[2, 3], &[-9.0, -4.0, -1.0, 8.0, -3.0, 5.0]);
    test.add_input::<i64>(&[2, 3], &[1, 1, 1, 1, 1, 1]);
    test.add_input::<f32>(&[2, 3], &[1.0, 5.0, 3.0, 7.0, 3.0, 6.0]);
    test.add_output::<f32>(&[2, 3], &[-9.0, -4.0, -1.0, 1.0, -3.0, 3.0]);
    test.run();
}

// ScatterElements.MinReduction_Double
#[test]
fn min_reduction_double() {
    let mut test = OpTester::with_opset("ScatterElements", 18);
    test.add_attribute_int("axis", 0);
    test.add_attribute_string("reduction", "min");
    test.add_input::<f64>(&[2, 3], &[-9.0, -4.0, -1.0, 8.0, -3.0, 5.0]);
    test.add_input::<i64>(&[2, 3], &[1, 1, 1, 1, 1, 1]);
    test.add_input::<f64>(&[2, 3], &[1.0, 5.0, 3.0, 7.0, 3.0, 6.0]);
    test.add_output::<f64>(&[2, 3], &[-9.0, -4.0, -1.0, 1.0, -3.0, 3.0]);
    test.run();
}

// The original's typed tests (`RunTestWrapper<T>`): data 0, 2, 4... and updates 1, 3, 5... in the element type
// (wrapping as the original's additions in 8-bit types do), random indices in [-dim, dim) along the axis (the
// original seeds them from the clock; here from a fixed seed), each place updated more than once given one value,
// and the expected output computed from them as the original computes it. Each case runs Scatter at opset 9 and
// ScatterElements at opset 11.

/// The original's `RunTest<T, TIndex>(input_dims, indices_dims, has_axis, axis)`, with `element` the conversion of
/// the original's int64 values to `T` (as a cast, wrapping).
fn run_typed<T: Element + Copy + PartialEq, I: Element + Copy>(
    element: fn(i64) -> T,
    index: fn(i64) -> I,
    input_dims: &[i64],
    indices_dims: &[i64],
    has_axis: bool,
    axis: i64,
) {
    let input_size: i64 = input_dims.iter().product();
    let indices_size: i64 = indices_dims.iter().product();
    let input: Vec<T> = (0..input_size).map(|i| element(2 * i)).collect();
    let rank = input_dims.len();
    let mut input_strides = vec![1i64; rank];
    let mut indices_strides = vec![1i64; rank];
    for i in (1..rank).rev() {
        input_strides[i - 1] = input_dims[i] * input_strides[i];
        indices_strides[i - 1] = indices_dims[i] * indices_strides[i];
    }
    let new_axis = if axis < 0 { axis + rank as i64 } else { axis };
    let axis_dim = input_dims[new_axis as usize];
    let mut updates: Vec<T> = (0..indices_size).map(|i| element(1 + 2 * i)).collect();
    let mut output = input.clone();
    let mut indices = Vec::with_capacity(indices_size as usize);
    let mut rand = ClockRand::new(u64::try_from(input_size * 31 + indices_size).expect("a size"));
    for i in 0..indices_size {
        let at = rand.next() % (axis_dim * 2) - axis_dim;
        indices.push(index(at));
        let (mut offset, mut remain) = (0, i);
        for j in 0..rank {
            let pos = if j as i64 == new_axis {
                if at < 0 { at + axis_dim } else { at }
            } else {
                remain / indices_strides[j]
            };
            offset += pos * input_strides[j];
            remain %= indices_strides[j];
        }
        let offset = offset as usize;
        if output[offset] != input[offset] {
            updates[i as usize] = output[offset];
        } else {
            output[offset] = updates[i as usize];
        }
    }
    for (op, opset) in [("Scatter", 9), ("ScatterElements", 11)] {
        let mut test = OpTester::with_opset(op, opset);
        if has_axis {
            test.add_attribute_int("axis", axis);
        }
        test.add_input::<T>(&dims(input_dims), &input);
        test.add_input::<I>(&dims(indices_dims), &indices);
        test.add_input::<T>(&dims(indices_dims), &updates);
        test.add_output::<T>(&dims(input_dims), &output);
        test.run();
    }
}

/// The original's indices are int32 (`false`) or int64 (`true`).
const I64: bool = true;
const I32: bool = false;

/// The cases of the original's `RunTestWrapper<T>`, in its order: input and indices dims, `has_axis`, `axis` and the
/// type of the indices.
type WrapperCase = (&'static [i64], &'static [i64], bool, i64, bool);
const WRAPPER_CASES: &[WrapperCase] = &[
    (&[2, 3], &[1, 2], false, 0, I32),
    (&[2, 2], &[2, 2], true, 1, I32),
    (&[2, 2], &[2, 2], true, -1, I64),
    (&[2, 2, 2], &[1, 2, 1], true, 1, I32),
    (&[2, 2, 2], &[1, 2, 1], true, 2, I64),
    (&[3, 3], &[3, 2], true, 1, I32),
    (&[3, 3], &[3, 2], false, 0, I64),
    (&[3], &[2], true, 0, I32),
    (&[2, 2, 2], &[2, 2, 2], false, 0, I32),
    (&[2, 2, 2], &[3, 2, 2], true, 0, I64),
    (&[2, 2, 2, 3], &[3, 2, 2, 2], true, 0, I32),
    (&[2, 2, 3, 3, 2], &[2, 2, 3, 2, 2], false, 0, I64),
    (&[2, 2, 1, 3, 1], &[2, 2, 1, 2, 1], false, 0, I32),
    (&[2, 3, 2], &[2, 3, 2], true, -2, I64),
    (&[2, 2, 2], &[2, 2, 3], true, 2, I64),
    (&[2, 2, 3, 2], &[2, 2, 2, 3], true, -1, I32),
    (&[2, 1, 2, 3, 1, 2], &[2, 1, 2, 2, 1, 2], true, 5, I64),
    (&[2, 1, 2, 2, 3, 2, 2], &[2, 1, 2, 3, 2, 2, 2], true, 3, I32),
    (&[2, 1, 1, 2, 3, 2, 3], &[2, 1, 1, 2, 3, 2, 2], true, -5, I64),
];

/// Under Miri, every this many cases of the wrapper run for each type.
const WRAPPER_MIRI_STRIDE: usize = 7;

/// The original's `RunTestWrapper<T>`.
fn run_test_wrapper<T: Element + Copy + PartialEq>(element: fn(i64) -> T) {
    let i32s: fn(i64) -> i32 = |v| v as i32;
    let i64s: fn(i64) -> i64 = |v| v;
    for &(input_dims, indices_dims, has_axis, axis, wide) in
        sample(WRAPPER_CASES, WRAPPER_MIRI_STRIDE)
    {
        if wide {
            run_typed(element, i64s, input_dims, indices_dims, has_axis, axis);
        } else {
            run_typed(element, i32s, input_dims, indices_dims, has_axis, axis);
        }
    }
}

// Scatter.int8_t ... Scatter.double
#[test]
fn int8_t() {
    run_test_wrapper(|v| v as i8);
}

#[test]
fn int16_t() {
    run_test_wrapper(|v| v as i16);
}

#[test]
fn int32_t() {
    run_test_wrapper(|v| v as i32);
}

#[test]
fn int64_t() {
    run_test_wrapper(|v| v);
}

#[test]
fn uint8_t() {
    run_test_wrapper(|v| v as u8);
}

#[test]
fn uint16_t() {
    run_test_wrapper(|v| v as u16);
}

#[test]
fn uint32_t() {
    run_test_wrapper(|v| v as u32);
}

#[test]
fn uint64_t() {
    run_test_wrapper(|v| v as u64);
}

#[test]
fn float() {
    run_test_wrapper(|v| v as f32);
}

#[test]
fn double() {
    run_test_wrapper(|v| v as f64);
}
