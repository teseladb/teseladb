// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of Reshape, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestSimpleReshapeAsTranspose`.
#[test]
fn simple_reshape_as_transpose() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, 1, 1, 3]));
        b.feed_range(input0_arg, &[1, 1, 1, 3], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[1, 3]));
        b.feed_range(input1_arg, &[1, 3], 0.0, 1.0);
        let const_1 = b.init_i64(&[4], &[1, 1, 1, 3]);
        let mul_1_out_0 = b.output();
        let transpose_1_out_0 = b.intermediate();
        let reshape_1_out_0 = b.intermediate();
        let identity_1_out_0 = b.output();
        b.node("Mul", &[input0_arg, input1_arg], &[mul_1_out_0]);
        let transpose_1 = b.node("Transpose", &[mul_1_out_0], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Reshape", &[transpose_1_out_0, const_1], &[reshape_1_out_0]);
        b.node("Identity", &[reshape_1_out_0], &[identity_1_out_0]);
        check(b, |g| {
            assert_eq!(count(g, "Mul"), 1);
            assert_eq!(count(g, "Transpose"), 0);
            assert_eq!(count(g, "Reshape"), 0);
        });
    }
}

/// The original's `TestReshapeAsTransposeGraphOutput`.
#[test]
fn reshape_as_transpose_graph_output() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, 1, 1, 3]));
        b.feed_range(input0_arg, &[1, 1, 1, 3], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[1, 3]));
        b.feed_range(input1_arg, &[1, 3], 0.0, 1.0);
        let const_1 = b.init_i64(&[4], &[1, 1, 1, 3]);
        let mul_1_out_0 = b.intermediate();
        let transpose_1_out_0 = b.intermediate();
        let reshape_1_out_0 = b.output();
        b.node("Mul", &[input0_arg, input1_arg], &[mul_1_out_0]);
        let transpose_1 = b.node("Transpose", &[mul_1_out_0], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Reshape", &[transpose_1_out_0, const_1], &[reshape_1_out_0]);
        check(b, |g| {
            assert_eq!(count(g, "Mul"), 1);
            assert_eq!(count(g, "Transpose"), 0);
            assert_eq!(count(g, "Reshape"), 0);
        });
    }
}

/// The original's `TestReshapeUnexpectedShapeTypeNoOpt`: the shape becomes a weight of 8-bit integers after the
/// inference; the Reshape stays after the Transpose.
#[test]
fn reshape_unexpected_shape_type_no_opt() {
    let mut b = TestBuilder::new(18);
    let input = b.input(DataType::F32, Some(&[1, 12, 20, 24]));
    b.feed_range(input, &[1, 12, 20, 24], 0.0, 1.0);
    let shape = b.init_i64(&[5], &[1, 3, 8, 12, 20]);
    let transpose_out = b.intermediate();
    let reshape_out = b.intermediate();
    let output = b.output();
    let transpose = b.node("Transpose", &[input], &[transpose_out]);
    b.ints(transpose, "perm", &[0, 3, 1, 2]);
    b.node("Reshape", &[transpose_out, shape], &[reshape_out]);
    b.node("Identity", &[reshape_out], &[output]);
    check_with_int8_weight(b, shape, 5, |g| {
        assert_eq!((count(g, "Transpose"), count(g, "Reshape")), (1, 1));
        let transpose = g.nodes.iter().find(|n| n.op_type == "Transpose").expect("the Transpose");
        let reshape = g.nodes.iter().find(|n| n.op_type == "Reshape").expect("the Reshape");
        assert_eq!(reshape.inputs[0], transpose.outputs[0]);
    });
}

/// The original's `TestReshapeCanMerge`.
#[test]
fn reshape_can_merge() {
    transpose_reshape(&[4, 1, 3], &[2, 0, 1], &[1, 3, 4], Reshaped::Merge, &[1, 2, 0], false);
    transpose_reshape(&[4, 1, 4], &[2, 0, 1], &[1, 4, 4], Reshaped::Merge, &[1, 2, 0], false);
    transpose_reshape(
        &[1, 6, 1, 5],
        &[3, 0, 1, 2],
        &[1, 1, 5, 6],
        Reshaped::Merge,
        &[0, 2, 3, 1],
        false,
    );
    transpose_reshape(
        &[1, 6, 1, 5],
        &[2, 3, 1, 0],
        &[5, 6, 1, 1],
        Reshaped::Merge,
        &[3, 1, 2, 0],
        false,
    );
    transpose_reshape(
        &[1, 6, 1, 5],
        &[3, 0, 2, 1],
        &[1, 5, 6, 1],
        Reshaped::Merge,
        &[0, 3, 1, 2],
        false,
    );
    transpose_reshape(
        &[1, 6, 1, 5],
        &[2, 3, 0, 1],
        &[5, 1, 6, 1],
        Reshaped::Merge,
        &[3, 2, 1, 0],
        false,
    );
}

