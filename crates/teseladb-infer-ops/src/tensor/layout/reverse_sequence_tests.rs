// Origin: ed6f5350c659c7a5dc8bdc15fbef0dad3d9df6de0ac8edba75e3a3b12173bb03
//! The tests of the original for ReverseSequence (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/reverse_sequence_test.cc`): the one of strings stays out with its type. After them, one
//! test runs every kernel of `import/runtime-ops.tsv` of the operator for each element type.

use teseladb_infer::tensor::{DataType, Element};

use crate::tests::support::{LATEST_OPSET, OpTester};

/// ReverseSequence at opset 10 with `batch_axis` and `time_axis`, of `x` of `dims` with `lens`.
fn reverse_sequence<T: Element>(
    batch_axis: i64,
    time_axis: i64,
    dims: &[usize],
    x: &[T],
    lens: &[i64],
) -> OpTester {
    let mut test = OpTester::with_opset("ReverseSequence", 10);
    test.add_attribute_int("batch_axis", batch_axis).add_attribute_int("time_axis", time_axis);
    test.add_input::<T>(dims, x).add_input::<i64>(&[lens.len()], lens);
    test
}

#[test]
fn batch_major() {
    let mut test = reverse_sequence(0, 1, &[2, 4, 1], &[0i64, 1, 2, 3, 4, 5, 6, 7], &[4, 3]);
    test.add_output::<i64>(&[2, 4, 1], &[3, 2, 1, 0, 6, 5, 4, 7]).run();
}

#[test]
fn time_major() {
    let mut test = reverse_sequence(1, 0, &[4, 2, 1], &[0i64, 4, 1, 5, 2, 6, 3, 7], &[4, 3]);
    test.add_output::<i64>(&[4, 2, 1], &[3, 6, 2, 5, 1, 4, 0, 7]).run();
}

#[test]
fn larger_dim_2() {
    let x: Vec<f32> = (0..12).map(|i| i as f32).collect();
    let y = [2.0, 3.0, 0.0, 1.0, 4.0, 5.0, 10.0, 11.0, 8.0, 9.0, 6.0, 7.0];
    let mut test = reverse_sequence(0, 1, &[2, 3, 2], &x, &[2, 3]);
    test.add_output::<f32>(&[2, 3, 2], &y).run();
}

#[test]
fn invalid_input() {
    let (batch, seq) = (2, 4);
    let check_bad_axis = |batch_axis: i64, time_axis: i64, dims: &[usize], message: &str| {
        let x = vec![0i64; batch * seq];
        let mut test = reverse_sequence(batch_axis, time_axis, dims, &x, &vec![1; batch]);
        test.add_output::<i64>(dims, &x).run_expect_failure(message);
    };
    check_bad_axis(2, 1, &[1, seq, batch], "Invalid batch_axis of 2. Must be 0 or 1");
    check_bad_axis(0, 2, &[batch, 1, seq], "Invalid time_axis of 2. Must be 0 or 1");
    check_bad_axis(
        1,
        1,
        &[batch, seq, 1],
        "time_axis and batch_axis must have different values but both are 1",
    );

    let mut test = reverse_sequence(0, 1, &[2, 4, 1], &[0i64, 1, 2, 3, 4, 5, 6, 7], &[4, 3, 4]);
    test.add_output::<i64>(&[2, 4, 1], &[3, 2, 1, 0, 6, 5, 4, 7]);
    test.run_expect_failure("sequence_lens shape must be {batch_size}. Got:{3}. batch_size=2");
}

#[test]
fn zero_sequence_length() {
    // A sequence length of 0 leaves that batch's column as it is.
    let x = [
        10.0f32, 20.0, 30.0, 11.0, 21.0, 31.0, 12.0, 22.0, 32.0, 13.0, 23.0, 33.0, 14.0, 24.0, 34.0,
    ];
    let y =
        [13.0, 20.0, 31.0, 12.0, 21.0, 30.0, 11.0, 22.0, 32.0, 10.0, 23.0, 33.0, 14.0, 24.0, 34.0];
    let mut test = reverse_sequence(1, 0, &[5, 3, 1], &x, &[4, 0, 2]);
    test.add_output::<f32>(&[5, 3, 1], &y).run();
}

#[test]
fn bad_length() {
    for bad in [-2, 6] {
        let mut test = reverse_sequence(0, 1, &[2, 4, 1], &[0i64, 1, 2, 3, 4, 5, 6, 7], &[4, bad]);
        test.add_output::<i64>(&[0], &[]).run_expect_failure("Invalid sequence length");
    }
}

// Every kernel of the operator in import/runtime-ops.tsv at its first and last opset, for each element type of
// contracts/graph-runtime.md (the original enables all of its types).

fn sweep<T: Element>(opset: i64, values: [T; 4]) {
    let [a, b, c, d] = values;
    let mut test = OpTester::with_opset("ReverseSequence", opset);
    test.add_input::<T>(&[2, 2], &[a, b, c, d]).add_input::<i64>(&[2], &[2, 1]);
    test.add_output::<T>(&[2, 2], &[c, b, a, d]).run();
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for opset in [10, LATEST_OPSET] {
        for dtype in DataType::ALL {
            match dtype {
                DataType::F32 => sweep(opset, [1.0f32, 2.0, 3.0, 4.0]),
                DataType::F64 => sweep(opset, [1.0f64, 2.0, 3.0, 4.0]),
                DataType::Bool => sweep(opset, [true, false, false, true]),
                DataType::I8 => sweep(opset, [1i8, 2, 3, 4]),
                DataType::U8 => sweep(opset, [1u8, 2, 3, 4]),
                DataType::I16 => sweep(opset, [1i16, 2, 3, 4]),
                DataType::U16 => sweep(opset, [1u16, 2, 3, 4]),
                DataType::I32 => sweep(opset, [1i32, 2, 3, 4]),
                DataType::U32 => sweep(opset, [1u32, 2, 3, 4]),
                DataType::I64 => sweep(opset, [1i64, 2, 3, 4]),
                DataType::U64 => sweep(opset, [1u64, 2, 3, 4]),
            }
        }
    }
}
