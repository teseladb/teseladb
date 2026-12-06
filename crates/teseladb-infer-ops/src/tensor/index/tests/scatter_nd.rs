// Origin: 12f7edd6f84c0e4024eb6d7e94ba355c417b2b330c7b748655a6d19dd09f65c6
//! The original's tests of `test/providers/cpu/tensor/scatter_nd_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor):
//! ScatterND_matrice_string_int64, ScatterND_matrice_string_int64_neg_indices, ScatterND_scaler_string_int64,
//! ScatterND_sliced_index_string_int64.

use crate::tests::support::OpTester;

// ScatterNDOpTest.ScatterND_matrice_int64_int64
#[test]
fn scatter_nd_matrice_int64_int64() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i64>(&[2, 2], &[1, 1, 2, 2]);
    test.add_input::<i64>(&[2, 2], &[0, 0, 1, 1]);
    test.add_input::<i64>(&[2], &[0, 3]);
    test.add_output::<i64>(&[2, 2], &[0, 1, 2, 3]);
    test.run();
}

// ScatterNDOpTest.ScatterND_matrice_int64_int64_neg_indices
#[test]
fn scatter_nd_matrice_int64_int64_neg_indices() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i64>(&[2, 2], &[1, 1, 2, 2]);
    test.add_input::<i64>(&[2, 2], &[0, 0, -1, -1]);
    test.add_input::<i64>(&[2], &[0, 3]);
    test.add_output::<i64>(&[2, 2], &[0, 1, 2, 3]);
    test.run();
}

// ScatterNDOpTest.ScatterND_slice_float_int64_t
#[test]
fn scatter_nd_slice_float_int64_t() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<f32>(&[2, 2], &[0.0, 0.1, 0.1, 0.1]);
    test.add_input::<i64>(&[2, 1], &[1, 0]);
    test.add_input::<f32>(&[2, 2], &[0.2, 0.3, 0.0, 0.1]);
    test.add_output::<f32>(&[2, 2], &[0.0, 0.1, 0.2, 0.3]);
    test.run();
}

// ScatterNDOpTest.ScatterND_slice_double_int64_t
#[test]
fn scatter_nd_slice_double_int64_t() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<f64>(&[2, 2], &[0.0, (0.1f32 as f64), (0.1f32 as f64), (0.1f32 as f64)]);
    test.add_input::<i64>(&[2, 1], &[1, 0]);
    test.add_input::<f64>(&[2, 2], &[(0.2f32 as f64), (0.3f32 as f64), 0.0, (0.1f32 as f64)]);
    test.add_output::<f64>(&[2, 2], &[0.0, (0.1f32 as f64), (0.2f32 as f64), (0.3f32 as f64)]);
    test.run();
}

// ScatterNDOpTest.ScatterND_3tensor_int64
#[test]
fn scatter_nd_3tensor_int64() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i64>(&[2, 2, 2], &[0, 1, 1, 1, 1, 1, 6, 7]);
    test.add_input::<i64>(&[2, 2], &[0, 1, -1, 0]);
    test.add_input::<i64>(&[2, 2], &[2, 3, 4, 5]);
    test.add_output::<i64>(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7]);
    test.run();
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i8>(&[2, 2, 2], &[0, 0, 2, 3, 4, 0, 6, 7]);
    test.add_input::<i64>(&[2, 3], &[0, 0, 1, -1, 0, -1]);
    test.add_input::<i8>(&[2], &[1, 5]);
    test.add_output::<i8>(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7]);
    test.run();
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i16>(&[2, 2, 2], &[0, 1, 2, 3, 0, 1, 2, 3]);
    test.add_input::<i64>(&[1, 1], &[1]);
    test.add_input::<i16>(&[1, 2, 2], &[4, 5, 6, 7]);
    test.add_output::<i16>(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7]);
    test.run();
}

// ScatterNDOpTest.ScatterND_batched_index_int64
#[test]
fn scatter_nd_batched_index_int64() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i64>(&[2, 2], &[2, 3, 2, 3]);
    test.add_input::<i64>(&[2, 1, 2], &[0, 0, 0, 1]);
    test.add_input::<i64>(&[2, 1], &[0, 1]);
    test.add_output::<i64>(&[2, 2], &[0, 1, 2, 3]);
    test.run();
}

