// Origin: 78812ff64aabf06f190636337901680b21af133a5c091501a19938139a657a43
//! The original's tests of `test/providers/cpu/nn/pool_op_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): GlobalMaxPool3D<MLFloat16>,
//! GlobalMaxPool<MLFloat16>.
//! Out with their execution provider (they run only on another provider of the original): AveragePool_11_1d_WebGpu,
//! AveragePool_19_ceil_count_include_pad_1d_WebGpu, AveragePool_22_1d_WebGpu,
//! AveragePool_CUDA_asymmetric_tail_pad_1d_fp16, GlobalAveragePool_22_CUDA, MaxPool_ZeroDilation_Dml,
//! MaxPool_ZeroStride_Dml.

use crate::tests::miri_sample::size;
use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester, dims};

fn max_pool_8_with_index_test(has_index: bool, storage_order: i64) {
    let mut test = OpTester::with_opset("MaxPool", 8);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[8, 8]);
    test.add_attribute_int("storage_order", storage_order);
    let x_vals: Vec<f32> = vec![
        0.19151945,
        0.62210876,
        0.43772775,
        0.7853586,
        0.77997583,
        0.2725926,
        0.27646425,
        0.8018722,
        0.95813936,
        0.87593263,
        0.35781726,
        0.5009951,
        0.6834629,
        0.71270204,
        0.37025076,
        0.5611962,
        0.50308317,
        0.013768449,
        0.7728266,
        0.8826412,
        0.364886,
        0.6153962,
        0.07538124,
        0.368824,
        0.9331401,
        0.65137815,
        0.39720258,
        0.78873014,
        0.31683612,
        0.56809866,
        0.8691274,
        0.4361734,
        0.8021476,
        0.14376682,
        0.70426095,
        0.7045813,
        0.21879211,
        0.92486763,
        0.44214076,
        0.90931594,
        0.059809223,
        0.18428709,
        0.04735528,
        0.6748809,
        0.59462476,
        0.5333102,
        0.043324064,
        0.5614331,
        0.32966843,
        0.5029668,
        0.11189432,
        0.6071937,
        0.5659447,
        0.006764062,
        0.6174417,
        0.9121229,
        0.7905241,
        0.99208146,
        0.95880175,
        0.7919641,
        0.28525096,
        0.62491673,
        0.4780938,
        0.19567518,
        0.38231745,
        0.053873684,
        0.4516484,
        0.98200476,
        0.1239427,
        0.1193809,
        0.73852307,
        0.58730364,
        0.47163254,
        0.10712682,
        0.22921857,
        0.89996517,
        0.41675353,
        0.53585166,
        0.0062085167,
        0.30064172,
        0.43689317,
        0.612149,
        0.91819805,
        0.62573665,
        0.7059976,
        0.14983371,
        0.7460634,
        0.831007,
        0.63372576,
        0.43830988,
        0.15257278,
        0.5684096,
        0.5282243,
        0.9514288,
        0.48035917,
        0.50255954,
        0.53687817,
        0.81920207,
        0.057115637,
        0.66942173,
        0.7671166,
        0.70811534,
        0.7968672,
        0.55776083,
        0.9658365,
        0.1471569,
        0.029647,
        0.59389347,
        0.1140657,
        0.95080984,
        0.3257074,
        0.19361869,
        0.45781165,
        0.9204026,
        0.87906915,
        0.25261575,
        0.34800878,
        0.18258873,
        0.90179604,
        0.7065282,
        0.72665846,
        0.90008783,
        0.7791638,
        0.5991548,
        0.29112524,
        0.15139526,
        0.33517465,
        0.65755177,
        0.07334255,
        0.055006396,
        0.3231948,
        0.5904818,
        0.8538986,
        0.28706244,
        0.17306723,
        0.13402121,
        0.9946538,
        0.17949787,
        0.3175468,
        0.5682914,
        0.009348574,
        0.9006486,
        0.97724146,
        0.55689466,
        0.084773846,
        0.33300248,
        0.72842866,
        0.14243537,
        0.55246896,
        0.27304325,
        0.9744951,
        0.6677869,
        0.2556533,
        0.1083115,
        0.77618074,
        0.782478,
        0.7616039,
        0.91440314,
        0.6586228,
        0.5683676,
        0.20175569,
        0.69829637,
        0.9521954,
        0.88996327,
        0.99356735,
        0.81870353,
        0.54512215,
        0.45125407,
        0.89055717,
        0.9732648,
        0.5934113,
        0.3660745,
        0.3230947,
        0.87142324,
        0.21563406,
        0.7349452,
        0.3656191,
        0.8016026,
        0.7827356,
        0.7013554,
        0.62277657,
        0.49368265,
        0.8405377,
        0.712097,
        0.443909,
        0.03103486,
        0.36323977,
        0.7307218,
        0.47556657,
        0.34441698,
        0.6408804,
        0.12620533,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 8, 8];
    let expected_dims: Vec<i64> = vec![1, 3, 1, 1];
    let expected_vals: Vec<f32> = vec![0.99208146, 0.98200476, 0.9946538];
    let expected_indices_row: Vec<i64> = vec![57, 67, 136];
    let expected_indices_col: Vec<i64> = vec![15, 88, 129];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    if has_index {
        if storage_order == 0 {
            test.add_output::<i64>(&dims(&expected_dims), &expected_indices_row);
        } else {
            test.add_output::<i64>(&dims(&expected_dims), &expected_indices_col);
        }
    }
    test.run();
}

fn max_pool1_d_8_with_index_test(storage_order: i64) {
    let mut test = OpTester::with_opset("MaxPool", 8);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    test.add_attribute_int("storage_order", storage_order);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let x_dims: Vec<i64> = vec![1, 2, 4];
    let expected_dims: Vec<i64> = vec![1, 2, 2];
    let expected_vals: Vec<f32> = vec![2.0, 4.0, 6.0, 8.0];
    let expected_indices: Vec<i64> = vec![1, 3, 5, 7];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.add_output::<i64>(&dims(&expected_dims), &expected_indices);
    test.run();
}

fn max_pool1_d_12_with_index_test_int8(storage_order: i64) {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    test.add_attribute_int("storage_order", storage_order);
    let x_vals: Vec<i8> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let x_dims: Vec<i64> = vec![1, 2, 4];
    let expected_dims: Vec<i64> = vec![1, 2, 2];
    let expected_vals: Vec<i8> = vec![2, 4, 6, 8];
    let expected_indices: Vec<i64> = vec![1, 3, 5, 7];
    test.add_input::<i8>(&dims(&x_dims), &x_vals);
    test.add_output::<i8>(&dims(&expected_dims), &expected_vals);
    test.add_output::<i64>(&dims(&expected_dims), &expected_indices);
    test.run();
}

fn max_pool1_d_12_with_index_test_uint8(storage_order: i64) {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    test.add_attribute_int("storage_order", storage_order);
    let x_vals: Vec<u8> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let x_dims: Vec<i64> = vec![1, 2, 4];
    let expected_dims: Vec<i64> = vec![1, 2, 2];
    let expected_vals: Vec<u8> = vec![2, 4, 6, 8];
    let expected_indices: Vec<i64> = vec![1, 3, 5, 7];
    test.add_input::<u8>(&dims(&x_dims), &x_vals);
    test.add_output::<u8>(&dims(&expected_dims), &expected_vals);
    test.add_output::<i64>(&dims(&expected_dims), &expected_indices);
    test.run();
}

fn max_pool1_d_12_with_index_test_int8_lowest_value(storage_order: i64) {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    test.add_attribute_int("storage_order", storage_order);
    let x_vals: Vec<i8> = vec![-128, -128, -128, -128];
    let x_dims: Vec<i64> = vec![1, 1, 4];
    let expected_dims: Vec<i64> = vec![1, 1, 2];
    let expected_vals: Vec<i8> = vec![-128, -128];
    let expected_indices: Vec<i64> = vec![0, 2];
    test.add_input::<i8>(&dims(&x_dims), &x_vals);
    test.add_output::<i8>(&dims(&expected_dims), &expected_vals);
    test.add_output::<i64>(&dims(&expected_dims), &expected_indices);
    test.run();
}

fn max_pool1_d_12_with_index_test_uint8_lowest_value(storage_order: i64) {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    test.add_attribute_int("storage_order", storage_order);
    let x_vals: Vec<u8> = vec![0, 0, 0, 0];
    let x_dims: Vec<i64> = vec![1, 1, 4];
    let expected_dims: Vec<i64> = vec![1, 1, 2];
    let expected_vals: Vec<u8> = vec![0, 0];
    let expected_indices: Vec<i64> = vec![0, 2];
    test.add_input::<u8>(&dims(&x_dims), &x_vals);
    test.add_output::<u8>(&dims(&expected_dims), &expected_vals);
    test.add_output::<i64>(&dims(&expected_dims), &expected_indices);
    test.run();
}

