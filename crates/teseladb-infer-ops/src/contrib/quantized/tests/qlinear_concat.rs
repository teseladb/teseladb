// Origin: 23d72f1db575e56590d05cd013bbcaf19408fd26f08d064074d15356ee95371c
//! The original's tests of `test/contrib_ops/qlinear_concat_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{ExpectResult, OpTester};

/// The original's `QLinearConcatFailCause`: how the first input is made wrong, if at all.
#[derive(Clone, Copy, PartialEq, Eq)]
enum QLinearConcatFailCause {
    NoFail,
    FailByWrongTensorType,
    FailByWrongZeroPointType,
    FailByWrongScaleType,
}

/// An 8-bit element type of QLinearConcat, with the other 8-bit type a wrong input takes.
trait Xint8: Element {
    const SIGNED: bool;
    fn bits(self) -> u8;
}

impl Xint8 for u8 {
    const SIGNED: bool = false;
    fn bits(self) -> u8 {
        self
    }
}

impl Xint8 for i8 {
    const SIGNED: bool = true;
    fn bits(self) -> u8 {
        self as u8
    }
}

/// The original's `RunQLinearConcat`, run with the concatenation axis `axis`.
#[allow(clippy::too_many_arguments)]
fn run_qlinear_concat<X: Xint8>(
    x_shapes: &[&[usize]],
    x_vecs: &[&[X]],
    possible_neg_concat_axis: i64,
    x_scales: &[f32],
    x_zero_points: &[X],
    y: (&[usize], &[X]),
    y_scale: f32,
    y_zero_point: X,
    is_const_inputs: &[bool],
    fail_by: QLinearConcatFailCause,
) {
    let mut test = OpTester::with_domain("QLinearConcat", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("axis", possible_neg_concat_axis);
    test.add_input::<f32>(&[], &[y_scale]);
    test.add_input::<X>(&[], &[y_zero_point]);
    for input_index in 0..x_shapes.len() {
        let first = input_index == 0;
        if fail_by == QLinearConcatFailCause::FailByWrongTensorType && first {
            let bits: Vec<u8> = x_vecs[input_index].iter().map(|v| v.bits()).collect();
            if X::SIGNED {
                test.add_input::<u8>(x_shapes[input_index], &bits);
            } else {
                let reinterpreted: Vec<i8> = bits.iter().map(|&b| b as i8).collect();
                test.add_input::<i8>(x_shapes[input_index], &reinterpreted);
            }
        } else {
            test.add_input::<X>(x_shapes[input_index], x_vecs[input_index]);
        }
        let is_const = is_const_inputs[input_index];
        if fail_by == QLinearConcatFailCause::FailByWrongScaleType && first {
            test.add_input_initializer::<i64>(&[], &[1], is_const);
        } else {
            test.add_input_initializer::<f32>(&[], &[x_scales[input_index]], is_const);
        }
        if fail_by == QLinearConcatFailCause::FailByWrongZeroPointType && first {
            if X::SIGNED {
                test.add_input_initializer::<u8>(&[], &[128], is_const);
            } else {
                test.add_input_initializer::<i8>(&[], &[0], is_const);
            }
        } else {
            test.add_input_initializer::<X>(&[], &[x_zero_points[input_index]], is_const);
        }
    }
    test.add_output::<X>(y.0, y.1);
    if fail_by == QLinearConcatFailCause::NoFail {
        test.run_as(ExpectResult::Success, "");
    } else {
        test.run_as(ExpectResult::Failure, "");
    }
}

/// The original's `QLinearConcat3InputsU8`.
fn qlinear_concat3_inputs_u8(is_const_inputs: &[bool], fail_by: QLinearConcatFailCause) {
    let x_shapes: [&[usize]; 3] = [&[2, 1, 3], &[2, 2, 3], &[2, 3, 3]];
    let x_vecs: [&[u8]; 3] = [
        &[128, 126, 131, 123, 255, 0],
        &[128, 127, 129, 125, 131, 124, 132, 122, 135, 120, 255, 0],
        &[128, 127, 129, 126, 130, 125, 131, 124, 132, 123, 133, 122, 134, 121, 135, 120, 255, 0],
    ];
    let x_zero_points = [128u8, 128, 128];
    let x_scales = [1.0f32, 0.5, 0.25];
    let y_vec: [u8; 36] = [
        128, 120, 140, 128, 126, 130, 122, 134, 120, 128, 127, 129, 126, 130, 125, 131, 124, 132,
        108, 255, 0, 136, 116, 142, 112, 255, 0, 123, 133, 122, 134, 121, 135, 120, 255, 0,
    ];
    for axis in [1, -2] {
        run_qlinear_concat::<u8>(
            &x_shapes,
            &x_vecs,
            axis,
            &x_scales,
            &x_zero_points,
            (&[2, 6, 3], &y_vec),
            0.25,
            128,
            is_const_inputs,
            fail_by,
        );
    }
}

/// The original's `QLinearConcat3InputsS8`.
fn qlinear_concat3_inputs_s8(is_const_inputs: &[bool], fail_by: QLinearConcatFailCause) {
    let x_shapes: [&[usize]; 3] = [&[2, 1, 3], &[2, 2, 3], &[2, 3, 3]];
    let x_vecs: [&[i8]; 3] = [
        &[0, -2, 3, -5, 127, -128],
        &[0, -1, 2, -3, 3, -4, 4, -6, 7, -8, 127, -128],
        &[0, -1, 2, -2, 2, -3, 3, -4, 4, -5, 5, -6, 6, -7, 7, -8, 127, -128],
    ];
    let x_zero_points = [0i8, 0, 0];
    let x_scales = [1.0f32, 0.5, 0.25];
    let y_vec: [i8; 36] = [
        0, -8, 12, 0, -2, 4, -6, 6, -8, 0, -1, 2, -2, 2, -3, 3, -4, 4, -20, 127, -128, 8, -12, 14,
        -16, 127, -128, -5, 5, -6, 6, -7, 7, -8, 127, -128,
    ];
    for axis in [1, -2] {
        run_qlinear_concat::<i8>(
            &x_shapes,
            &x_vecs,
            axis,
            &x_scales,
            &x_zero_points,
            (&[2, 6, 3], &y_vec),
            0.25,
            0,
            is_const_inputs,
            fail_by,
        );
    }
}

/// The original's `QLinearConcatOneInputS8`.
fn qlinear_concat_one_input_s8(is_const_inputs: &[bool], fail_by: QLinearConcatFailCause) {
    for axis in [1, -2] {
        run_qlinear_concat::<i8>(
            &[&[2, 1, 3]],
            &[&[0, -2, 3, -5, 127, -128]],
            axis,
            &[1.0],
            &[0],
            (&[2, 1, 3], &[0, -8, 12, -20, 127, -128]),
            0.25,
            0,
            is_const_inputs,
            fail_by,
        );
    }
}

use QLinearConcatFailCause::{
    FailByWrongScaleType, FailByWrongTensorType, FailByWrongZeroPointType, NoFail,
};

// QLinearConcatU8.Input3_DynamicDynamicDynamic
#[test]
fn u8_input3_dynamic_dynamic_dynamic() {
    qlinear_concat3_inputs_u8(&[false, false, false], NoFail);
}

// QLinearConcatU8.Input3_ConstConstConst
#[test]
fn u8_input3_const_const_const() {
    qlinear_concat3_inputs_u8(&[true, true, true], NoFail);
}

// QLinearConcatU8.Input3_MixedConstDynamic
#[test]
fn u8_input3_mixed_const_dynamic() {
    qlinear_concat3_inputs_u8(&[false, true, false], NoFail);
    qlinear_concat3_inputs_u8(&[true, false, true], NoFail);
    qlinear_concat3_inputs_u8(&[false, false, true], NoFail);
    qlinear_concat3_inputs_u8(&[true, false, false], NoFail);
}

// QLinearConcatU8.ExpectFail_WrongScaleType_0
#[test]
fn u8_expect_fail_wrong_scale_type_0() {
    qlinear_concat3_inputs_u8(&[false, false, false], FailByWrongScaleType);
}

// QLinearConcatU8.ExpectFail_WrongScaleType_1
#[test]
fn u8_expect_fail_wrong_scale_type_1() {
    qlinear_concat3_inputs_u8(&[true, true, true], FailByWrongScaleType);
}

// QLinearConcatU8.ExpectFail_WrongTensorType_0
#[test]
fn u8_expect_fail_wrong_tensor_type_0() {
    qlinear_concat3_inputs_u8(&[false, false, false], FailByWrongTensorType);
}

// QLinearConcatU8.ExpectFail_WrongTensorType_1
#[test]
fn u8_expect_fail_wrong_tensor_type_1() {
    qlinear_concat3_inputs_u8(&[true, true, true], FailByWrongTensorType);
}

// QLinearConcatU8.ExpectFail_WrongZeroPointType_0
#[test]
fn u8_expect_fail_wrong_zero_point_type_0() {
    qlinear_concat3_inputs_u8(&[false, false, false], FailByWrongZeroPointType);
}

// QLinearConcatU8.ExpectFail_WrongZeroPointType_1
#[test]
fn u8_expect_fail_wrong_zero_point_type_1() {
    qlinear_concat3_inputs_u8(&[true, true, true], FailByWrongZeroPointType);
}

// QLinearConcatS8.Input3_DynamicDynamicDynamic
#[test]
fn s8_input3_dynamic_dynamic_dynamic() {
    qlinear_concat3_inputs_s8(&[false, false, false], NoFail);
}

// QLinearConcatS8.Input3_ConstConstConst
#[test]
fn s8_input3_const_const_const() {
    qlinear_concat3_inputs_s8(&[true, true, true], NoFail);
}

// QLinearConcatS8.ExpectFail_MixedConstDynamic (it expects success, as the original's body does)
#[test]
fn s8_expect_fail_mixed_const_dynamic() {
    qlinear_concat3_inputs_s8(&[false, true, false], NoFail);
    qlinear_concat3_inputs_s8(&[true, false, true], NoFail);
    qlinear_concat3_inputs_s8(&[false, false, true], NoFail);
    qlinear_concat3_inputs_s8(&[true, false, false], NoFail);
}

// QLinearConcatS8.ExpectFail_WrongScaleType_0
#[test]
fn s8_expect_fail_wrong_scale_type_0() {
    qlinear_concat3_inputs_s8(&[false, false, false], FailByWrongScaleType);
}

// QLinearConcatS8.ExpectFail_WrongScaleType_1
#[test]
fn s8_expect_fail_wrong_scale_type_1() {
    qlinear_concat3_inputs_s8(&[true, true, true], FailByWrongScaleType);
}

// QLinearConcatS8.ExpectFail_WrongTensorType_0
#[test]
fn s8_expect_fail_wrong_tensor_type_0() {
    qlinear_concat3_inputs_s8(&[false, false, false], FailByWrongTensorType);
}

// QLinearConcatS8.ExpectFail_WrongTensorType_1
#[test]
fn s8_expect_fail_wrong_tensor_type_1() {
    qlinear_concat3_inputs_s8(&[true, true, true], FailByWrongTensorType);
}

// QLinearConcatS8.ExpectFail_WrongZeroPointType_0
#[test]
fn s8_expect_fail_wrong_zero_point_type_0() {
    qlinear_concat3_inputs_s8(&[false, false, false], FailByWrongZeroPointType);
}

// QLinearConcatS8.ExpectFail_WrongZeroPointType_1
#[test]
fn s8_expect_fail_wrong_zero_point_type_1() {
    qlinear_concat3_inputs_s8(&[true, true, true], FailByWrongZeroPointType);
}

// QLinearConcatS8.InputOne_Dynamic
#[test]
fn s8_input_one_dynamic() {
    qlinear_concat_one_input_s8(&[false], NoFail);
}

// QLinearConcatS8.InputOne_Const
#[test]
fn s8_input_one_const() {
    qlinear_concat_one_input_s8(&[true], NoFail);
}
