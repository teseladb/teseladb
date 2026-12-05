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
