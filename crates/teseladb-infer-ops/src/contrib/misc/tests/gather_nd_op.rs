// Origin: b435c35f37d2d829df6657415bf3a7a063d014667d15a3ab0d800b8d0078eb2c
//! The original's tests of `test/providers/cpu/tensor/gather_nd_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Here the tests whose `RunTest` runs the case at opsets 11 and 12 of the standard domain and then on the contrib
//! domain, and the test of int32 indices that only the contrib kernel takes. The tests after them in the original run
//! the standard kernel alone and are translated with it (`tensor/index/tests/gather_nd.rs`).
//! Out with their types (strings and 16-bit floats are not element types of the executor): GatherND_slice_half, string.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, dims};

fn run_test_i64(
    input_dims: &[i64],
    input: &[i64],
    indices_dims: &[i64],
    indices: &[i64],
    output_dims: &[i64],
    output: &[i64],
) {
    let mut test = OpTester::with_opset("GatherND", 11);
    test.add_input::<i64>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i64>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<i64>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i64>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i64>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i64>(&dims(output_dims), output);
    {
        test.run();
    }
}

fn run_test_f32(
    input_dims: &[i64],
    input: &[f32],
    indices_dims: &[i64],
    indices: &[i64],
    output_dims: &[i64],
    output: &[f32],
) {
    let mut test = OpTester::with_opset("GatherND", 11);
    test.add_input::<f32>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<f32>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<f32>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<f32>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<f32>(&dims(output_dims), output);
    {
        test.run();
    }
}

fn run_test_f64(
    input_dims: &[i64],
    input: &[f64],
    indices_dims: &[i64],
    indices: &[i64],
    output_dims: &[i64],
    output: &[f64],
) {
    let mut test = OpTester::with_opset("GatherND", 11);
    test.add_input::<f64>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<f64>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<f64>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<f64>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f64>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<f64>(&dims(output_dims), output);
    {
        test.run();
    }
}

fn run_test_i8(
    input_dims: &[i64],
    input: &[i8],
    indices_dims: &[i64],
    indices: &[i64],
    output_dims: &[i64],
    output: &[i8],
) {
    let mut test = OpTester::with_opset("GatherND", 11);
    test.add_input::<i8>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i8>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<i8>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i8>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i8>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i8>(&dims(output_dims), output);
    {
        test.run();
    }
}

fn run_test_i16(
    input_dims: &[i64],
    input: &[i16],
    indices_dims: &[i64],
    indices: &[i64],
    output_dims: &[i64],
    output: &[i16],
) {
    let mut test = OpTester::with_opset("GatherND", 11);
    test.add_input::<i16>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i16>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<i16>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i16>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i16>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<i16>(&dims(output_dims), output);
    {
        test.run();
    }
}

fn run_test_u32(
    input_dims: &[i64],
    input: &[u32],
    indices_dims: &[i64],
    indices: &[i64],
    output_dims: &[i64],
    output: &[u32],
) {
    let mut test = OpTester::with_opset("GatherND", 11);
    test.add_input::<u32>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<u32>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<u32>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<u32>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<u32>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<u32>(&dims(output_dims), output);
    {
        test.run();
    }
}

fn run_test_bool(
    input_dims: &[i64],
    input: &[bool],
    indices_dims: &[i64],
    indices: &[i64],
    output_dims: &[i64],
    output: &[bool],
) {
    let mut test = OpTester::with_opset("GatherND", 11);
    test.add_input::<bool>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<bool>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<bool>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<bool>(&dims(output_dims), output);
    {
        test.run();
    }
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<bool>(&dims(input_dims), input);
    test.add_input::<i64>(&dims(indices_dims), indices);
    test.add_output::<bool>(&dims(output_dims), output);
    {
        test.run();
    }
}

