// Origin: ed825857e1c84f9fb82428b07cd7fee8b5351b71813a9b5caf4f22a5a111feb6
//! The original's tests of `test/providers/cpu/math/quantize_linear_matmul_test.cc`, translated (026 FR-117, FR-128):
//! each test keeps its name, opset, data
//! and expected values.

use crate::tests::support::OpTester;

fn q_linear_mat_mul2_d_test(only_t1_not_initializer: bool) {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<u8>(&[2, 4], &[208, 236, 0, 238, 3, 214, 255, 29]);
    test.add_input_initializer::<f32>(&[1], &[0.0066], only_t1_not_initializer);
    test.add_input_initializer::<u8>(&[1], &[113], only_t1_not_initializer);
    test.add_input_initializer::<u8>(
        &[4, 3],
        &[152, 51, 244, 60, 26, 255, 0, 127, 246, 127, 254, 247],
        only_t1_not_initializer,
    );
    test.add_input_initializer::<f32>(&[1], &[0.00705], only_t1_not_initializer);
    test.add_input_initializer::<u8>(&[1], &[114], only_t1_not_initializer);
    test.add_input_initializer::<f32>(&[1], &[0.0107], only_t1_not_initializer);
    test.add_input_initializer::<u8>(&[1], &[118], only_t1_not_initializer);
    test.add_output::<u8>(&[2, 3], &[168, 115, 255, 1, 66, 151]);
    test.run();
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<u8>(&[0, 4], &[]);
    test.add_input_initializer::<f32>(&[1], &[0.0066], only_t1_not_initializer);
    test.add_input_initializer::<u8>(&[1], &[113], only_t1_not_initializer);
    test.add_input_initializer::<u8>(
        &[4, 3],
        &[152, 51, 244, 60, 26, 255, 0, 127, 246, 127, 254, 247],
        only_t1_not_initializer,
    );
    test.add_input_initializer::<f32>(&[1], &[0.00705], only_t1_not_initializer);
    test.add_input_initializer::<u8>(&[1], &[114], only_t1_not_initializer);
    test.add_input_initializer::<f32>(&[1], &[0.0107], only_t1_not_initializer);
    test.add_input_initializer::<u8>(&[1], &[118], only_t1_not_initializer);
    test.add_output::<u8>(&[0, 3], &[]);
    test.run();
}

// QuantizeLinearMatmulOpTest.QLinearMatMul3D_U8U8
#[test]
fn q_linear_mat_mul3_d_u8_u8() {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<u8>(
        &[2, 2, 4],
        &[208, 236, 0, 238, 3, 214, 255, 29, 208, 236, 0, 238, 3, 214, 255, 29],
    );
    test.add_input::<f32>(&[], &[0.0066]);
    test.add_input::<u8>(&[], &[113]);
    test.add_input::<u8>(
        &[2, 4, 3],
        &[
            152, 51, 244, 60, 26, 255, 0, 127, 246, 127, 254, 247, 152, 51, 244, 60, 26, 255, 0,
            127, 246, 127, 254, 247,
        ],
    );
    test.add_input::<f32>(&[], &[0.00705]);
    test.add_input::<u8>(&[], &[114]);
    test.add_input::<f32>(&[], &[0.0107]);
    test.add_input::<u8>(&[], &[118]);
    test.add_output::<u8>(&[2, 2, 3], &[168, 115, 255, 1, 66, 151, 168, 115, 255, 1, 66, 151]);
    test.run();
}

// QuantizeLinearMatmulOpTest.QLinearMatMul3D_U8S8
#[test]
fn q_linear_mat_mul3_d_u8_s8() {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<u8>(
        &[2, 2, 4],
        &[208, 126, 0, 238, 3, 214, 255, 29, 208, 236, 0, 238, 3, 214, 255, 29],
    );
    test.add_input::<f32>(&[], &[0.0066]);
    test.add_input::<u8>(&[], &[113]);
    test.add_input::<i8>(
        &[2, 4, 3],
        &[
            -43, 51, -34, 60, 26, -17, 0, 63, -55, 47, -29, -31, -62, 51, -42, 60, 26, -22, 0, -8,
            -19, 37, -2, -47,
        ],
    );
    test.add_input::<f32>(&[], &[0.00802]);
    test.add_input::<i8>(&[], &[-2]);
    test.add_input::<f32>(&[], &[0.0123]);
    test.add_input::<u8>(&[], &[118]);
    test.add_output::<u8>(&[2, 2, 3], &[130, 95, 114, 148, 155, 105, 146, 157, 75, 160, 101, 134]);
    test.run();
}