// PoolTest.MaxPool
#[test]
fn max_pool() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[8, 8]);
    let x_vals: Vec<f32> = vec![
        0.19151945,
        0.62210876,
        0.43772775,
        0.7853586,
        0.77997583,
        0.2725926,
        0.27646425,
        0.8018722,
        0.95813936,
        0.87593263,
        0.35781726,
        0.5009951,
        0.6834629,
        0.71270204,
        0.37025076,
        0.5611962,
        0.50308317,
        0.013768449,
        0.7728266,
        0.8826412,
        0.364886,
        0.6153962,
        0.07538124,
        0.368824,
        0.9331401,
        0.65137815,
        0.39720258,
        0.78873014,
        0.31683612,
        0.56809866,
        0.8691274,
        0.4361734,
        0.8021476,
        0.14376682,
        0.70426095,
        0.7045813,
        0.21879211,
        0.92486763,
        0.44214076,
        0.90931594,
        0.059809223,
        0.18428709,
        0.04735528,
        0.6748809,
        0.59462476,
        0.5333102,
        0.043324064,
        0.5614331,
        0.32966843,
        0.5029668,
        0.11189432,
        0.6071937,
        0.5659447,
        0.006764062,
        0.6174417,
        0.9121229,
        0.7905241,
        0.99208146,
        0.95880175,
        0.7919641,
        0.28525096,
        0.62491673,
        0.4780938,
        0.19567518,
        0.38231745,
        0.053873684,
        0.4516484,
        0.98200476,
        0.1239427,
        0.1193809,
        0.73852307,
        0.58730364,
        0.47163254,
        0.10712682,
        0.22921857,
        0.89996517,
        0.41675353,
        0.53585166,
        0.0062085167,
        0.30064172,
        0.43689317,
        0.612149,
        0.91819805,
        0.62573665,
        0.7059976,
        0.14983371,
        0.7460634,
        0.831007,
        0.63372576,
        0.43830988,
        0.15257278,
        0.5684096,
        0.5282243,
        0.9514288,
        0.48035917,
        0.50255954,
        0.53687817,
        0.81920207,
        0.057115637,
        0.66942173,
        0.7671166,
        0.70811534,
        0.7968672,
        0.55776083,
        0.9658365,
        0.1471569,
        0.029647,
        0.59389347,
        0.1140657,
        0.95080984,
        0.3257074,
        0.19361869,
        0.45781165,
        0.9204026,
        0.87906915,
        0.25261575,
        0.34800878,
        0.18258873,
        0.90179604,
        0.7065282,
        0.72665846,
        0.90008783,
        0.7791638,
        0.5991548,
        0.29112524,
        0.15139526,
        0.33517465,
        0.65755177,
        0.07334255,
        0.055006396,
        0.3231948,
        0.5904818,
        0.8538986,
        0.28706244,
        0.17306723,
        0.13402121,
        0.9946538,
        0.17949787,
        0.3175468,
        0.5682914,
        0.009348574,
        0.9006486,
        0.97724146,
        0.55689466,
        0.084773846,
        0.33300248,
        0.72842866,
        0.14243537,
        0.55246896,
        0.27304325,
        0.9744951,
        0.6677869,
        0.2556533,
        0.1083115,
        0.77618074,
        0.782478,
        0.7616039,
        0.91440314,
        0.6586228,
        0.5683676,
        0.20175569,
        0.69829637,
        0.9521954,
        0.88996327,
        0.99356735,
        0.81870353,
        0.54512215,
        0.45125407,
        0.89055717,
        0.9732648,
        0.5934113,
        0.3660745,
        0.3230947,
        0.87142324,
        0.21563406,
        0.7349452,
        0.3656191,
        0.8016026,
        0.7827356,
        0.7013554,
        0.62277657,
        0.49368265,
        0.8405377,
        0.712097,
        0.443909,
        0.03103486,
        0.36323977,
        0.7307218,
        0.47556657,
        0.34441698,
        0.6408804,
        0.12620533,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 8, 8];
    let expected_dims: Vec<i64> = vec![1, 3, 1, 1];
    let expected_vals: Vec<f32> = vec![0.99208146, 0.98200476, 0.9946538];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_8_With_Index
#[test]
fn max_pool_8_with_index() {
    max_pool_8_with_index_test(false, 0);
    max_pool_8_with_index_test(true, 0);
    max_pool_8_with_index_test(true, 1);
}

// PoolTest.MaxPool1D_case1
#[test]
fn max_pool1_d_case1() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let x_dims: Vec<i64> = vec![1, 2, 4];
    let expected_dims: Vec<i64> = vec![1, 2, 2];
    let expected_vals: Vec<f32> = vec![2.0, 4.0, 6.0, 8.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool1D_case2
#[test]
fn max_pool1_d_case2() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_string("auto_pad", "VALID");
    test.add_attribute_ints("strides", &[1]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0];
    let x_dims: Vec<i64> = vec![1, 1, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 4];
    let expected_vals: Vec<f32> = vec![2.0, 3.0, 4.0, 5.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool1D_case3
#[test]
fn max_pool1_d_case3() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1]);
    test.add_attribute_ints("pads", &[0, 1]);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0];
    let x_dims: Vec<i64> = vec![1, 1, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 5];
    let expected_vals: Vec<f32> = vec![2.0, 3.0, 4.0, 5.0, 5.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool1D_8_With_Index
#[test]
fn max_pool1_d_8_with_index() {
    max_pool1_d_8_with_index_test(0);
    max_pool1_d_8_with_index_test(1);
}

// PoolTest.MaxPool1D_12_With_Index_8bits
#[test]
fn max_pool1_d_12_with_index_8bits() {
    max_pool1_d_12_with_index_test_int8(0);
    max_pool1_d_12_with_index_test_int8(1);
    max_pool1_d_12_with_index_test_uint8(0);
    max_pool1_d_12_with_index_test_uint8(1);
}

// PoolTest.MaxPool1D_12_With_Index_8bits_LowestValue
#[test]
fn max_pool1_d_12_with_index_8bits_lowest_value() {
    max_pool1_d_12_with_index_test_int8_lowest_value(0);
    max_pool1_d_12_with_index_test_int8_lowest_value(1);
    max_pool1_d_12_with_index_test_uint8_lowest_value(0);
    max_pool1_d_12_with_index_test_uint8_lowest_value(1);
}

// PoolTest.MaxPool2D_uint8
#[test]
fn max_pool2_d_uint8() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_ints("kernel_shape", &[5, 5]);
    test.add_attribute_ints("pads", &[2, 2, 2, 2]);
    let output_shape: Vec<i64> = vec![1, 1, 5, 5];
    let output: Vec<u8> = vec![
        13, 14, 15, 15, 15, 18, 19, 20, 20, 20, 23, 24, 25, 25, 25, 23, 24, 25, 25, 25, 23, 24, 25,
        25, 25,
    ];
    test.add_input::<u8>(
        &[1, 1, 5, 5],
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25,
        ],
    );
    test.add_output::<u8>(&dims(&output_shape), &output);
    test.run();
}

// PoolTest.MaxPool_10_Dilation_1d
#[test]
fn max_pool_10_dilation_1d() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[3]);
    test.add_attribute_ints("dilations", &[3]);
    let x_vals: Vec<f32> = vec![1.0, 3.0, 2.0, 4.0, -1.0, -3.0, -2.0, -4.0, -6.0, -5.0, -4.0, -2.0];
    let x_dims: Vec<i64> = vec![1, 1, 12];
    let expected_dims: Vec<i64> = vec![1, 1, 6];
    let expected_vals: Vec<f32> = vec![4.0, 3.0, 2.0, 4.0, -1.0, -2.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_DefaultDilations
#[test]
fn max_pool_default_dilations() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_dims: Vec<i64> = vec![1, 3, 3];
    let x_vals: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let expected_dims: Vec<i64> = vec![1, 3, 2];
    let expected_vals: Vec<f32> = vec![1.0, 2.0, 4.0, 5.0, 7.0, 8.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_DefaultDilations_int8
#[test]
fn max_pool_default_dilations_int8() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_dims: Vec<i64> = vec![1, 3, 3];
    let x_vals: Vec<i8> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8];
    let expected_dims: Vec<i64> = vec![1, 3, 2];
    let expected_vals: Vec<i8> = vec![1, 2, 4, 5, 7, 8];
    test.add_input::<i8>(&dims(&x_dims), &x_vals);
    test.add_output::<i8>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_DefaultDilations_uint8
#[test]
fn max_pool_default_dilations_uint8() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_dims: Vec<i64> = vec![1, 3, 3];
    let x_vals: Vec<u8> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8];
    let expected_dims: Vec<i64> = vec![1, 3, 2];
    let expected_vals: Vec<u8> = vec![1, 2, 4, 5, 7, 8];
    test.add_input::<u8>(&dims(&x_dims), &x_vals);
    test.add_output::<u8>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_10_DilationPadding_1d
#[test]
fn max_pool_10_dilation_padding_1d() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1]);
    test.add_attribute_ints("pads", &[1, 1]);
    test.add_attribute_ints("kernel_shape", &[3]);
    test.add_attribute_ints("dilations", &[3]);
    let x_vals: Vec<f32> = vec![1.0, 3.0, 2.0, 4.0, -1.0, -3.0, -2.0, -4.0, -6.0, -5.0, -4.0, -2.0];
    let x_dims: Vec<i64> = vec![1, 1, 12];
    let expected_dims: Vec<i64> = vec![1, 1, 8];
    let expected_vals: Vec<f32> = vec![2.0, 4.0, 3.0, 2.0, 4.0, -1.0, -2.0, -2.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_10_Dilation_2d
#[test]
fn max_pool_10_dilation_2d() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[2, 2]);
    let x_vals: Vec<f32> = vec![
        1.0, 3.0, 2.0, 4.0, -1.0, 5.0, 7.0, 6.0, 8.0, -2.0, 9.0, 11.0, 1.0e1, 12.0, -3.0, 13.0,
        15.0, 14.0, 16.0, -4.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 3];
    let expected_vals: Vec<f32> = vec![1.0e1, 12.0, 1.0e1, 14.0, 16.0, 14.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_10_Dilation_2d_int8
#[test]
fn max_pool_10_dilation_2d_int8() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[2, 2]);
    let x_vals: Vec<i8> =
        vec![1, 3, 2, 4, -1, 5, 7, 6, 8, -2, 9, 11, 10, 12, -3, 13, 15, 14, 16, -4];
    let x_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 3];
    let expected_vals: Vec<i8> = vec![10, 12, 10, 14, 16, 14];
    test.add_input::<i8>(&dims(&x_dims), &x_vals);
    test.add_output::<i8>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_10_DilationPadding_2d
