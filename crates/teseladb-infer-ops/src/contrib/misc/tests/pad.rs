// Origin: f10acf8f972133a4972b6a37529a51fdc6e66be5aad7f390e2941f6aa963bf78
//! The original's tests of `test/providers/cpu/tensor/pad_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! Here only the run of `RunAllOpsetAllDomainPadTests` on the Pad of the contrib domain, which the original makes for
//! float alone, with the pads and the value as inputs and not weights (the original's only parameters outside its NNAPI
//! and CoreML builds); the runs at opsets 10, 11 and 13 go with the standard kernel (`tensor/layout/pad_tests.rs`), as
//! do the tests that run opset 19 or 18 only (wrap mode, axes) and every test that is not typed.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{ExpectResult, OpTester, dims};

macro_rules! run_all_opset_all_domain_pad_tests_f32 {
    ($input_dims:expr, $input:expr, $pads:expr, $value:expr, $output_dims:expr, $output:expr, $mode:expr, $expect:expr, $error_msg:expr) => {{
        let input_dims: &[i64] = $input_dims;
        let input: &[f32] = $input;
        let pads: &[i64] = $pads;
        let value: f32 = $value;
        let output_dims: &[i64] = $output_dims;
        let output: &[f32] = $output;
        let mode: &'static str = $mode;
        let expect: ExpectResult = $expect;
        let error_msg: &'static str = $error_msg;
        let mut test = OpTester::with_domain("Pad", 1, ONNX_DOMAIN_CONTRIB);
        if mode != "constant" {
            test.add_attribute_string("mode", mode);
        }
        test.add_input::<f32>(&dims(input_dims), input);
        test.add_input::<i64>(&[(pads.len() as usize)], pads);
        test.add_input::<f32>(&[1], &[value]);
        test.add_output::<f32>(&dims(output_dims), output);
        test.run_as(expect, error_msg);
    }};
}

// PadOpTest.Pad_Spec_Example<float>
#[test]
fn pad_spec_example_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
        &[0, 2, 0, 0],
        0.0,
        &[3, 4],
        &[0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 3.0, 4.0, 0.0, 0.0, 5.0, 6.0],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_1D<float>
#[test]
fn pad_constant_1_d_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2],
        &[1.0, 2.0],
        &[1, 2],
        123.0,
        &[5],
        &[123.0, 1.0, 2.0, 123.0, 123.0],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_1D_Zero<float>
#[test]
fn pad_constant_1_d_zero_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2],
        &[1.0, 2.0],
        &[0, 0],
        123.0,
        &[2],
        &[1.0, 2.0],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Reflect_1D<float>
#[test]
fn pad_reflect_1_d_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
        &[0, 1, 0, 1],
        0.0,
        &[3, 4],
        &[2.0, 1.0, 2.0, 1.0, 4.0, 3.0, 4.0, 3.0, 6.0, 5.0, 6.0, 5.0],
        "reflect",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Edge_1D<float>
#[test]
fn pad_edge_1_d_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
        &[0, 2, 0, 1],
        0.0,
        &[3, 5],
        &[1.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 3.0, 4.0, 4.0, 5.0, 5.0, 5.0, 6.0, 6.0],
        "edge",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_2D<float>
#[test]
fn pad_constant_2_d_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 2],
        &[11.0, 21.0, 12.0, 22.0],
        &[1, 2, 1, 2],
        123.0,
        &[4, 6],
        &[
            123.0, 123.0, 123.0, 123.0, 123.0, 123.0, 123.0, 123.0, 11.0, 21.0, 123.0, 123.0,
            123.0, 123.0, 12.0, 22.0, 123.0, 123.0, 123.0, 123.0, 123.0, 123.0, 123.0, 123.0
        ],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_2D_negative_pads_1<float>
#[test]
fn pad_constant_2_d_negative_pads_1_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 3],
        &[11.0, 21.0, 31.0, 12.0, 22.0, 32.0],
        &[1, 2, 1, -1],
        123.0,
        &[4, 4],
        &[
            123.0, 123.0, 123.0, 123.0, 123.0, 123.0, 11.0, 21.0, 123.0, 123.0, 12.0, 22.0, 123.0,
            123.0, 123.0, 123.0
        ],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_2D_negative_pads_2<float>
#[test]
fn pad_constant_2_d_negative_pads_2_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 3],
        &[11.0, 21.0, 31.0, 12.0, 22.0, 32.0],
        &[-1, 0, 0, 0],
        123.0,
        &[1, 3],
        &[12.0, 22.0, 32.0],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_3D_negative_pads<float>
#[test]
fn pad_constant_3_d_negative_pads_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[1, 1, 3],
        &[0.0, 1.0, 2.0],
        &[0, 0, -1, 0, 0, -1],
        0.0,
        &[1, 1, 1],
        &[1.0],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_3D_complex<float>
#[test]
fn pad_3_d_complex_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 2, 2],
        &[11.0, 12.0, 21.0, 22.0, 111.0, 112.0, 121.0, 122.0],
        &[1, 0, 0, -1, 0, 0],
        0.0,
        &[2, 2, 2],
        &[0.0, 0.0, 0.0, 0.0, 11.0, 12.0, 21.0, 22.0],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Edge_2D<float>