// GatherNDOpTest.int64_t
#[test]
fn int64_t() {
    run_test_i64(&[2, 2], &[0, 1, 2, 3], &[2, 2], &[0, 0, 1, 1], &[2], &[0, 3]);
    run_test_i64(
        &[2, 2, 2],
        &[0, 1, 2, 3, 4, 5, 6, 7],
        &[2, 2],
        &[0, 1, 1, 0],
        &[2, 2],
        &[2, 3, 4, 5],
    );
    run_test_i64(&[2, 2], &[0, 1, 2, 3], &[2, 1, 2], &[0, 0, 0, 1], &[2, 1], &[0, 1]);
    run_test_i64(&[2, 2], &[0, 1, 2, 3], &[2, 1, 1], &[1, 0], &[2, 1, 2], &[2, 3, 0, 1]);
    run_test_i64(
        &[2, 2, 2],
        &[0, 1, 2, 3, 4, 5, 6, 7],
        &[2, 1, 1],
        &[1, 0],
        &[2, 1, 2, 2],
        &[4, 5, 6, 7, 0, 1, 2, 3],
    );
    run_test_i64(
        &[2, 2, 2],
        &[0, 1, 2, 3, 4, 5, 6, 7],
        &[2, 1, 1],
        &[-1, 0],
        &[2, 1, 2, 2],
        &[4, 5, 6, 7, 0, 1, 2, 3],
    );
}

// GatherNDOpTest.float
#[test]
fn float() {
    run_test_f32(&[2, 2], &[0.0, 0.1, 0.2, 0.3], &[2, 1], &[1, 0], &[2, 2], &[0.2, 0.3, 0.0, 0.1]);
    run_test_f32(&[2, 2], &[0.0, 0.1, 0.2, 0.3], &[2, 1], &[-1, 0], &[2, 2], &[0.2, 0.3, 0.0, 0.1]);
}

// GatherNDOpTest.double
#[test]
fn double() {
    run_test_f64(&[2, 2], &[0.0, 0.1, 0.2, 0.3], &[2, 1], &[1, 0], &[2, 2], &[0.2, 0.3, 0.0, 0.1]);
    run_test_f64(&[2, 2], &[0.0, 0.1, 0.2, 0.3], &[2, 1], &[-1, 0], &[2, 2], &[0.2, 0.3, 0.0, 0.1]);
}

// GatherNDOpTest.int8_t
#[test]
fn int8_t() {
    run_test_i8(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7], &[2, 3], &[0, 0, 1, 1, 0, 1], &[2], &[1, 5]);
}

// GatherNDOpTest.int16_t
#[test]
fn int16_t() {
    run_test_i16(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7], &[1, 1], &[1], &[1, 2, 2], &[4, 5, 6, 7]);
}

// GatherNDOpTest.uint32_t
#[test]
fn uint32_t() {
    run_test_u32(
        &[2, 2, 2],
        &[0, 1, 2, 3, 4, 5, 6, 7],
        &[2, 2, 2],
        &[0, 1, 1, 0, 0, 0, 1, 1],
        &[2, 2, 2],
        &[2, 3, 4, 5, 0, 1, 6, 7],
    );
    run_test_u32(
        &[2, 2, 2],
        &[0, 1, 2, 3, 4, 5, 6, 7],
        &[2, 2, 3],
        &[0, 0, 1, 1, 0, 1, 0, 1, 1, 1, 1, 0],
        &[2, 2],
        &[1, 5, 3, 6],
    );
}

// GatherNDOpTest.bool
#[test]
fn bool() {
    run_test_bool(
        &[2, 2],
        &[true, false, false, true],
        &[2, 1, 2],
        &[0, 0, 0, 1],
        &[2, 1],
        &[true, false],
    );
}

// GatherNDOpTest.ContribOpInt32Indices
#[test]
fn contrib_op_int32_indices() {
    let mut test = OpTester::with_domain("GatherND", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i64>(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7]);
    test.add_input::<i32>(&[2, 3], &[0, 0, 1, 1, 0, 1]);
    test.add_output::<i64>(&[2], &[1, 5]);
    test.run();
}