#[test]
fn max_pool_10_dilation_padding_2d() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[2, 2]);
    let x_vals: Vec<f32> = vec![
        1.0, 3.0, 2.0, 4.0, -1.0, 5.0, 7.0, 6.0, 8.0, -2.0, 9.0, 11.0, 1.0e1, 12.0, -3.0, 13.0,
        15.0, 14.0, 16.0, -4.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_vals: Vec<f32> = vec![
        7.0, 6.0, 8.0, 6.0, 8.0, 11.0, 1.0e1, 12.0, 1.0e1, 12.0, 15.0, 14.0, 16.0, 14.0, 16.0,
        11.0, 1.0e1, 12.0, 1.0e1, 12.0,
    ];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_DilationPadding_1d_Indices
#[test]
fn max_pool_dilation_padding_1d_indices() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1]);
    test.add_attribute_ints("pads", &[1, 1]);
    test.add_attribute_ints("kernel_shape", &[2]);
    test.add_attribute_ints("dilations", &[2]);
    let x_vals: Vec<f32> = vec![1.0, 9.0, 2.0, 8.0, 3.0, 7.0, 4.0, 6.0, 5.0];
    let x_dims: Vec<i64> = vec![1, 1, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 9];
    let expected_vals: Vec<f32> = vec![9.0, 2.0, 9.0, 3.0, 8.0, 4.0, 7.0, 5.0, 6.0];
    let expected_indices: Vec<i64> = vec![1, 2, 1, 4, 3, 6, 5, 8, 7];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.add_output::<i64>(&dims(&expected_dims), &expected_indices);
    test.run();
}

// PoolTest.MaxPool_DilationPadding_2d_Indices
#[test]
fn max_pool_dilation_padding_2d_indices() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[2, 2]);
    let x_vals: Vec<f32> = vec![
        1.0, 9.0, 2.0, 8.0, 3.0, 7.0, 4.0, 6.0, 5.0, 1.0e1, 15.0, 11.0, 14.0, 12.0, 13.0, 2.0e1,
        16.0, 19.0, 17.0, 18.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 4, 5];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(
        &dims(&expected_dims),
        &[
            4.0, 7.0, 5.0, 1.0e1, 5.0, 11.0, 15.0, 12.0, 14.0, 12.0, 16.0, 2.0e1, 17.0, 19.0, 17.0,
            11.0, 15.0, 12.0, 14.0, 12.0,
        ],
    );
    test.add_output::<i64>(
        &dims(&expected_dims),
        &[6, 5, 8, 9, 8, 11, 10, 13, 12, 13, 16, 15, 18, 17, 18, 11, 10, 13, 12, 13],
    );
    test.run();
}

// PoolTest.MaxPool_DilationPadding_1d_EmptyWindow
#[test]
fn max_pool_dilation_padding_1d_empty_window() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1]);
    test.add_attribute_ints("pads", &[1, 1]);
    test.add_attribute_ints("kernel_shape", &[2]);
    test.add_attribute_ints("dilations", &[2]);
    let x_vals: Vec<f32> = vec![42.0];
    let x_dims: Vec<i64> = vec![1, 1, 1];
    let expected_dims: Vec<i64> = vec![1, 1, 1];
    let expected_vals: Vec<f32> = vec![f32::MIN];
    let expected_indices: Vec<i64> = vec![-1];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.add_output::<i64>(&dims(&expected_dims), &expected_indices);
    test.run();
}

// PoolTest.MaxPool_10_Dilation_Ceil0_2d
#[test]
fn max_pool_10_dilation_ceil0_2d() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[2, 2]);
    let x_vals: Vec<f32> = vec![
        1.0, 3.0, 2.0, 4.0, -1.0, 5.0, 7.0, 6.0, 8.0, -2.0, 9.0, 11.0, 1.0e1, 12.0, -3.0, 13.0,
        15.0, 14.0, 16.0, -4.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 1, 3];
    let expected_vals: Vec<f32> = vec![1.0e1, 12.0, 1.0e1];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_12_Dilation_Ceil0_2d_int8
#[test]
fn max_pool_12_dilation_ceil0_2d_int8() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[2, 2]);
    let x_vals: Vec<i8> =
        vec![1, 3, 2, 4, -1, 5, 7, 6, 8, -2, 9, 11, 10, 12, -3, 13, 15, 14, 16, -4];
    let x_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 1, 3];
    let expected_vals: Vec<i8> = vec![10, 12, 10];
    test.add_input::<i8>(&dims(&x_dims), &x_vals);
    test.add_output::<i8>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_10_Dilation_Ceil1_2d
#[test]
fn max_pool_10_dilation_ceil1_2d() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[2, 2]);
    test.add_attribute_int("ceil_mode", 1);
    let x_vals: Vec<f32> = vec![
        1.0, 3.0, 2.0, 4.0, -1.0, 5.0, 7.0, 6.0, 8.0, -2.0, 9.0, 11.0, 1.0e1, 12.0, -3.0, 13.0,
        15.0, 14.0, 16.0, -4.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 3];
    let expected_vals: Vec<f32> = vec![1.0e1, 12.0, 1.0e1, 1.0e1, 12.0, 1.0e1];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_10_DilationPadding_3d
#[test]
fn max_pool_10_dilation_padding_3d() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1, 1]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[2, 2, 2]);
    test.add_attribute_ints("dilations", &[2, 2, 2]);
    let x_vals: Vec<f32> = vec![
        1.0, 3.0, 2.0, 4.0, -1.0, 5.0, 7.0, 6.0, 8.0, -2.0, 9.0, 11.0, 1.0e1, 12.0, -3.0, 13.0,
        15.0, 14.0, 16.0, -4.0, 1.0, 3.0, 2.0, 4.0, -1.0, 5.0, 7.0, 6.0, 8.0, -2.0, 9.0, 11.0,
        1.0e1, 12.0, -3.0, 13.0, 15.0, 14.0, 16.0, -4.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 2, 4, 5];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 4, 5];
    let expected_vals: Vec<f32> = vec![
        7.0, 6.0, 8.0, 6.0, 8.0, 11.0, 1.0e1, 12.0, 1.0e1, 12.0, 15.0, 14.0, 16.0, 14.0, 16.0,
        11.0, 1.0e1, 12.0, 1.0e1, 12.0, 7.0, 6.0, 8.0, 6.0, 8.0, 11.0, 1.0e1, 12.0, 1.0e1, 12.0,
        15.0, 14.0, 16.0, 14.0, 16.0, 11.0, 1.0e1, 12.0, 1.0e1, 12.0,
    ];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.GlobalMaxPool<float>
#[test]
fn global_max_pool_f32() {
    let mut test = OpTester::with_opset("GlobalMaxPool", ORIGINAL_DEFAULT_OPSET);
    let x_vals: Vec<f32> = vec![
        0.19151945,
        0.62210876,
        0.43772775,
        0.7853586,
        0.77997583,
        0.2725926,
        0.27646425,
        0.8018722,
        0.95813936,
        0.87593263,
        0.35781726,
        0.5009951,
        0.6834629,
        0.71270204,
        0.37025076,
        0.5611962,
        0.50308317,
        0.013768449,
        0.7728266,
        0.8826412,
        0.364886,
        0.6153962,
        0.07538124,
        0.368824,
        0.9331401,
        0.65137815,
        0.39720258,
        0.78873014,
        0.31683612,
        0.56809866,
        0.8691274,
        0.4361734,
        0.8021476,
        0.14376682,
        0.70426095,
        0.7045813,
        0.21879211,
        0.92486763,
        0.44214076,
        0.90931594,
        0.059809223,
        0.18428709,
        0.04735528,
        0.6748809,
        0.59462476,
        0.5333102,
        0.043324064,
        0.5614331,
        0.32966843,
        0.5029668,
        0.11189432,
        0.6071937,
        0.5659447,
        0.006764062,
        0.6174417,
        0.9121229,
        0.7905241,
        0.99208146,
        0.95880175,
        0.7919641,
        0.28525096,
        0.62491673,
        0.4780938,
        0.19567518,
        0.38231745,
        0.053873684,
        0.4516484,
        0.98200476,
        0.1239427,
        0.1193809,
        0.73852307,
        0.58730364,
        0.47163254,
        0.10712682,
        0.22921857,
        0.89996517,
        0.41675353,
        0.53585166,
        0.0062085167,
        0.30064172,
        0.43689317,
        0.612149,
        0.91819805,
        0.62573665,
        0.7059976,
        0.14983371,
        0.7460634,
        0.831007,
        0.63372576,
        0.43830988,
        0.15257278,
        0.5684096,
        0.5282243,
        0.9514288,
        0.48035917,
        0.50255954,
        0.53687817,
        0.81920207,
        0.057115637,
        0.66942173,
        0.7671166,
        0.70811534,
        0.7968672,
        0.55776083,
        0.9658365,
        0.1471569,
        0.029647,
        0.59389347,
        0.1140657,
        0.95080984,
        0.3257074,
        0.19361869,
        0.45781165,
        0.9204026,
        0.87906915,
        0.25261575,
        0.34800878,
        0.18258873,
        0.90179604,
        0.7065282,
        0.72665846,
        0.90008783,
        0.7791638,
        0.5991548,
        0.29112524,
        0.15139526,
        0.33517465,
        0.65755177,
        0.07334255,
        0.055006396,
        0.3231948,
        0.5904818,
        0.8538986,
        0.28706244,
        0.17306723,
        0.13402121,
        0.9946538,
        0.17949787,
        0.3175468,
        0.5682914,
        0.009348574,
        0.9006486,
        0.97724146,
        0.55689466,
        0.084773846,
        0.33300248,
        0.72842866,
        0.14243537,
        0.55246896,
        0.27304325,
        0.9744951,
        0.6677869,
        0.2556533,
        0.1083115,
        0.77618074,
        0.782478,
        0.7616039,
        0.91440314,
        0.6586228,
        0.5683676,
        0.20175569,
        0.69829637,
        0.9521954,
        0.88996327,
        0.99356735,
        0.81870353,
        0.54512215,
        0.45125407,
        0.89055717,
        0.9732648,
        0.5934113,
        0.3660745,
        0.3230947,
        0.87142324,
        0.21563406,
        0.7349452,
        0.3656191,
        0.8016026,
        0.7827356,
        0.7013554,
        0.62277657,
        0.49368265,
        0.8405377,
        0.712097,
        0.443909,
        0.03103486,
        0.36323977,
        0.7307218,
        0.47556657,
        0.34441698,
        0.6408804,
        0.12620533,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 8, 8];
    let expected_dims: Vec<i64> = vec![1, 3, 1, 1];
    let expected_vals: Vec<f32> = vec![0.99208146, 0.98200476, 0.9946538];
    {
        test.add_input::<f32>(&dims(&x_dims), &x_vals);
        test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    }
    test.run();
}