// QuantizeLinearMatmulOpTest.QLinearMatMul3D_S8S8
#[test]
fn q_linear_mat_mul3_d_s8_s8() {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<i8>(
        &[2, 2, 4],
        &[80, -2, -128, 110, -125, 86, 127, -99, 80, 108, -128, 110, -125, 86, 127, -99],
    );
    test.add_input::<f32>(&[], &[0.0066]);
    test.add_input::<i8>(&[], &[-15]);
    test.add_input::<i8>(
        &[2, 4, 3],
        &[
            -43, 51, -34, 60, 26, -17, 0, 63, -55, 47, -29, -31, -62, 51, -42, 60, 26, -22, 0, -8,
            -19, 37, -2, -47,
        ],
    );
    test.add_input::<f32>(&[], &[0.00802]);
    test.add_input::<i8>(&[], &[-2]);
    test.add_input::<f32>(&[], &[0.0123]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_output::<i8>(&[2, 2, 3], &[2, -33, -14, 20, 27, -23, 18, 29, -53, 32, -27, 6]);
    test.run();
}

// QuantizeLinearMatmulOpTest.QLinearMatMul2D_U8U8
#[test]
fn q_linear_mat_mul2_d_u8_u8() {
    let run_test = |only_t1_not_initializer: bool, opset_version: i64| {
        let mut test = OpTester::with_opset("QLinearMatMul", opset_version);
        test.add_input::<u8>(&[2, 4], &[208, 236, 0, 238, 3, 214, 255, 29]);
        test.add_input_initializer::<f32>(&[], &[0.0066], only_t1_not_initializer);
        test.add_input_initializer::<u8>(&[], &[113], only_t1_not_initializer);
        test.add_input_initializer::<u8>(
            &[4, 3],
            &[152, 51, 244, 60, 26, 255, 0, 127, 246, 127, 254, 247],
            only_t1_not_initializer,
        );
        test.add_input_initializer::<f32>(&[], &[0.00705], only_t1_not_initializer);
        test.add_input_initializer::<u8>(&[], &[114], only_t1_not_initializer);
        test.add_input_initializer::<f32>(&[], &[0.0107], only_t1_not_initializer);
        test.add_input_initializer::<u8>(&[], &[118], only_t1_not_initializer);
        test.add_output::<u8>(&[2, 3], &[168, 115, 255, 1, 66, 151]);
        test.run();
    };
    run_test(false, 10);
    run_test(false, 21);
    run_test(true, 10);
    run_test(true, 21);
}

// QuantizeLinearMatmulOpTest.QLinearMatMul2D_U8S8
#[test]
fn q_linear_mat_mul2_d_u8_s8() {
    let run_test = |only_t1_not_initializer: bool| {
        let mut test = OpTester::with_opset("QLinearMatMul", 10);
        test.add_input::<u8>(&[2, 4], &[208, 126, 0, 238, 3, 214, 255, 29]);
        test.add_input_initializer::<f32>(&[], &[0.0066], only_t1_not_initializer);
        test.add_input_initializer::<u8>(&[], &[113], only_t1_not_initializer);
        test.add_input_initializer::<i8>(
            &[4, 3],
            &[-43, 51, -34, 60, 26, -17, 0, 63, -55, 47, -29, -31],
            only_t1_not_initializer,
        );
        test.add_input_initializer::<f32>(&[], &[0.00802], only_t1_not_initializer);
        test.add_input_initializer::<i8>(&[], &[0], only_t1_not_initializer);
        test.add_input_initializer::<f32>(&[], &[0.0123], only_t1_not_initializer);
        test.add_input_initializer::<u8>(&[], &[118], only_t1_not_initializer);
        test.add_output::<u8>(&[2, 3], &[129, 94, 113, 147, 154, 104]);
        test.run();
    };
    run_test(false);
    run_test(true);
}

// QuantizeLinearMatmulOpTest.QLinearMatMul2D_S8S8
#[test]
fn q_linear_mat_mul2_d_s8_s8() {
    let run_test = |only_t1_not_initializer: bool, opset_version: i64| {
        let mut test = OpTester::with_opset("QLinearMatMul", opset_version);
        test.add_input::<i8>(&[2, 4], &[80, -2, -128, 110, -125, 86, 127, -99]);
        test.add_input_initializer::<f32>(&[], &[0.0066], only_t1_not_initializer);
        test.add_input_initializer::<i8>(&[], &[-15], only_t1_not_initializer);
        test.add_input_initializer::<i8>(
            &[4, 3],
            &[-43, 51, -34, 60, 26, -17, 0, 63, -55, 47, -29, -31],
            only_t1_not_initializer,
        );
        test.add_input_initializer::<f32>(&[], &[0.00802], only_t1_not_initializer);
        test.add_input_initializer::<i8>(&[], &[0], only_t1_not_initializer);
        test.add_input_initializer::<f32>(&[], &[0.0123], only_t1_not_initializer);
        test.add_input_initializer::<i8>(&[], &[-10], only_t1_not_initializer);
        test.add_output::<i8>(&[2, 3], &[1, -34, -15, 19, 26, -24]);
        test.run();
    };
    run_test(false, 10);
    run_test(false, 21);
    run_test(true, 10);
    run_test(true, 21);
}

// QuantizeLinearMatmulOpTest.QLinearMatMul
#[test]
fn q_linear_mat_mul() {
    q_linear_mat_mul2_d_test(false);
}

// QuantizeLinearMatmulOpTest.QLinearMatMulAllInputExceptT1AreInitializers
#[test]
fn q_linear_mat_mul_all_input_except_t1_are_initializers() {
    q_linear_mat_mul2_d_test(true);
}

// QuantizeLinearMatmulOpTest.PerColumn_2D
#[test]
fn per_column_2_d() {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<u8>(&[2, 4], &[125, 135, 133, 122, 132, 123, 136, 135]);
    test.add_input::<f32>(&[], &[0.1]);
    test.add_input::<u8>(&[], &[133]);
    test.add_input::<i8>(&[4, 4], &[0, -8, 2, 3, -11, -13, -8, 1, 2, 4, 4, -10, 3, 2, -11, 2]);
    test.add_input::<f32>(&[4], &[0.1, 0.2, 0.3, 0.4]);
    test.add_input::<i8>(&[1, 4], &[1, -2, 2, -1]);
    test.add_input::<f32>(&[], &[0.2]);
    test.add_input::<u8>(&[], &[130]);
    test.add_output::<u8>(&[2, 4], &[128, 128, 148, 118, 136, 144, 142, 121]);
    test.run();
}

// QuantizeLinearMatmulOpTest.PerColumn_2D_S8S8
#[test]
fn per_column_2_d_s8_s8() {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<i8>(&[2, 4], &[-3, 7, 5, -6, 4, -5, 8, 7]);
    test.add_input::<f32>(&[], &[0.1]);
    test.add_input::<i8>(&[], &[5]);
    test.add_input::<i8>(&[4, 4], &[0, -8, 2, 3, -11, -13, -8, 1, 2, 4, 4, -10, 3, 2, -11, 2]);
    test.add_input::<f32>(&[4], &[0.1, 0.2, 0.3, 0.4]);
    test.add_input::<i8>(&[1, 4], &[1, -2, 2, -1]);
    test.add_input::<f32>(&[], &[0.2]);
    test.add_input::<i8>(&[], &[2]);
    test.add_output::<i8>(&[2, 4], &[0, 0, 20, -10, 8, 16, 14, -7]);
    test.run();
}

// QuantizeLinearMatmulOpTest.PerColumn_ND
#[test]
fn per_column_nd() {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<u8>(
        &[2, 2, 4],
        &[125, 135, 133, 122, 132, 123, 136, 135, 125, 135, 133, 122, 132, 123, 136, 135],
    );
    test.add_input::<f32>(&[], &[0.1]);
    test.add_input::<u8>(&[], &[133]);
    test.add_input::<i8>(
        &[2, 4, 4],
        &[
            0, -8, 2, 3, -11, -13, -8, 1, 2, 4, 4, -10, 3, 2, -11, 2, 0, -8, 2, 3, -11, -13, -8, 1,
            2, 4, 4, -10, 3, 2, -11, 2,
        ],
    );
    test.add_input::<f32>(&[2, 1, 4], &[0.1, 0.2, 0.3, 0.4, 0.4, 0.3, 0.2, 0.1]);
    test.add_input::<i8>(&[2, 1, 4], &[1, -2, 2, -1, 2, -4, -1, 0]);
    test.add_input::<f32>(&[], &[0.2]);
    test.add_input::<u8>(&[], &[130]);
    test.add_output::<u8>(
        &[2, 2, 4],
        &[128, 128, 148, 118, 136, 144, 142, 121, 126, 122, 137, 128, 157, 150, 136, 128],
    );
    test.run();
}

// QuantizeLinearMatmulOpTest.PerColumn_ND_S8S8
#[test]
fn per_column_nd_s8_s8() {
    let mut test = OpTester::with_opset("QLinearMatMul", 10);
    test.add_input::<i8>(&[2, 2, 4], &[-3, 7, 5, -6, 4, -5, 8, 7, -3, 7, 5, -6, 4, -5, 8, 7]);
    test.add_input::<f32>(&[], &[0.1]);
    test.add_input::<i8>(&[], &[5]);
    test.add_input::<i8>(
        &[2, 4, 4],
        &[
            0, -8, 2, 3, -11, -13, -8, 1, 2, 4, 4, -10, 3, 2, -11, 2, 0, -8, 2, 3, -11, -13, -8, 1,
            2, 4, 4, -10, 3, 2, -11, 2,
        ],
    );
    test.add_input::<f32>(&[2, 1, 4], &[0.1, 0.2, 0.3, 0.4, 0.4, 0.3, 0.2, 0.1]);
    test.add_input::<i8>(&[2, 1, 4], &[1, -2, 2, -1, 2, -4, -1, 0]);
    test.add_input::<f32>(&[], &[0.2]);
    test.add_input::<i8>(&[], &[2]);
    test.add_output::<i8>(&[2, 2, 4], &[0, 0, 20, -10, 8, 16, 14, -7, -2, -6, 9, 0, 29, 22, 8, 0]);
    test.run();
}

// QuantizeLinearMatmulOpTest.QLinearMatMulPrePack: the original registers a copy of QLinearMatMul that fails unless
// its weight `B` was reordered before the run; here QLinearMatMul itself runs with `B` a weight of the graph, and the
// test checks that the kernel kept it reordered.
#[test]
fn q_linear_mat_mul_pre_pack() {
    let mut test_non_empty = OpTester::with_opset("QLinearMatMul", 10);
    test_non_empty.add_input::<u8>(&[2, 4], &[208, 236, 0, 238, 3, 214, 255, 29]);
    test_non_empty.add_input_initializer::<f32>(&[1], &[0.0066], true);
    test_non_empty.add_input_initializer::<u8>(&[1], &[113], true);
    test_non_empty.add_input_initializer::<u8>(
        &[4, 3],
        &[152, 51, 244, 60, 26, 255, 0, 127, 246, 127, 254, 247],
        true,
    );
    test_non_empty.add_input_initializer::<f32>(&[1], &[0.00705], true);
    test_non_empty.add_input_initializer::<u8>(&[1], &[114], true);
    test_non_empty.add_input_initializer::<f32>(&[1], &[0.0107], true);
    test_non_empty.add_input_initializer::<u8>(&[1], &[118], true);
    test_non_empty.add_output::<u8>(&[2, 3], &[168, 115, 255, 1, 66, 151]);
    test_non_empty.run();
    assert_eq!(test_non_empty.pre_packed_weights(), 1, "Expected prepacking did not happen.");
}