/// The original's `TestReshapeCancelsTranspose`.
#[test]
fn reshape_cancels_transpose() {
    transpose_reshape(&[1, 8], &[1, 0], &[1, 8], Reshaped::Cancel, &[], false);
    transpose_reshape(&[2, 1, 4], &[1, 0, 2], &[2, 1, 4], Reshaped::Cancel, &[], false);
    transpose_reshape(&[1, 2, 1, 3], &[0, 2, 1, 3], &[1, 2, 1, 3], Reshaped::Cancel, &[], false);
}

/// The original's `TestReshapeCantMerge`.
#[test]
fn reshape_cant_merge() {
    transpose_reshape(&[2, 1, 4], &[1, 0, 2], &[2, 4], Reshaped::Unchanged, &[], false);
    transpose_reshape(&[1, 4, 4, 5], &[0, 3, 1, 2], &[1, 5, 2, 8], Reshaped::Unchanged, &[], false);
    transpose_reshape(&[1, 4, 8, 3], &[0, 3, 1, 2], &[1, 3, 8, 4], Reshaped::Unchanged, &[], false);
}

/// The original's `TestReshapeWithZero`.
#[test]
fn reshape_with_zero() {
    transpose_reshape(
        &[1, 5, 7, 1],
        &[0, 3, 2, 1],
        &[1, 7, 1, 0],
        Reshaped::Merge,
        &[0, 2, 3, 1],
        false,
    );
    transpose_reshape(&[1, 4, 8, 3], &[0, 3, 1, 2], &[1, 0, 8, 4], Reshaped::Unchanged, &[], false);
    transpose_reshape(
        &[1, 5, 7, 0],
        &[0, 2, 1, 3],
        &[7, 5, 1, 0],
        Reshaped::Merge,
        &[2, 1, 0, 3],
        true,
    );
    transpose_reshape(&[1, 5, 7, 0], &[0, 2, 1, 3], &[0, 7, 5, 1], Reshaped::Unchanged, &[], true);
}

/// The original's `TestReshapeSplit`.
#[test]
fn reshape_split() {
    transpose_reshape_split(&[1, 12, 20, 24], &[0, 3, 1, 2], &[1, 3, 8, 12, 20], &[0, 3, 4, 1, 2]);
    transpose_reshape_split(&[2, 4, 6], &[2, 0, 1], &[2, 3, 2, 2, 2], &[3, 4, 0, 1, 2]);
    transpose_reshape_split(&[1, 6, 4], &[2, 0, 1], &[2, 2, 1, 2, 3], &[3, 4, 0, 1, 2]);
}

/// The original's `TestReshapeSplitBails`.
#[test]
fn reshape_split_bails() {
    transpose_reshape_split_unchanged(&[2, 3, 4], &[1, 0, 2], &[6, 4]);
    transpose_reshape_split_unchanged(&[2, 3], &[1, 0], &[2, 3, 1]);
    transpose_reshape_split_unchanged(&[4, 6], &[1, 0], &[2, 12, 1]);
}

/// The original's `TestReshapeWithMinusOne`.
#[test]
fn reshape_with_minus_one() {
    transpose_reshape(
        &[1, 5, 7, 1],
        &[0, 3, 2, 1],
        &[1, 7, 1, -1],
        Reshaped::Merge,
        &[0, 2, 3, 1],
        false,
    );
    transpose_reshape(
        &[1, 8, 4, 1],
        &[0, 3, 2, 1],
        &[1, -1, 2, 8],
        Reshaped::Unchanged,
        &[],
        false,
    );
}

/// The original's `TestNonCancelingReshapeDueToNonConstShape`.
#[test]
fn non_canceling_reshape_due_to_non_const_shape() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, 1, 1, 3]));
        b.feed_range(input0_arg, &[1, 1, 1, 3], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[1, 3]));
        b.feed_range(input1_arg, &[1, 3], 0.0, 1.0);
        let input3_arg = b.input(DataType::I64, Some(&[4]));
        b.feed_values(input3_arg, &[4], &[1.0, 1.0, 1.0, 3.0]);
        let mul_1_out_0 = b.output();
        let transpose_1_out_0 = b.intermediate();
        let reshape_1_out_0 = b.intermediate();
        let identity_1_out_0 = b.output();
        b.node("Mul", &[input0_arg, input1_arg], &[mul_1_out_0]);
        let transpose_1 = b.node("Transpose", &[mul_1_out_0], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Reshape", &[transpose_1_out_0, input3_arg], &[reshape_1_out_0]);
        b.node("Identity", &[reshape_1_out_0], &[identity_1_out_0]);
        check(b, |g| {
            assert_eq!(count(g, "Mul"), 1);
            assert_eq!(count(g, "Transpose"), 1);
            assert_eq!(count(g, "Reshape"), 1);
            assert_eq!(transpose_cost(g), 1);
        });
    }
}