// ScatterNDOpTest.ScatterND_batched_index_bool_int64
#[test]
fn scatter_nd_batched_index_bool_int64() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<bool>(&[2, 2], &[false, true, false, true]);
    test.add_input::<i64>(&[2, 1, 2], &[0, 0, 0, 1]);
    test.add_input::<bool>(&[2, 1], &[true, false]);
    test.add_output::<bool>(&[2, 2], &[true, false, false, true]);
    test.run();
}

// ScatterNDOpTest.ScatterND_sliced_index_int64
#[test]
fn scatter_nd_sliced_index_int64() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i64>(&[2, 2], &[0, 0, 0, 0]);
    test.add_input::<i64>(&[2, 1, 1], &[1, 0]);
    test.add_input::<i64>(&[2, 1, 2], &[2, 3, 0, 1]);
    test.add_output::<i64>(&[2, 2], &[0, 1, 2, 3]);
    test.run();
}

// ScatterNDOpTest.ScatterND_batched_3tensor_int64
#[test]
fn scatter_nd_batched_3tensor_int64() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<u32>(&[2, 2, 2], &[0, 0, 0, 0, 0, 0, 0, 0]);
    test.add_input::<i64>(&[2, 2, 2], &[0, 1, 1, 0, 0, 0, 1, 1]);
    test.add_input::<u32>(&[2, 2, 2], &[2, 3, 4, 5, 0, 1, 6, 7]);
    test.add_output::<u32>(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7]);
    test.run();
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<u32>(&[2, 2, 2], &[0, 0, 2, 0, 4, 0, 0, 7]);
    test.add_input::<i64>(&[2, 2, 3], &[0, 0, -1, -1, 0, -1, 0, 1, -1, 1, -1, 0]);
    test.add_input::<u32>(&[2, 2], &[1, 5, 3, 6]);
    test.add_output::<u32>(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7]);
    test.run();
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<i64>(&[2, 2, 2], &[1, 0, 0, 0, 0, 0, 0, 0]);
    test.add_input::<i64>(&[2, 1, 1], &[1, 0]);
    test.add_input::<i64>(&[2, 1, 2, 2], &[4, 5, 6, 7, 0, 1, 2, 3]);
    test.add_output::<i64>(&[2, 2, 2], &[0, 1, 2, 3, 4, 5, 6, 7]);
    test.run();
}

// ScatterNDOpTest.ScatterND_18_add
#[test]
fn scatter_nd_18_add() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_attribute_string("reduction", "add");
    test.add_input::<f32>(
        &[2, 2, 3],
        &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1],
    );
    test.add_input::<i64>(&[3, 1], &[0, 1, 0]);
    test.add_input::<f32>(
        &[3, 2, 3],
        &[
            2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0,
            16384.0, 32768.0, 65536.0, 131072.0, 262144.0,
        ],
    );
    test.add_output::<f32>(
        &[2, 2, 3],
        &[
            8194.1, 16388.1, 32776.1, 65552.1, 131104.1, 262208.1, 128.1, 256.1, 512.1, 1024.1,
            2048.1, 4096.1,
        ],
    );
    test.run();
}

// ScatterNDOpTest.ScatterND_18_mul
#[test]
fn scatter_nd_18_mul() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_attribute_string("reduction", "mul");
    test.add_input::<f32>(
        &[2, 2, 3],
        &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1],
    );
    test.add_input::<i64>(&[3, 1], &[0, 1, 0]);
    test.add_input::<f32>(
        &[3, 2, 3],
        &[
            2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0,
            16384.0, 32768.0, 65536.0, 131072.0, 262144.0,
        ],
    );
    test.add_output::<f32>(
        &[2, 2, 3],
        &[
            1638.4, 6553.6, 26214.4, 104857.6, 419430.4, 1677721.6, 12.8, 25.6, 51.2, 102.4, 204.8,
            409.6,
        ],
    );
    test.run();
}

