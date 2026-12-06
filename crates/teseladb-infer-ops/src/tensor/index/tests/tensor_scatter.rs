// Origin: 95475a258e92d162da77338b83c7e0e2c93438ec2fc3b6b03f43616def729df0
//! The original's tests of `test/providers/cpu/llm/tensorscatter_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): StringType_NotSupported.

use crate::tests::support::OpTester;

// TensorScatterTest.Linear_4D
#[test]
fn linear_4_d() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "linear");
    test.add_input::<f32>(
        &[2, 1, 4, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0, 4.0, 4.0, 3.0,
            2.0, 1.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0,
            4.0, 4.0, 3.0, 2.0, 1.0, 0.0,
        ],
    );
    test.add_input::<f32>(&[2, 1, 1, 5], &[5.0, 5.0, 5.0, 5.0, 5.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
    test.add_input::<i64>(&[2], &[1, 2]);
    test.add_output::<f32>(
        &[2, 1, 4, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 8.0, 7.0, 6.0, 5.0, 4.0, 4.0, 3.0,
            2.0, 1.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 4.0, 3.0, 2.0, 1.0, 0.0,
        ],
    );
    test.run();
}

// TensorScatterTest.Linear_3D
#[test]
fn linear_3_d() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_input::<f32>(
        &[3, 4, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0, 4.0, 5.0, 4.0,
            3.0, 2.0, 1.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0,
            4.0, 5.0, 4.0, 3.0, 2.0, 1.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0,
            7.0, 6.0, 5.0, 4.0, 5.0, 4.0, 3.0, 2.0, 1.0,
        ],
    );
    test.add_input::<f32>(
        &[3, 2, 5],
        &[
            4.0, 4.0, 4.0, 4.0, 4.0, 5.0, 5.0, 5.0, 5.0, 5.0, 6.0, 6.0, 6.0, 6.0, 6.0, 7.0, 7.0,
            7.0, 7.0, 7.0, 2.0, 2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 3.0, 3.0,
        ],
    );
    test.add_input::<i64>(&[3], &[1, 2, 0]);
    test.add_output::<f32>(
        &[3, 4, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 4.0, 4.0, 4.0, 4.0, 4.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 4.0,
            3.0, 2.0, 1.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 6.0, 6.0, 6.0, 6.0,
            6.0, 7.0, 7.0, 7.0, 7.0, 7.0, 2.0, 2.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0, 3.0, 3.0, 8.0,
            7.0, 6.0, 5.0, 4.0, 5.0, 4.0, 3.0, 2.0, 1.0,
        ],
    );
    test.run();
}

