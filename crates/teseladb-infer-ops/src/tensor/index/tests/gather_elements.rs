// Origin: d9800ab88cf01bf87bad86ce3bfd42e4b19688eebb5dc73bddfd0a85ae278487
//! The original's tests of `test/providers/cpu/tensor/gather_elements_op_test.cc`, translated (026 FR-117, FR-128):
//! each test keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): MLFloat16, string.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::{sample, size};
use crate::tests::support::{ClockRand, OpTester, dims};

// GatherElementsOpTest.IndicesOutOfBounds
#[test]
fn indices_out_of_bounds() {
    let mut test = OpTester::with_opset("GatherElements", 11);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<i64>(&[2, 2], &[0, 0, 2, 2]);
    test.add_output::<f32>(&[2, 2], &[1.0, 1.0, 3.0, 3.0]);
    test.run_expect_failure("");
}

// GatherElementsOpTest.BigIndices
#[test]
fn big_indices() {
    let mut test = OpTester::with_opset("GatherElements", 11);
    test.add_attribute_int("axis", 0);
    let k_num_indices = size(10 * 1000, 100) as i64;
    let input: Vec<f32> = vec![0.0; 2 * k_num_indices as usize];
    let input: Vec<f32> = (0..input.len()).map(|i| i as f32).collect();
    test.add_input::<f32>(&[2, k_num_indices as usize], &input);
    let indices: Vec<i32> = vec![0; k_num_indices as usize];
    let output: Vec<f32> = vec![0.0; k_num_indices as usize];
    let output: Vec<f32> = (0..output.len()).map(|i| i as f32).collect();
    test.add_input::<i32>(&[1, k_num_indices as usize], &indices);
    test.add_output::<f32>(&[1, k_num_indices as usize], &output);
    test.run();
}

// The original's typed tests (`RunTestWrapper<T>`): data 1, 2, 3... in the element type, random indices in
// [-dim, dim) along the axis (the original seeds them from the clock; here from a fixed seed), and the expected
// output computed from both as the original's `GetData` computes it.

/// The original's `GetData` without strided indices: input, indices and expected output of GatherElements.
fn get_data<T: Copy, I: Copy>(
    input_dims: &[i64],
    indices_dims: &[i64],
    axis: i64,
    element: fn(usize) -> T,
    index: fn(i64) -> I,
) -> (Vec<T>, Vec<I>, Vec<i64>, Vec<T>) {
    let input_size: i64 = input_dims.iter().product();
    let indices_size: i64 = indices_dims.iter().product();
    let input: Vec<T> = (1..=input_size as usize).map(element).collect();
    let rank = input_dims.len();
    let mut input_strides = vec![1i64; rank];
    let mut output_strides = vec![1i64; rank];
    for i in (1..rank).rev() {
        input_strides[i - 1] = input_dims[i] * input_strides[i];
        output_strides[i - 1] = indices_dims[i] * output_strides[i];
    }
    let axis_dim = input_dims[axis as usize];
    let mut rand = ClockRand::new(u64::try_from(input_size * 31 + indices_size).expect("a size"));
    let raw: Vec<i64> =
        (0..indices_size).map(|_| rand.next() % (axis_dim * 2) - axis_dim).collect();
    let output = (0..indices_size)
        .map(|i| {
            let (mut input_offset, mut remain) = (0, i);
            for j in 0..rank {
                let q = remain / output_strides[j];
                if j as i64 != axis {
                    input_offset += q * input_strides[j];
                }
                remain %= output_strides[j];
            }
            let at = raw[i as usize];
            input_offset +=
                (if at < 0 { at + axis_dim } else { at }) * input_strides[axis as usize];
            input[input_offset as usize]
        })
        .collect();
    let indices = raw.iter().map(|&v| index(v)).collect();
    (input, indices, raw, output)
}

/// The original's `RunTest<T, TIndex>(input_dims, indices_dims, has_axis, axis)`.
fn run_typed<T: Element + Copy, I: Element + Copy>(
    element: fn(usize) -> T,
    index: fn(i64) -> I,
    input_dims: &[i64],
    indices_dims: &[i64],
    has_axis: bool,
    axis: i64,
) {
    let new_axis = if axis < 0 { axis + input_dims.len() as i64 } else { axis };
    let (input, indices, _, output) = get_data(input_dims, indices_dims, new_axis, element, index);
    let mut test = OpTester::with_opset("GatherElements", 11);
    if has_axis {
        test.add_attribute_int("axis", axis);
    }
    test.add_input::<T>(&dims(input_dims), &input);
    test.add_input::<I>(&dims(indices_dims), &indices);
    test.add_output::<T>(&dims(indices_dims), &output);
    test.run();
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
    (&[2, 2, 1], &[1, 2, 1], true, 1, I32),
    (&[1, 2, 2], &[1, 2, 1], true, 1, I32),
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

/// The original's `RunTestWrapper<T>`, with `element` the conversion of 1, 2, 3... to `T`.
fn run_test_wrapper<T: Element + Copy>(element: fn(usize) -> T) {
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

// GatherElementsOpTest.int8_t ... double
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
    run_test_wrapper(|v| v as i64);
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

// GatherElementsOpTest.bool (the original's RunTestWrapper<bool>)
#[test]
fn bool() {
    let mut test = OpTester::with_opset("GatherElements", 11);
    test.add_attribute_int("axis", 2);
    test.add_input::<bool>(&[2, 2, 2], &[true, false, true, false, true, false, true, false]);
    test.add_input::<i64>(&[1, 2, 1], &[0, 1]);
    test.add_output::<bool>(&[1, 2, 1], &[true, false]);
    test.run();
}