// PoolTest.GlobalMaxPool3D<float>
#[test]
fn global_max_pool3_d_f32() {
    let mut test = OpTester::with_opset("GlobalMaxPool", ORIGINAL_DEFAULT_OPSET);
    let x_vals: Vec<f32> = vec![
        0.19151945,
        0.62210876,
        0.43772775,
        0.7853586,
        0.77997583,
        0.2725926,
        0.27646425,
        0.8018722,
        0.95813936,
        0.87593263,
        0.35781726,
        0.5009951,
        0.6834629,
        0.71270204,
        0.37025076,
        0.5611962,
        0.50308317,
        0.013768449,
        0.7728266,
        0.8826412,
        0.364886,
        0.6153962,
        0.07538124,
        0.368824,
        0.9331401,
        0.65137815,
        0.39720258,
        0.78873014,
        0.31683612,
        0.56809866,
        0.8691274,
        0.4361734,
        0.8021476,
        0.14376682,
        0.70426095,
        0.7045813,
        0.21879211,
        0.92486763,
        0.44214076,
        0.90931594,
        0.059809223,
        0.18428709,
        0.04735528,
        0.6748809,
        0.59462476,
        0.5333102,
        0.043324064,
        0.5614331,
        0.32966843,
        0.5029668,
        0.11189432,
        0.6071937,
        0.5659447,
        0.006764062,
        0.6174417,
        0.9121229,
        0.7905241,
        0.99208146,
        0.95880175,
        0.7919641,
        0.28525096,
        0.62491673,
        0.4780938,
        0.19567518,
        0.38231745,
        0.053873684,
        0.4516484,
        0.98200476,
        0.1239427,
        0.1193809,
        0.73852307,
        0.58730364,
        0.47163254,
        0.10712682,
        0.22921857,
        0.89996517,
        0.41675353,
        0.53585166,
        0.0062085167,
        0.30064172,
        0.43689317,
        0.612149,
        0.91819805,
        0.62573665,
        0.7059976,
        0.14983371,
        0.7460634,
        0.831007,
        0.63372576,
        0.43830988,
        0.15257278,
        0.5684096,
        0.5282243,
        0.9514288,
        0.48035917,
        0.50255954,
        0.53687817,
        0.81920207,
        0.057115637,
        0.66942173,
        0.7671166,
        0.70811534,
        0.7968672,
        0.55776083,
        0.9658365,
        0.1471569,
        0.029647,
        0.59389347,
        0.1140657,
        0.95080984,
        0.3257074,
        0.19361869,
        0.45781165,
        0.9204026,
        0.87906915,
        0.25261575,
        0.34800878,
        0.18258873,
        0.90179604,
        0.7065282,
        0.72665846,
        0.90008783,
        0.7791638,
        0.5991548,
        0.29112524,
        0.15139526,
        0.33517465,
        0.65755177,
        0.07334255,
        0.055006396,
        0.3231948,
        0.5904818,
        0.8538986,
        0.28706244,
        0.17306723,
        0.13402121,
        0.9946538,
        0.17949787,
        0.3175468,
        0.5682914,
        0.009348574,
        0.9006486,
        0.97724146,
        0.55689466,
        0.084773846,
        0.33300248,
        0.72842866,
        0.14243537,
        0.55246896,
        0.27304325,
        0.9744951,
        0.6677869,
        0.2556533,
        0.1083115,
        0.77618074,
        0.782478,
        0.7616039,
        0.91440314,
        0.6586228,
        0.5683676,
        0.20175569,
        0.69829637,
        0.9521954,
        0.88996327,
        0.99356735,
        0.81870353,
        0.54512215,
        0.45125407,
        0.89055717,
        0.9732648,
        0.5934113,
        0.3660745,
        0.3230947,
        0.87142324,
        0.21563406,
        0.7349452,
        0.3656191,
        0.8016026,
        0.7827356,
        0.7013554,
        0.62277657,
        0.49368265,
        0.8405377,
        0.712097,
        0.443909,
        0.03103486,
        0.36323977,
        0.7307218,
        0.47556657,
        0.34441698,
        0.6408804,
        0.12620533,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 8, 4, 2];
    let expected_dims: Vec<i64> = vec![1, 3, 1, 1, 1];
    let expected_vals: Vec<f32> = vec![0.99208146, 0.98200476, 0.9946538];
    {
        test.add_input::<f32>(&dims(&x_dims), &x_vals);
        test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    }
    test.run();
}

// PoolTest.AveragePool
#[test]
fn average_pool() {
    let mut test = OpTester::with_opset("AveragePool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[8, 8]);
    let x_vals: Vec<f32> = vec![
        0.33373824,
        0.8794042,
        0.3374591,
        0.6666342,
        0.44255537,
        0.6473854,
        0.7674617,
        0.8822642,
        0.8852233,
        0.74537235,
        0.28183615,
        0.8706393,
        0.54067343,
        0.02016347,
        0.8047969,
        0.6037391,
        0.6242085,
        0.1570247,
        0.1958108,
        0.7122685,
        0.069079764,
        0.5234334,
        0.90918875,
        0.43196732,
        0.8100792,
        0.10371053,
        0.38888285,
        0.27514228,
        0.26704237,
        0.043063167,
        0.36913928,
        0.86866415,
        0.6307396,
        0.7112566,
        0.25298962,
        0.51318693,
        0.1101656,
        0.20159587,
        0.43771353,
        0.7566957,
        0.10168475,
        0.7238786,
        0.49610367,
        0.9173188,
        0.6056748,
        0.25059298,
        0.47559878,
        0.9045036,
        0.47253013,
        0.8506938,
        0.13940208,
        0.9848987,
        0.6715511,
        0.89435595,
        0.4005271,
        0.08806429,
        0.89357316,
        0.34537053,
        0.80905384,
        0.19269757,
        0.039515063,
        0.027226323,
        0.8117656,
        0.7711597,
        0.8593373,
        0.20363913,
        0.784265,
        0.2919533,
        0.5064214,
        0.7418627,
        0.106910326,
        0.58937365,
        0.2143797,
        0.1563717,
        0.1684667,
        0.75288576,
        0.58468854,
        0.9133154,
        0.6781021,
        0.2114184,
        0.057695765,
        0.49993178,
        0.23098247,
        0.051755227,
        0.6969341,
        0.47234175,
        0.11310867,
        0.61846507,
        0.8968352,
        0.6077945,
        0.30745926,
        0.07904506,
        0.048881494,
        0.24833322,
        0.9844339,
        0.4520559,
        0.26799047,
        0.7592705,
        0.37819114,
        0.30964234,
        0.8839467,
        0.0934458,
        0.3795694,
        0.09841523,
        0.6000676,
        0.79505444,
        0.45938218,
        0.5537488,
        0.38861555,
        0.4074041,
        0.3861264,
        0.8916414,
        0.21732183,
        0.67114514,
        0.57690823,
        0.98652756,
        0.038407076,
        0.15738566,
        0.09340689,
        0.92881066,
        0.16059239,
        0.8247162,
        0.42274156,
        0.98716563,
        0.9476591,
        0.9242128,
        0.99876344,
        0.32882997,
        0.0118709495,
        0.9840998,
        0.093656115,
        0.33463314,
        0.6386845,
        0.9860018,
        0.46728227,
        0.95296997,
        0.15891512,
        0.71751845,
        0.024524977,
        0.821739,
        0.14411452,
        0.45218998,
        0.4429024,
        0.99319893,
        0.8507111,
        0.13051295,
        0.07811085,
        0.9432978,
        0.030969098,
        0.21649039,
        0.9491125,
        0.5731317,
        0.5927709,
        0.76538134,
        0.5627019,
        0.0110110445,
        0.7299127,
        0.39000693,
        0.08533949,
        0.43255582,
        0.8431127,
        0.5303983,
        0.6451488,
        0.1648157,
        0.35921016,
        0.03678304,
        0.5699883,
        0.5847001,
        0.9650962,
        0.90538925,
        0.29333085,
        0.26150775,
        0.48302537,
        0.56429,
        0.2096144,
        0.37418732,
        0.4921485,
        0.78272694,
        0.28503814,
        0.4663805,
        0.19889277,
        0.20202897,
        0.31835556,
        0.45287284,
        0.28159228,
        0.8201424,
        0.496336,
        0.4668784,
        0.7405545,
        0.4019171,
        0.21238187,
        0.46927348,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 8, 8];
    let expected_dims: Vec<i64> = vec![1, 3, 1, 1];
    let expected_vals: Vec<f32> = vec![0.5146896, 0.48510233, 0.47569427];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_IncludePadPixel
#[test]
fn average_pool_include_pad_pixel() {
    let mut test = OpTester::with_opset("AveragePool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> =
        vec![0.3337, 0.8794, 0.3375, 0.6666, 0.4426, 0.6474, 0.7675, 0.8823, 0.8852];
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    let expected_dims: Vec<i64> = vec![1, 1, 4, 4];
    let expected_vals: Vec<f32> = vec![
        0.0834, 0.3033, 0.3042, 0.0844, 0.2501, 0.5806, 0.5767, 0.2462, 0.3585, 0.6897, 0.7144,
        0.3832, 0.1919, 0.4124, 0.4419, 0.2213,
    ];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// PoolTest.AveragePool_CountIncludePad_AsymmetricPads
#[test]
fn average_pool_count_include_pad_asymmetric_pads() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let x_dims: Vec<i64> = vec![1, 1, 2, 2];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 2];
    let expected_vals: Vec<f32> = vec![1.0, 0.5, 0.5, 0.25];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool3D_CountIncludePad_AsymmetricPads
#[test]
fn average_pool3_d_count_include_pad_asymmetric_pads() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 1, 1, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2, 2]);
    test.add_attribute_int("count_include_pad", 1);
    let x3d_vals: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    let x3d_dims: Vec<i64> = vec![1, 1, 2, 2, 2];
    let expected3d_dims: Vec<i64> = vec![1, 1, 2, 2, 1];
    let expected3d_vals: Vec<f32> = vec![1.0, 0.5, 0.5, 0.25];
    test.add_input::<f32>(&dims(&x3d_dims), &x3d_vals);
    test.add_output::<f32>(&dims(&expected3d_dims), &expected3d_vals);
    test.run();
}