// TensorScatterTest.Circular_4D
#[test]
fn circular_4_d() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "circular");
    test.add_input::<f32>(
        &[2, 1, 4, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0, 4.0, 4.0, 3.0,
            2.0, 1.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0,
            4.0, 4.0, 3.0, 2.0, 1.0, 0.0,
        ],
    );
    test.add_input::<f32>(
        &[2, 1, 2, 5],
        &[
            5.0, 5.0, 5.0, 5.0, 5.0, 6.0, 6.0, 6.0, 6.0, 6.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0,
            2.0, 2.0, 2.0,
        ],
    );
    test.add_input::<i64>(&[2], &[1, 3]);
    test.add_output::<f32>(
        &[2, 1, 4, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 6.0, 6.0, 6.0, 6.0, 6.0, 4.0, 3.0,
            2.0, 1.0, 0.0, 2.0, 2.0, 2.0, 2.0, 2.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 5.0,
            4.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    test.run();
}

// TensorScatterTest.Linear_NoWriteIndices
#[test]
fn linear_no_write_indices() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "linear");
    test.add_input::<f32>(
        &[1, 1, 4, 3],
        &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    test.add_input::<f32>(&[1, 1, 2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_optional_input_edge::<i64>();
    test.add_output::<f32>(
        &[1, 1, 4, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    test.run();
}

// TensorScatterTest.Linear_ExplicitAxis
#[test]
fn linear_explicit_axis() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "linear");
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(
        &[2, 3, 2],
        &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    test.add_input::<f32>(&[2, 1, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<i64>(&[2], &[0, 2]);
    test.add_output::<f32>(
        &[2, 3, 2],
        &[1.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 3.0, 4.0],
    );
    test.run();
}

// TensorScatterTest.Circular_WrapAround
#[test]
fn circular_wrap_around() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "circular");
    test.add_input::<f32>(&[1, 4, 2], &[1.0e1, 11.0, 2.0e1, 21.0, 3.0e1, 31.0, 4.0e1, 41.0]);
    test.add_input::<f32>(&[1, 3, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i64>(&[1], &[2]);
    test.add_output::<f32>(&[1, 4, 2], &[5.0, 6.0, 2.0e1, 21.0, 1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// TensorScatterTest.Linear_NegativeWriteIndex
#[test]
fn linear_negative_write_index() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "linear");
    test.add_input::<f32>(
        &[1, 4, 3],
        &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    test.add_input::<f32>(&[1, 1, 3], &[1.0, 2.0, 3.0]);
    test.add_input::<i64>(&[1], &[-1]);
    test.add_output::<f32>(
        &[1, 4, 3],
        &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    test.run_expect_failure("is negative");
}

// TensorScatterTest.Linear_OutOfBoundsWriteIndex
#[test]
fn linear_out_of_bounds_write_index() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "linear");
    test.add_input::<f32>(
        &[1, 4, 3],
        &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    test.add_input::<f32>(&[1, 2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i64>(&[1], &[3]);
    test.add_output::<f32>(
        &[1, 4, 3],
        &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    test.run_expect_failure("exceeds max_sequence_length");
}

// TensorScatterTest.Circular_NegativeWriteIndex
#[test]
fn circular_negative_write_index() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "circular");
    test.add_input::<f32>(&[1, 4, 2], &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    test.add_input::<f32>(&[1, 1, 2], &[1.0, 2.0]);
    test.add_input::<i64>(&[1], &[-2]);
    test.add_output::<f32>(&[1, 4, 2], &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    test.run_expect_failure("is negative");
}

// The tests below come with the original's fix between 1.29.0 and 1.31.1 (026 T338).

/// TensorScatter at opset 24 in `mode`, with `write_indices` when given.
fn scatter_case(
    mode: &str,
    cache: (&[usize], &[f32]),
    update: (&[usize], &[f32]),
    write_indices: Option<&[i64]>,
    expected: &[f32],
) -> OpTester {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", mode);
    test.add_input::<f32>(cache.0, cache.1);
    test.add_input::<f32>(update.0, update.1);
    match write_indices {
        Some(w) => test.add_input::<i64>(&[w.len()], w),
        None => test.add_optional_input_edge::<i64>(),
    };
    test.add_output::<f32>(cache.0, expected);
    test
}

// TensorScatterTest.Linear_WriteIndexAdditionOverflow
#[test]
fn linear_write_index_addition_overflow() {
    let zeros = [0.0; 4];
    let mut test = scatter_case(
        "linear",
        (&[1, 4, 1], &zeros),
        (&[1, 2, 1], &[1.0, 2.0]),
        Some(&[i64::MAX]),
        &zeros,
    );
    test.run_expect_failure("exceeds max_sequence_length");
}

// TensorScatterTest.Circular_LargeWriteIndexWrapsWithoutOverflow
#[test]
fn circular_large_write_index_wraps_without_overflow() {
    let zeros = [0.0; 4];
    let expected = [2.0, 0.0, 0.0, 1.0];
    scatter_case(
        "circular",
        (&[1, 4, 1], &zeros),
        (&[1, 2, 1], &[1.0, 2.0]),
        Some(&[i64::MAX]),
        &expected,
    )
    .run();
}

// TensorScatterTest.Circular_ZeroSequenceLengthIsNoOp
#[test]
fn circular_zero_sequence_length_is_no_op() {
    scatter_case("circular", (&[1, 0, 1], &[]), (&[1, 0, 1], &[]), Some(&[i64::MAX]), &[]).run();
}

// TensorScatterTest.ZeroSequenceLengthWithoutWriteIndicesSkipsLargeBatch
#[test]
fn zero_sequence_length_without_write_indices_skips_large_batch() {
    let large_batch = i64::MAX as usize;
    scatter_case("circular", (&[large_batch, 0, 1], &[]), (&[large_batch, 0, 1], &[]), None, &[])
        .run();
}

// TensorScatterTest.ExplicitWriteIndicesValidatedWithZeroPrefixDimension
#[test]
fn explicit_write_indices_validated_with_zero_prefix_dimension() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_int("axis", 2);
    test.add_attribute_string("mode", "circular");
    test.add_input::<f32>(&[2, 0, 4, 1], &[]);
    test.add_input::<f32>(&[2, 0, 1, 1], &[]);
    test.add_input::<i64>(&[2], &[-1, 0]);
    test.add_output::<f32>(&[2, 0, 4, 1], &[]);
    test.run_expect_failure("is negative");
}

// TensorScatterTest.Circular_ZeroSequenceLengthPreservesCache
#[test]
fn circular_zero_sequence_length_preserves_cache() {
    let cache = [1.0, 2.0, 3.0, 4.0];
    scatter_case("circular", (&[1, 4, 1], &cache), (&[1, 0, 1], &[]), Some(&[i64::MAX]), &cache)
        .run();
}

// TensorScatterTest.Linear_ZeroSequenceLengthPreservesCache
#[test]
fn linear_zero_sequence_length_preserves_cache() {
    let cache = [1.0, 2.0, 3.0, 4.0];
    scatter_case("linear", (&[1, 4, 1], &cache), (&[1, 0, 1], &[]), Some(&[4]), &cache).run();
}

// TensorScatterTest.Linear_ZeroSequenceLengthRejectsOutOfBoundsIndex
#[test]
fn linear_zero_sequence_length_rejects_out_of_bounds_index() {
    let cache = [1.0, 2.0, 3.0, 4.0];
    let mut test =
        scatter_case("linear", (&[1, 4, 1], &cache), (&[1, 0, 1], &[]), Some(&[i64::MAX]), &cache);
    test.run_expect_failure("exceeds max_sequence_length");
}

/// The original's `RunZeroSequenceLengthNegativeWriteIndexTest`.
fn zero_sequence_length_negative_write_index(mode: &str) {
    let cache = [1.0, 2.0, 3.0, 4.0];
    let mut test = scatter_case(mode, (&[1, 4, 1], &cache), (&[1, 0, 1], &[]), Some(&[-1]), &cache);
    test.run_expect_failure("is negative");
}

// TensorScatterTest.Linear_ZeroSequenceLengthRejectsNegativeIndex
#[test]
fn linear_zero_sequence_length_rejects_negative_index() {
    zero_sequence_length_negative_write_index("linear");
}

// TensorScatterTest.Circular_ZeroSequenceLengthRejectsNegativeIndex
#[test]
fn circular_zero_sequence_length_rejects_negative_index() {
    zero_sequence_length_negative_write_index("circular");
}

// Linear_Float16 is out with its type (16-bit floats are not element types of the executor).

// TensorScatterTest.InPlace_IOBinding: the original binds one buffer as the cache input and the output of a session
// to check the write in place; the executor gives each output its own tensor, so its data and expected values run
// through the kernel here.
#[test]
fn in_place_io_binding() {
    let mut test = OpTester::with_opset("TensorScatter", 24);
    test.add_attribute_string("mode", "linear");
    test.add_input::<f32>(
        &[1, 4, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_input::<f32>(&[1, 1, 3], &[99.0, 98.0, 97.0]);
    test.add_input::<i64>(&[1], &[2]);
    test.add_output::<f32>(
        &[1, 4, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 99.0, 98.0, 97.0, 10.0, 11.0, 12.0],
    );
    test.run();
}