#[test]
fn pad_edge_2_d_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 3],
        &[11.0, 21.0, 31.0, 12.0, 22.0, 32.0],
        &[2, 2, 2, 2],
        0.0,
        &[6, 7],
        &[
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0,
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
            12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0
        ],
        "edge",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Edge_3D<float>
#[test]
fn pad_edge_3_d_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[1, 2, 3],
        &[11.0, 21.0, 31.0, 12.0, 22.0, 32.0],
        &[1, 2, 2, 1, 2, 2],
        0.0,
        &[3, 6, 7],
        &[
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0,
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
            12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0,
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
            12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0,
            11.0, 11.0, 11.0, 21.0, 31.0, 31.0, 31.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0,
            12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0, 12.0, 12.0, 12.0, 22.0, 32.0, 32.0, 32.0
        ],
        "edge",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Reflect_2D<float>
#[test]
fn pad_reflect_2_d_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 3],
        &[11.0, 21.0, 31.0, 12.0, 22.0, 32.0, 13.0, 23.0, 33.0],
        &[2, 2, 2, 2],
        0.0,
        &[7, 7],
        &[
            33.0, 23.0, 13.0, 23.0, 33.0, 23.0, 13.0, 32.0, 22.0, 12.0, 22.0, 32.0, 22.0, 12.0,
            31.0, 21.0, 11.0, 21.0, 31.0, 21.0, 11.0, 32.0, 22.0, 12.0, 22.0, 32.0, 22.0, 12.0,
            33.0, 23.0, 13.0, 23.0, 33.0, 23.0, 13.0, 32.0, 22.0, 12.0, 22.0, 32.0, 22.0, 12.0,
            31.0, 21.0, 11.0, 21.0, 31.0, 21.0, 11.0
        ],
        "reflect",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_3D_Inner_No_Padding<float>
#[test]
fn pad_constant_3_d_inner_no_padding_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 2, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        &[1, 1, 0, 1, 1, 0],
        31.0,
        &[5, 4, 5],
        &[
            31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0,
            31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 1.0, 2.0, 3.0, 4.0,
            5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0,
            31.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 31.0, 31.0, 31.0,
            31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0,
            28.0, 29.0, 3.0e1, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0,
            31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0, 31.0
        ],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Edge_3D_Inner_No_Padding<float>
#[test]
fn pad_edge_3_d_inner_no_padding_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 2, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        &[1, 1, 0, 1, 1, 0],
        0.0,
        &[5, 4, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 6.0, 7.0,
            8.0, 9.0, 1.0e1, 1.0, 2.0, 3.0, 4.0, 5.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0,
            1.0e1, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 11.0, 12.0, 13.0, 14.0,
            15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0,
            24.0, 25.0, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1, 26.0, 27.0,
            28.0, 29.0, 3.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0,
            27.0, 28.0, 29.0, 3.0e1, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        "edge",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Edge_3D_Last_Pad_Slice_Inner_No_Padding<float>
#[test]
fn pad_edge_3_d_last_pad_slice_inner_no_padding_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 2, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        &[1, -1, 0, 1, 1, 0],
        0.0,
        &[5, 2, 5],
        &[
            6.0, 7.0, 8.0, 9.0, 1.0e1, 6.0, 7.0, 8.0, 9.0, 1.0e1, 6.0, 7.0, 8.0, 9.0, 1.0e1, 6.0,
            7.0, 8.0, 9.0, 1.0e1, 16.0, 17.0, 18.0, 19.0, 2.0e1, 16.0, 17.0, 18.0, 19.0, 2.0e1,
            26.0, 27.0, 28.0, 29.0, 3.0e1, 26.0, 27.0, 28.0, 29.0, 3.0e1, 26.0, 27.0, 28.0, 29.0,
            3.0e1, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        "edge",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Edge_3D_Last_Slice_Inner_No_Padding<float>
#[test]
fn pad_edge_3_d_last_slice_inner_no_padding_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 3, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        &[1, -1, 0, 1, 0, 0],
        0.0,
        &[4, 2, 5],
        &[
            6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 6.0, 7.0, 8.0, 9.0, 1.0e1,
            11.0, 12.0, 13.0, 14.0, 15.0, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0,
            3.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        "edge",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Reflect_3D_Inner_No_Padding<float>
#[test]
fn pad_reflect_3_d_inner_no_padding_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[3, 2, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        &[1, 1, 0, 1, 1, 0],
        0.0,
        &[5, 4, 5],
        &[
            16.0, 17.0, 18.0, 19.0, 2.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0,
            2.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 1.0, 2.0, 3.0, 4.0,
            5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 1.0, 2.0, 3.0, 4.0, 5.0, 16.0, 17.0, 18.0, 19.0, 2.0e1,
            11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 11.0, 12.0, 13.0, 14.0,
            15.0, 26.0, 27.0, 28.0, 29.0, 3.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0,
            29.0, 3.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 11.0, 12.0,
            13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 11.0, 12.0, 13.0, 14.0, 15.0
        ],
        "reflect",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Reflect_3D_Last_Pad_Slice_Inner_No_Padding<float>
#[test]
fn pad_reflect_3_d_last_pad_slice_inner_no_padding_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 3, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        &[1, -1, 0, 1, 1, 0],
        0.0,
        &[4, 3, 5],
        &[
            21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1, 21.0, 22.0, 23.0, 24.0,
            25.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 6.0, 7.0, 8.0, 9.0,
            1.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1, 21.0, 22.0, 23.0,
            24.0, 25.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 6.0, 7.0, 8.0,
            9.0, 1.0e1
        ],
        "reflect",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Reflect_3D_Last_Slice_Inner_No_Padding<float>
#[test]
fn pad_reflect_3_d_last_slice_inner_no_padding_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 3, 5],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1
        ],
        &[1, -1, 0, 1, 0, 0],
        0.0,
        &[4, 2, 5],
        &[
            21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1, 6.0, 7.0, 8.0, 9.0, 1.0e1,
            11.0, 12.0, 13.0, 14.0, 15.0, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0,
            3.0e1, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0
        ],
        "reflect",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Constant_DimWithZeroInput<float>
#[test]
fn pad_constant_dim_with_zero_input_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[0],
        &[],
        &[1, 1],
        1.0,
        &[2],
        &[1.0, 1.0],
        "constant",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[0],
        &[],
        &[0, 0],
        1.0,
        &[0],
        &[],
        "constant",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[0],
        &[],
        &[-1, 1],
        1.0,
        &[0],
        &[],
        "constant",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 0],
        &[],
        &[1, 1, 1, 1],
        1.0,
        &[4, 2],
        &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        "constant",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[0, 2],
        &[],
        &[1, 1, 1, 1],
        1.0,
        &[2, 4],
        &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        "constant",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[0, 2],
        &[],
        &[1, 0, 1, 0],
        1.0,
        &[2, 2],
        &[1.0, 1.0, 1.0, 1.0],
        "constant",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 0, 2],
        &[],
        &[0, 1, 0, 0, 1, 0],
        1.0,
        &[2, 2, 2],
        &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
        "constant",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Edge_DimWithZeroInput<float>