// ScatterNDOpTest.ScatterND_18_mul_long_shape
#[test]
fn scatter_nd_18_mul_long_shape() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_attribute_string("reduction", "mul");
    test.add_input::<f32>(
        &[2, 2, 3, 1, 1, 1, 1],
        &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1],
    );
    test.add_input::<i64>(&[3, 1], &[0, 1, 0]);
    test.add_input::<f32>(
        &[3, 2, 3, 1, 1, 1, 1],
        &[
            2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0,
            16384.0, 32768.0, 65536.0, 131072.0, 262144.0,
        ],
    );
    test.add_output::<f32>(
        &[2, 2, 3, 1, 1, 1, 1],
        &[
            1638.4, 6553.6, 26214.4, 104857.6, 419430.4, 1677721.6, 12.8, 25.6, 51.2, 102.4, 204.8,
            409.6,
        ],
    );
    test.run();
}

// ScatterNDOpTest.ScatterND_18_min
#[test]
fn scatter_nd_18_min() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_attribute_string("reduction", "min");
    test.add_input::<f32>(
        &[2, 2, 3],
        &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1],
    );
    test.add_input::<i64>(&[3, 1], &[0, 1, 0]);
    test.add_input::<f32>(
        &[3, 2, 3],
        &[
            2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0,
            16384.0, 32768.0, 65536.0, 131072.0, 262144.0,
        ],
    );
    test.add_output::<f32>(
        &[2, 2, 3],
        &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1],
    );
    test.run();
}

// ScatterNDOpTest.ScatterND_18_max
#[test]
fn scatter_nd_18_max() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_attribute_string("reduction", "max");
    test.add_input::<f32>(
        &[2, 2, 3],
        &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1],
    );
    test.add_input::<i64>(&[3, 1], &[0, 1, 0]);
    test.add_input::<f32>(
        &[3, 2, 3],
        &[
            2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0,
            16384.0, 32768.0, 65536.0, 131072.0, 262144.0,
        ],
    );
    test.add_output::<f32>(
        &[2, 2, 3],
        &[
            8192.0, 16384.0, 32768.0, 65536.0, 131072.0, 262144.0, 128.0, 256.0, 512.0, 1024.0,
            2048.0, 4096.0,
        ],
    );
    test.run();
}

// ScatterNDOpTest.ScatterND_empty_indices
#[test]
fn scatter_nd_empty_indices() {
    let mut test = OpTester::with_opset("ScatterND", 11);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i64>(&[0, 1], &[]);
    test.add_input::<f32>(&[0, 3], &[]);
    test.add_output::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.run();
}

// The three tests below come with the original's fix between 1.29.0 and 1.31.1 (026 T338).

// ScatterNDOpTest.ScatterND_zero_index_depth_updates_entire_tensor
#[test]
fn scatter_nd_zero_index_depth_updates_entire_tensor() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i64>(&[1, 0], &[]);
    test.add_input::<f32>(&[1, 2, 3], &[10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);
    test.add_output::<f32>(&[2, 3], &[10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);
    test.run();
}

// ScatterNDOpTest.ScatterND_zero_index_depth_adds_multiple_updates
#[test]
fn scatter_nd_zero_index_depth_adds_multiple_updates() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_attribute_string("reduction", "add");
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<i64>(&[2, 0], &[]);
    test.add_input::<f32>(&[2, 2], &[10.0, 20.0, 100.0, 200.0]);
    test.add_output::<f32>(&[2], &[111.0, 222.0]);
    test.run();
}

// ScatterNDOpTest.ScatterND_nonempty_indices_reject_indexed_zero_dimension (fix between 1.29.0 and 1.31.1)
#[test]
fn scatter_nd_nonempty_indices_reject_indexed_zero_dimension() {
    let status = super::super::scatter::validate_scatter_nd(&[1, 0, 2], &[1, 2], &[1, 2]);
    let message =
        status.expect_err("an indexed zero dimension with indices is refused").to_string();
    assert!(
        message.contains("indices must be empty when an indexed data dimension has size 0"),
        "{message}"
    );
}

// ScatterNDOpTest.ScatterND_zero_index_depth_empty_data
#[test]
fn scatter_nd_zero_index_depth_empty_data() {
    let mut test = OpTester::with_opset("ScatterND", 18);
    test.add_input::<f32>(&[0, 3], &[]);
    test.add_input::<i64>(&[1, 0], &[]);
    test.add_input::<f32>(&[1, 0, 3], &[]);
    test.add_output::<f32>(&[0, 3], &[]);
    test.run();
}