// PoolTest.AveragePool_DefaultStrides
#[test]
fn average_pool_default_strides() {
    let mut test = OpTester::with_opset("AveragePool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_vals: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let x_dims: Vec<i64> = vec![1, 3, 3];
    let expected_dims: Vec<i64> = vec![1, 3, 2];
    let expected_vals: Vec<f32> = vec![0.5, 1.5, 3.5, 4.5, 6.5, 7.5];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_10_ceil1_2d
#[test]
fn average_pool_10_ceil1_2d() {
    let mut test = OpTester::with_opset("AveragePool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_int("ceil_mode", 1);
    let x_vals: Vec<f32> = vec![
        1.0, 3.0, 2.0, 4.0, 5.0, 7.0, 6.0, 8.0, 9.0, 11.0, 1.0e1, 12.0, 13.0, 15.0, 14.0, 16.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 4];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 3];
    let expected_vals: Vec<f32> = vec![4.0, 4.5, 5.0, 14.0, 14.5, 15.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_19_dilation_2d
#[test]
fn average_pool_19_dilation_2d() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("dilations", &[2, 2]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_int("ceil_mode", 1);
    let x_vals: Vec<f32> = vec![
        1.0, 3.0, 2.0, 4.0, 5.0, 7.0, 6.0, 8.0, 9.0, 11.0, 1.0e1, 12.0, 13.0, 15.0, 14.0, 16.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 4];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 2];
    let expected_vals: Vec<f32> = vec![5.5, 7.5, 9.5, 11.5];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_19_ceil_count_include_pad_1d
#[test]
fn average_pool_19_ceil_count_include_pad_1d() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3]);
    test.add_attribute_ints("pads", &[3, 3]);
    test.add_attribute_ints("kernel_shape", &[7]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![
        2.0903, 4.6493, 1.632, -3.2051, 4.6975, 4.7296, 3.3653, -1.5815, -2.3832, 0.9628, -1.5899,
        -2.682, 5.7529, 7.7346, -0.891, -2.0151, 0.1313, -0.5374,
    ];
    let x_dims: Vec<i64> = vec![1, 2, 9];
    let expected_dims: Vec<i64> = vec![1, 2, 4];
    let expected_vals: Vec<f32> = vec![
        0.73807144,
        2.5655572,
        0.8032287,
        -0.09990001,
        0.34911433,
        1.0389,
        1.4536142,
        -0.40353334,
    ];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_asymmetric_tail_pad_1d
#[test]
fn average_pool_cuda_asymmetric_tail_pad_1d() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3]);
    test.add_attribute_ints("pads", &[0, 3]);
    test.add_attribute_ints("kernel_shape", &[7]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let x_dims: Vec<i64> = vec![1, 1, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 3];
    let expected_vals: Vec<f32> = vec![4.0, 5.5714283, 4.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_asymmetric_tail_pad_1d_exclude_pad
#[test]
fn average_pool_cuda_asymmetric_tail_pad_1d_exclude_pad() {
    let mut test = OpTester::with_opset("AveragePool", 18);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3]);
    test.add_attribute_ints("pads", &[0, 3]);
    test.add_attribute_ints("kernel_shape", &[7]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 0);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let x_dims: Vec<i64> = vec![1, 1, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 3];
    let expected_vals: Vec<f32> = vec![4.0, 6.5, 8.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_asymmetric_tail_pad_2d
#[test]
fn average_pool_cuda_asymmetric_tail_pad_2d() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3, 3]);
    test.add_attribute_ints("pads", &[0, 0, 3, 3]);
    test.add_attribute_ints("kernel_shape", &[7, 7]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 1);
    let mut x_vals: Vec<f32> = vec![0.0; 81];
    for (i, value) in x_vals.iter_mut().enumerate().take(81) {
        *value = i as f32 + 1.0;
    }
    let x_dims: Vec<i64> = vec![1, 1, 9, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> =
        vec![31.0, 28.714287, 17.5, 45.857143, 41.142857, 24.642859, 33.5, 29.785715, 17.75];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_asymmetric_tail_pad_2d_exclude_pad
#[test]
fn average_pool_cuda_asymmetric_tail_pad_2d_exclude_pad() {
    let mut test = OpTester::with_opset("AveragePool", 18);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3, 3]);
    test.add_attribute_ints("pads", &[0, 0, 3, 3]);
    test.add_attribute_ints("kernel_shape", &[7, 7]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 0);
    let mut x_vals: Vec<f32> = vec![0.0; 81];
    for (i, value) in x_vals.iter_mut().enumerate().take(81) {
        *value = i as f32 + 1.0;
    }
    let x_dims: Vec<i64> = vec![1, 1, 9, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> = vec![31.0, 33.5, 35.0, 53.5, 56.0, 57.5, 67.0, 69.5, 71.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_same_upper_asymmetric_1d
#[test]
fn average_pool_cuda_same_upper_asymmetric_1d() {
    let mut test = OpTester::with_opset("AveragePool", 18);
    test.add_attribute_string("auto_pad", "SAME_UPPER");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("kernel_shape", &[3]);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1];
    let x_dims: Vec<i64> = vec![1, 1, 10];
    let expected_dims: Vec<i64> = vec![1, 1, 5];
    let expected_vals: Vec<f32> = vec![2.0, 4.0, 6.0, 8.0, 6.3333335];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_symmetric_pad_regression_1d
#[test]
fn average_pool_cuda_symmetric_pad_regression_1d() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3]);
    test.add_attribute_ints("pads", &[3, 3]);
    test.add_attribute_ints("kernel_shape", &[7]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let x_dims: Vec<i64> = vec![1, 1, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 4];
    let expected_vals: Vec<f32> = vec![1.4285715, 4.0, 5.5714283, 4.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_CUDA_asymmetric_tail_pad_1d
#[test]
fn max_pool_cuda_asymmetric_tail_pad_1d() {
    let mut test = OpTester::with_opset("MaxPool", 12);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3]);
    test.add_attribute_ints("pads", &[0, 3]);
    test.add_attribute_ints("kernel_shape", &[7]);
    test.add_attribute_int("ceil_mode", 1);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let x_dims: Vec<i64> = vec![1, 1, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 3];
    let expected_vals: Vec<f32> = vec![7.0, 9.0, 9.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_symmetric_pad_dilation_1d
#[test]
fn average_pool_cuda_symmetric_pad_dilation_1d() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1]);
    test.add_attribute_ints("pads", &[2, 2]);
    test.add_attribute_ints("kernel_shape", &[3]);
    test.add_attribute_ints("dilations", &[2]);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let x_dims: Vec<i64> = vec![1, 1, 9];
    let expected_dims: Vec<i64> = vec![1, 1, 9];
    let expected_vals: Vec<f32> =
        vec![1.3333334, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 4.6666665, 5.3333335];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_CUDA_same_lower_asymmetric_1d
#[test]
fn average_pool_cuda_same_lower_asymmetric_1d() {
    let mut test = OpTester::with_opset("AveragePool", 19);
    test.add_attribute_string("auto_pad", "SAME_LOWER");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("kernel_shape", &[3]);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1];
    let x_dims: Vec<i64> = vec![1, 1, 10];
    let expected_dims: Vec<i64> = vec![1, 1, 5];
    let expected_vals: Vec<f32> = vec![1.0, 3.0, 5.0, 7.0, 9.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_18_ceil_count_include_pad_1d
#[test]
fn average_pool_18_ceil_count_include_pad_1d() {
    let mut test = OpTester::with_opset("AveragePool", 18);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[3]);
    test.add_attribute_ints("pads", &[3, 3]);
    test.add_attribute_ints("kernel_shape", &[7]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![
        2.0903, 4.6493, 1.632, -3.2051, 4.6975, 4.7296, 3.3653, -1.5815, -2.3832, 0.9628, -1.5899,
        -2.682, 5.7529, 7.7346, -0.891, -2.0151, 0.1313, -0.5374,
    ];
    let x_dims: Vec<i64> = vec![1, 2, 9];
    let expected_dims: Vec<i64> = vec![1, 2, 4];
    let expected_vals: Vec<f32> = vec![
        0.73807144,
        2.5655572,
        0.8032287,
        -0.09990001,
        0.34911433,
        1.0389,
        1.4536142,
        -0.40353334,
    ];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_18_ceil_count_include_pad_2d
#[test]
fn average_pool_18_ceil_count_include_pad_2d() {
    let mut test = OpTester::with_opset("AveragePool", 18);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2, 2]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 1);
    let x_vals: Vec<f32> = vec![
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 4];
    let expected_dims: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> =
        vec![1.5555556, 3.3333333, 2.0, 6.3333335, 11.0, 6.0, 4.5, 7.5, 4.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_18_ceil_count_include_pad_3d
#[test]
fn average_pool_18_ceil_count_include_pad_3d() {
    let mut test = OpTester::with_opset("AveragePool", 18);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2, 2, 2]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[3, 3, 3]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 1);
    let mut x_vals: Vec<f32> = vec![0.0; 27];
    for (i, value) in x_vals.iter_mut().enumerate().take(27) {
        *value = i as f32 + 1.0;
    }
    let x_dims: Vec<i64> = vec![1, 1, 3, 3, 3];
    let expected_dims: Vec<i64> = vec![1, 1, 2, 2, 2];
    let expected_vals: Vec<f32> =
        vec![2.2222223, 2.5185184, 3.1111112, 3.4074075, 4.888889, 5.185185, 5.7777777, 6.074074];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.AveragePool_18_ceil_count_exclude_pad_2d
#[test]
fn average_pool_18_ceil_count_exclude_pad_2d() {
    let mut test = OpTester::with_opset("AveragePool", 18);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2, 2]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("count_include_pad", 0);
    let x_vals: Vec<f32> = vec![
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
    ];
    let x_dims: Vec<i64> = vec![1, 1, 4, 4];
    let expected_dims: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> = vec![3.5, 5.0, 6.0, 9.5, 11.0, 12.0, 13.5, 15.0, 16.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.GlobalAveragePool
#[test]
fn global_average_pool() {
    let mut test = OpTester::with_opset("GlobalAveragePool", ORIGINAL_DEFAULT_OPSET);
    let x_vals: Vec<f32> = vec![
        0.33373824,
        0.8794042,
        0.3374591,
        0.6666342,
        0.44255537,
        0.6473854,
        0.7674617,
        0.8822642,
        0.8852233,
        0.74537235,
        0.28183615,
        0.8706393,
        0.54067343,
        0.02016347,
        0.8047969,
        0.6037391,
        0.6242085,
        0.1570247,
        0.1958108,
        0.7122685,
        0.069079764,
        0.5234334,
        0.90918875,
        0.43196732,
        0.8100792,
        0.10371053,
        0.38888285,
        0.27514228,
        0.26704237,
        0.043063167,
        0.36913928,
        0.86866415,
        0.6307396,
        0.7112566,
        0.25298962,
        0.51318693,
        0.1101656,
        0.20159587,
        0.43771353,
        0.7566957,
        0.10168475,
        0.7238786,
        0.49610367,
        0.9173188,
        0.6056748,
        0.25059298,
        0.47559878,
        0.9045036,
        0.47253013,
        0.8506938,
        0.13940208,
        0.9848987,
        0.6715511,
        0.89435595,
        0.4005271,
        0.08806429,
        0.89357316,
        0.34537053,
        0.80905384,
        0.19269757,
        0.039515063,
        0.027226323,
        0.8117656,
        0.7711597,
        0.8593373,
        0.20363913,
        0.784265,
        0.2919533,
        0.5064214,
        0.7418627,
        0.106910326,
        0.58937365,
        0.2143797,
        0.1563717,
        0.1684667,
        0.75288576,
        0.58468854,
        0.9133154,
        0.6781021,
        0.2114184,
        0.057695765,
        0.49993178,
        0.23098247,
        0.051755227,
        0.6969341,
        0.47234175,
        0.11310867,
        0.61846507,
        0.8968352,
        0.6077945,
        0.30745926,
        0.07904506,
        0.048881494,
        0.24833322,
        0.9844339,
        0.4520559,
        0.26799047,
        0.7592705,
        0.37819114,
        0.30964234,
        0.8839467,
        0.0934458,
        0.3795694,
        0.09841523,
        0.6000676,
        0.79505444,
        0.45938218,
        0.5537488,
        0.38861555,
        0.4074041,
        0.3861264,
        0.8916414,
        0.21732183,
        0.67114514,
        0.57690823,
        0.98652756,
        0.038407076,
        0.15738566,
        0.09340689,
        0.92881066,
        0.16059239,
        0.8247162,
        0.42274156,
        0.98716563,
        0.9476591,
        0.9242128,
        0.99876344,
        0.32882997,
        0.0118709495,
        0.9840998,
        0.093656115,
        0.33463314,
        0.6386845,
        0.9860018,
        0.46728227,
        0.95296997,
        0.15891512,
        0.71751845,
        0.024524977,
        0.821739,
        0.14411452,
        0.45218998,
        0.4429024,
        0.99319893,
        0.8507111,
        0.13051295,
        0.07811085,
        0.9432978,
        0.030969098,
        0.21649039,
        0.9491125,
        0.5731317,
        0.5927709,
        0.76538134,
        0.5627019,
        0.0110110445,
        0.7299127,
        0.39000693,
        0.08533949,
        0.43255582,
        0.8431127,
        0.5303983,
        0.6451488,
        0.1648157,
        0.35921016,
        0.03678304,
        0.5699883,
        0.5847001,
        0.9650962,
        0.90538925,
        0.29333085,
        0.26150775,
        0.48302537,
        0.56429,
        0.2096144,
        0.37418732,
        0.4921485,
        0.78272694,
        0.28503814,
        0.4663805,
        0.19889277,
        0.20202897,
        0.31835556,
        0.45287284,
        0.28159228,
        0.8201424,
        0.496336,
        0.4668784,
        0.7405545,
        0.4019171,
        0.21238187,
        0.46927348,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 8, 8];
    let expected_dims: Vec<i64> = vec![1, 3, 1, 1];
    let expected_vals: Vec<f32> = vec![0.5146896, 0.48510233, 0.47569427];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.GlobalAveragePool_Large_128
#[test]
fn global_average_pool_large_128() {
    let mut test = OpTester::with_opset("GlobalAveragePool", ORIGINAL_DEFAULT_OPSET);
    // A plane of 128 by 128, 16 by 16 under Miri.
    let side = size(128, 16);
    let x_vals: Vec<f32> = vec![271_828.0 / 100_000.0; side * side];
    let x_dims: Vec<i64> = vec![1, 1, side as i64, side as i64];
    let expected_dims: Vec<i64> = vec![1, 1, 1, 1];
    let expected_vals: Vec<f32> = vec![271_828.0 / 100_000.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.set_output_rel_err(0.001f32 as f64)
        .set_output_abs_err(0.01f32 as f64)
        .add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.GlobalAveragePool_Large_256
#[test]
fn global_average_pool_large_256() {
    let mut test = OpTester::with_opset("GlobalAveragePool", ORIGINAL_DEFAULT_OPSET);
    // A plane of 256 by 256, 32 by 32 under Miri.
    let side = size(256, 32);
    let x_vals: Vec<f32> = vec![314_159.0 / 100_000.0; side * side];
    let x_dims: Vec<i64> = vec![1, 1, side as i64, side as i64];
    let expected_dims: Vec<i64> = vec![1, 1, 1, 1];
    let expected_vals: Vec<f32> = vec![314_159.0 / 100_000.0];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.set_output_rel_err(0.001f32 as f64)
        .set_output_abs_err(0.01f32 as f64)
        .add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.LpPool
#[test]
fn lp_pool() {
    let mut test = OpTester::with_opset("LpPool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    let x_vals: Vec<f32> = vec![
        0.6884586,
        0.8835647,
        0.7825416,
        0.30004936,
        0.8066387,
        0.45208505,
        0.59895915,
        0.4597113,
        0.8161862,
        0.76672626,
        0.84019804,
        0.5832971,
        0.70885867,
        0.47282937,
        0.4992315,
        0.250411,
        0.38814119,
        0.5173989,
        0.6571924,
        0.73250985,
        0.10206781,
        0.21793938,
        0.061604347,
        0.47599214,
        0.7375366,
        0.96898866,
        0.4474094,
        0.43232605,
        0.64891785,
        0.7014541,
        0.10763957,
        0.8111984,
        0.72526926,
        0.7497208,
        0.3340204,
        0.87611294,
        0.66912055,
        0.8718964,
        0.97123784,
        0.116209164,
        0.024901956,
        0.7521408,
        0.86554116,
        0.015474069,
        0.51260114,
        0.4531542,
        0.19255736,
        0.98408544,
        0.14754637,
        0.5499097,
        0.903382,
        0.29058814,
        0.33750665,
        0.32322797,
        0.073468804,
        0.39915898,
        0.903037,
        0.08329075,
        0.20850213,
        0.05971308,
        0.48103055,
        0.087783016,
        0.29520074,
        0.21534583,
        0.40492335,
        0.7175214,
        0.87262017,
        0.52278894,
        0.43519175,
        0.019317519,
        0.84678024,
        0.52198863,
        0.24285609,
        0.20035073,
        0.83279824,
        0.18934874,
        0.91727585,
        0.65835744,
        0.847429,
        0.8142632,
        0.036692314,
        0.13226658,
        0.35708624,
        0.47451928,
        0.82188696,
        0.24545458,
        0.106553346,
        0.7913452,
        0.5453706,
        0.3979628,
        0.4918095,
        0.12978181,
        0.3647604,
        0.30855426,
        0.8999582,
        0.41595817,
        0.6753076,
        0.8294721,
        0.20648423,
        0.64016926,
        0.20317255,
        0.61657465,
        0.29081124,
        0.26665223,
        0.33934698,
        0.25399807,
        0.79101485,
        0.9401793,
        0.8278801,
        0.46095973,
        0.6316551,
        0.13428435,
        0.5830489,
        0.43108964,
        0.07026043,
        0.5185097,
        0.25507623,
        0.58883923,
        0.13979454,
        0.8168102,
        0.50614214,
        0.7805385,
        0.7089186,
        0.77520293,
        0.3336439,
        0.2182963,
        0.79486114,
        0.44059378,
        0.5108671,
        0.059619002,
        0.62600327,
        0.831237,
        0.77526397,
        0.480137,
        0.98830426,
        0.5461161,
        0.054508742,
        0.06787396,
        0.3347984,
        0.083531044,
        0.14193317,
        0.62124884,
        0.4215276,
        0.34943038,
        0.6452287,
        0.1509897,
        0.7897172,
        0.596488,
        0.37751243,
        0.27671632,
        0.55823034,
        0.9918634,
        0.8135615,
        0.7959882,
        0.5672951,
        0.47741464,
        0.35102496,
        0.6810965,
        0.74583703,
        0.68119293,
        0.8808489,
        0.52995646,
        0.08723981,
        0.41419286,
        0.5393129,
        0.23079841,
        0.54807764,
        0.37506005,
        0.3628396,
        0.07888033,
        0.95263445,
        0.41051447,
        0.8201938,
        0.4604322,
        0.3603973,
        0.56723094,
        0.6858656,
        0.7147782,
        0.77213526,
        0.62349206,
        0.7632234,
        0.87710935,
        0.09630901,
        0.21554203,
        0.25447124,
        0.5802733,
        0.3754499,
        0.7171369,
        0.2995398,
        0.93128437,
        0.011751591,
        0.07255985,
        0.8791846,
        0.029552678,
        0.8891266,
        0.032955196,
        0.23701806,
        0.5436299,
        0.47161087,
        0.13113734,
        0.9832786,
        0.5719169,
        0.7398638,
        0.28372324,
        0.18242438,
        0.5222705,
        0.88018924,
        0.5303479,
        0.30227503,
        0.021251777,
        0.76706016,
        0.6664378,
        0.5887668,
        0.38170126,
        0.069761075,
        0.1300023,
        0.3799968,
        0.92774105,
        0.29701033,
        0.2885017,
        0.6447553,
        0.48262432,
        0.025499908,
        0.84597796,
        0.13548127,
        0.59001064,
        0.7866196,
        0.8087874,
        0.8509694,
        0.8646359,
        0.9816544,
        0.70422035,
        0.4063292,
        0.42307162,
        0.41035753,
        0.74625206,
        0.25194818,
        0.37852308,
        0.7043213,
        0.07145038,
        0.9066277,
        0.03337198,
        0.65407705,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 9, 9];
    let expected_dims: Vec<i64> = vec![1, 3, 7, 7];
    let expected_vals: Vec<f32> = vec![
        2.116592, 1.9042642, 1.5751386, 1.4826388, 1.5885931, 1.716545, 1.8440125, 1.9269058,
        1.7515289, 1.5131627, 1.5648597, 1.7481331, 1.836226, 1.8987787, 2.0567346, 1.7989484,
        1.4767549, 1.4329503, 1.958561, 2.0552983, 2.033829, 2.1123726, 1.9154638, 1.8470758,
        1.7075582, 2.0650856, 1.8786256, 1.6601849, 2.083814, 1.9302913, 1.7651937, 1.3319483,
        1.6723839, 1.6038172, 1.2811046, 1.7076962, 1.8572235, 1.9256408, 1.5551244, 1.394433,
        1.4710251, 1.2723798, 1.5805213, 1.7864919, 1.9965717, 1.6089824, 1.6536226, 1.7216442,
        1.6427504, 1.2622217, 1.3339007, 1.5921476, 1.4477854, 1.5451828, 1.7485627, 1.9603283,
        1.5874155, 1.1749971, 1.5267566, 1.3757905, 1.4901282, 1.6068877, 1.7605991, 1.7780806,
        1.4416727, 1.6808939, 1.4773738, 1.5793166, 1.5747465, 1.6349069, 1.8485732, 1.4251554,
        1.7163873, 1.7315288, 1.9817506, 1.7880076, 1.7050146, 1.557622, 1.2333823, 1.5207541,
        1.6104618, 1.951842, 1.8223953, 1.8038734, 1.5670049, 1.2572111, 1.3791523, 1.3418225,
        1.621003, 1.8650168, 2.1098208, 1.5974785, 1.3397329, 1.4355057, 1.3628947, 1.5581946,
        1.9369973, 2.0405407, 1.698343, 1.5347114, 1.1952572, 1.3653963, 1.5550618, 1.6876084,
        1.8127885, 1.8130189, 1.6180311, 1.2502912, 1.7129987, 1.6241955, 1.8485906, 1.6104696,
        1.8547912, 1.7072041, 1.6555716, 1.7225859, 1.41284, 1.4920855, 1.4759903, 1.5659612,
        1.6642398, 1.9113871, 1.9744716, 1.5460154, 1.3158885, 1.2653215, 1.6348876, 1.738815,
        1.8604984, 1.751006, 1.4989808, 1.3538862, 1.4081638, 1.7571075, 1.9259833, 1.9354615,
        2.1322348, 1.9475458, 1.7524667, 1.3199116, 1.871657, 1.9475261, 1.8482059, 1.9523605,
        2.0444071, 1.8444844, 1.6809545,
    ];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.LpPoolCeilMode
#[test]
fn lp_pool_ceil_mode() {
    let mut test = OpTester::with_opset("LpPool", 18);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("kernel_shape", &[3]);
    test.add_attribute_int("ceil_mode", 1);
    test.add_attribute_int("p", 1);
    test.add_input::<f32>(&[1, 1, 4], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[1, 1, 2], &[6.0, 7.0]);
    test.run();
}

// PoolTest.GlobalLpPool
#[test]
fn global_lp_pool() {
    let mut test = OpTester::with_opset("GlobalLpPool", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("p", 3);
    let x_vals: Vec<f32> = vec![
        0.6884586,
        0.8835647,
        0.7825416,
        0.30004936,
        0.8066387,
        0.45208505,
        0.59895915,
        0.4597113,
        0.8161862,
        0.76672626,
        0.84019804,
        0.5832971,
        0.70885867,
        0.47282937,
        0.4992315,
        0.250411,
        0.38814119,
        0.5173989,
        0.6571924,
        0.73250985,
        0.10206781,
        0.21793938,
        0.061604347,
        0.47599214,
        0.7375366,
        0.96898866,
        0.4474094,
        0.43232605,
        0.64891785,
        0.7014541,
        0.10763957,
        0.8111984,
        0.72526926,
        0.7497208,
        0.3340204,
        0.87611294,
        0.66912055,
        0.8718964,
        0.97123784,
        0.116209164,
        0.024901956,
        0.7521408,
        0.86554116,
        0.015474069,
        0.51260114,
        0.4531542,
        0.19255736,
        0.98408544,
        0.14754637,
        0.5499097,
        0.903382,
        0.29058814,
        0.33750665,
        0.32322797,
        0.073468804,
        0.39915898,
        0.903037,
        0.08329075,
        0.20850213,
        0.05971308,
        0.48103055,
        0.087783016,
        0.29520074,
        0.21534583,
        0.40492335,
        0.7175214,
        0.87262017,
        0.52278894,
        0.43519175,
        0.019317519,
        0.84678024,
        0.52198863,
        0.24285609,
        0.20035073,
        0.83279824,
        0.18934874,
        0.91727585,
        0.65835744,
        0.847429,
        0.8142632,
        0.036692314,
        0.13226658,
        0.35708624,
        0.47451928,
        0.82188696,
        0.24545458,
        0.106553346,
        0.7913452,
        0.5453706,
        0.3979628,
        0.4918095,
        0.12978181,
        0.3647604,
        0.30855426,
        0.8999582,
        0.41595817,
        0.6753076,
        0.8294721,
        0.20648423,
        0.64016926,
        0.20317255,
        0.61657465,
        0.29081124,
        0.26665223,
        0.33934698,
        0.25399807,
        0.79101485,
        0.9401793,
        0.8278801,
        0.46095973,
        0.6316551,
        0.13428435,
        0.5830489,
        0.43108964,
        0.07026043,
        0.5185097,
        0.25507623,
        0.58883923,
        0.13979454,
        0.8168102,
        0.50614214,
        0.7805385,
        0.7089186,
        0.77520293,
        0.3336439,
        0.2182963,
        0.79486114,
        0.44059378,
        0.5108671,
        0.059619002,
        0.62600327,
        0.831237,
        0.77526397,
        0.480137,
        0.98830426,
        0.5461161,
        0.054508742,
        0.06787396,
        0.3347984,
        0.083531044,
        0.14193317,
        0.62124884,
        0.4215276,
        0.34943038,
        0.6452287,
        0.1509897,
        0.7897172,
        0.596488,
        0.37751243,
        0.27671632,
        0.55823034,
        0.9918634,
        0.8135615,
        0.7959882,
        0.5672951,
        0.47741464,
        0.35102496,
        0.6810965,
        0.74583703,
        0.68119293,
        0.8808489,
        0.52995646,
        0.08723981,
        0.41419286,
        0.5393129,
        0.23079841,
        0.54807764,
        0.37506005,
        0.3628396,
        0.07888033,
        0.95263445,
        0.41051447,
        0.8201938,
        0.4604322,
        0.3603973,
        0.56723094,
        0.6858656,
        0.7147782,
        0.77213526,
        0.62349206,
        0.7632234,
        0.87710935,
        0.09630901,
        0.21554203,
        0.25447124,
        0.5802733,
        0.3754499,
        0.7171369,
        0.2995398,
        0.93128437,
        0.011751591,
        0.07255985,
        0.8791846,
        0.029552678,
        0.8891266,
        0.032955196,
        0.23701806,
        0.5436299,
        0.47161087,
        0.13113734,
        0.9832786,
        0.5719169,
        0.7398638,
        0.28372324,
        0.18242438,
        0.5222705,
        0.88018924,
        0.5303479,
        0.30227503,
        0.021251777,
        0.76706016,
        0.6664378,
        0.5887668,
        0.38170126,
        0.069761075,
        0.1300023,
        0.3799968,
        0.92774105,
        0.29701033,
        0.2885017,
        0.6447553,
        0.48262432,
        0.025499908,
        0.84597796,
        0.13548127,
        0.59001064,
        0.7866196,
        0.8087874,
        0.8509694,
        0.8646359,
        0.9816544,
        0.70422035,
        0.4063292,
        0.42307162,
        0.41035753,
        0.74625206,
        0.25194818,
        0.37852308,
        0.7043213,
        0.07145038,
        0.9066277,
        0.03337198,
        0.65407705,
    ];
    let x_dims: Vec<i64> = vec![1, 3, 9, 9];
    let expected_dims: Vec<i64> = vec![1, 3, 1, 1];
    let expected_vals: Vec<f32> = vec![2.7576668, 2.6182244, 2.6822762];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPoolDimWithZeroForN
#[test]
fn max_pool_dim_with_zero_for_n() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2]);
    let x_vals: Vec<f32> = vec![];
    let x_dims: Vec<i64> = vec![0, 2, 4];
    let expected_dims: Vec<i64> = vec![0, 2, 2];
    let expected_vals: Vec<f32> = vec![];
    test.add_input::<f32>(&dims(&x_dims), &x_vals);
    test.add_output::<f32>(&dims(&expected_dims), &expected_vals);
    test.run();
}

// PoolTest.MaxPool_NegativePad (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn max_pool_negative_pad() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, -1]);
    test.add_attribute_ints("kernel_shape", &[1, 3]);
    test.add_input::<f32>(&[1, 1, 1, 4], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("Pad values must be non-negative");
}

// PoolTest.MaxPool_ZeroStride
#[test]
fn max_pool_zero_stride() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[0, 0]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All stride values must be positive");
}

// PoolTest.AveragePool_ZeroStride
#[test]
fn average_pool_zero_stride() {
    let mut test = OpTester::with_opset("AveragePool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[0, 0]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_int("count_include_pad", 0);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All stride values must be positive");
}

// PoolTest.LpPool_ZeroStride
#[test]
fn lp_pool_zero_stride() {
    let mut test = OpTester::with_opset("LpPool", 18);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[0, 0]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All stride values must be positive");
}

// PoolTest.MaxPool_ZeroDilation
#[test]
fn max_pool_zero_dilation() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_ints("dilations", &[0, 0]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All dilation values must be positive");
}

// PoolTest.MaxPool_PadsTooShort
#[test]
fn max_pool_pads_too_short() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("twice the kernel_shape rank");
}

// PoolTest.AveragePool_PadsTooShort
#[test]
fn average_pool_pads_too_short() {
    let mut test = OpTester::with_opset("AveragePool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_int("count_include_pad", 0);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("twice the kernel_shape rank");
}

// PoolTest.LpPool_PadsTooShort
#[test]
fn lp_pool_pads_too_short() {
    let mut test = OpTester::with_opset("LpPool", 18);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("twice the kernel_shape rank");
}

// PoolTest.LpPool_KernelRankMismatch
#[test]
fn lp_pool_kernel_rank_mismatch() {
    let mut test = OpTester::with_opset("LpPool", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    let x_vals: Vec<f32> = vec![1.0; 512];
    test.add_input::<f32>(&[1, 1, 8, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("input spatial rank");
}

// PoolTest.AveragePool_NegativeOutputDim
#[test]
fn average_pool_negative_output_dim() {
    let mut test = OpTester::with_opset("AveragePool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_int("count_include_pad", 0);
    let x_vals: Vec<f32> = vec![1.0; 1];
    test.add_input::<f32>(&[1, 1, 1, 1], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("output dimension is negative");
}

// PoolTest.MaxPool_PadsTooLong
#[test]
fn max_pool_pads_too_long() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("twice the kernel_shape rank");
}

// PoolTest.MaxPool_StridesLengthMismatch
#[test]
fn max_pool_strides_length_mismatch() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("Strides dimensions should match kernel shape");
}

// PoolTest.MaxPool_DilationsLengthMismatch
#[test]
fn max_pool_dilations_length_mismatch() {
    let mut test = OpTester::with_opset("MaxPool", 10);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_ints("dilations", &[1, 1, 1]);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("Dilations dimensions should match kernel shape");
}

// PoolTest.MaxPool_InputRankTooLow
#[test]
fn max_pool_input_rank_too_low() {
    let mut test = OpTester::with_opset("MaxPool", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    let x_vals: Vec<f32> = vec![1.0; 16];
    test.add_input::<f32>(&[4, 4], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("Input dimension cannot be less than 3");
}

// PoolTest.MaxPool_InvalidStorageOrder
#[test]
fn max_pool_invalid_storage_order() {
    let mut test = OpTester::with_opset("MaxPool", 8);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("kernel_shape", &[2, 2]);
    test.add_attribute_int("storage_order", 2);
    let x_vals: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x_vals);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("storage_order must be 0");
}

// PoolTest.LpPool1d
#[test]
fn lp_pool1d() {
    let kernel_sizes: [&[i64]; 2] = [&[2], &[3]];
    let strides: [&[i64]; 2] = [&[1], &[2]];
    let ys: [&[f32]; 4] =
        [&[2.2361, 3.6056, 5.0000], &[2.2361, 5.0000], &[3.7417, 5.3852], &[3.7417]];
    let y_sizes: [&[usize]; 4] = [&[1, 1, 3], &[1, 1, 2], &[1, 1, 2], &[1, 1, 1]];
    let mut y_count = 0;
    for kernel_size in kernel_sizes {
        for stride in strides {
            let mut test = OpTester::with_opset("LpPool", 18);
            test.add_attribute_string("auto_pad", "");
            test.add_attribute_int("p", 2);
            test.add_input::<f32>(&[1, 1, 4], &[1.0, 2.0, 3.0, 4.0]);
            test.add_attribute_ints("strides", stride);
            test.add_attribute_ints("kernel_shape", kernel_size);
            test.add_output::<f32>(y_sizes[y_count], ys[y_count]);
            test.run();
            y_count += 1;
        }
    }
}

// PoolTest.LpPool2d
#[test]
fn lp_pool2d() {
    let kernel_sizes: [&[i64]; 2] = [&[2, 2], &[3, 3]];
    let strides: [&[i64]; 2] = [&[1, 1], &[2, 2]];
    let ys: [&[f32]; 4] = [
        &[8.1240, 9.8995, 11.7473, 15.5563, 17.4929, 19.4422, 23.3666, 25.3377, 27.3130],
        &[8.1240, 11.7473, 23.3666, 27.3130],
        &[20.6398, 23.3024, 31.6544, 34.5109],
        &[20.6398],
    ];
    let y_sizes: [&[usize]; 4] = [&[1, 1, 3, 3], &[1, 1, 2, 2], &[1, 1, 2, 2], &[1, 1, 1, 1]];
    let mut y_count = 0;
    for kernel_size in kernel_sizes {
        for stride in strides {
            let mut test = OpTester::with_opset("LpPool", 18);
            test.add_attribute_string("auto_pad", "");
            test.add_attribute_int("p", 2);
            test.add_input::<f32>(
                &[1, 1, 4, 4],
                &[
                    1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0,
                    15.0, 16.0,
                ],
            );
            test.add_attribute_ints("strides", stride);
            test.add_attribute_ints("kernel_shape", kernel_size);
            test.add_output::<f32>(y_sizes[y_count], ys[y_count]);
            test.run();
            y_count += 1;
        }
    }
}