#[test]
fn pad_edge_dim_with_zero_input_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[0],
        &[],
        &[1, 1],
        1.0,
        &[0],
        &[],
        "edge",
        ExpectResult::Failure,
        "Cannot use 'edge' mode to pad dimension with a value of 0. Input shape:{0}"
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 0],
        &[],
        &[1, 1, 1, 1],
        1.0,
        &[4, 0],
        &[],
        "edge",
        ExpectResult::Failure,
        "Cannot use 'edge' mode to pad dimension with a value of 0. Input shape:{2,0}"
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 0],
        &[],
        &[1, 0, 1, 0],
        1.0,
        &[4, 0],
        &[],
        "edge",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 2, 0],
        &[],
        &[0, 1, 1, 0, 1, 1],
        1.0,
        &[2, 4, 0],
        &[],
        "edge",
        ExpectResult::Failure,
        "Cannot use 'edge' mode to pad dimension with a value of 0. Input shape:{2,2,0}"
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 2, 0],
        &[],
        &[0, 1, 0, 0, 1, 0],
        1.0,
        &[2, 4, 0],
        &[],
        "edge",
        ExpectResult::Success,
        ""
    );
}

// PadOpTest.Pad_Reflect_DimWithZeroInput<float>
#[test]
fn pad_reflect_dim_with_zero_input_f32() {
    run_all_opset_all_domain_pad_tests_f32!(
        &[2, 0],
        &[],
        &[1, 0, 1, 0],
        1.0,
        &[4, 0],
        &[],
        "reflect",
        ExpectResult::Success,
        ""
    );
    run_all_opset_all_domain_pad_tests_f32!(
        &[0, 2, 1],
        &[],
        &[1, 1, 1, 1, 1, 1],
        1.0,
        &[0, 4, 2],
        &[],
        "reflect",
        ExpectResult::Failure,
        "Cannot use 'reflect' mode to pad dimension with a value of 0. Input shape:{0,2,1}"
    );
}

// PadOpTest.Pad_Constant_4D_negative_pads<float>
#[test]
fn pad_constant_4_d_negative_pads_f32() {
    // input_vals contains values from 0 to 99 (inclusive)
    let input_vals: Vec<f32> = (0..100).map(|i| i as f32).collect();
    let mut output_vals: Vec<f32> = Vec::with_capacity(21);
    let mut seed = 13;
    for _ in 0..7 {
        for j in 0..3 {
            output_vals.push((seed + j) as f32);
        }
        seed += 10;
    }
    run_all_opset_all_domain_pad_tests_f32!(
        &[1, 1, 10, 10],
        &input_vals,
        &[0, 0, -1, -3, 0, 0, -2, -4],
        0.0,
        &[1, 1, 7, 3],
        &output_vals,
        "constant",
        ExpectResult::Success,
        ""
    );
}
