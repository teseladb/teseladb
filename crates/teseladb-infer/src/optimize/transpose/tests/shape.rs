// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of Shape and the elementwise Add, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestAdd`.
#[test]
fn add() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let const_1 = b.init_f32(&[], &[3.2]);
        let transpose_1_out_0 = b.intermediate();
        let add_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        b.node("Add", &[transpose_1_out_0, const_1], &[add_1_out_0]);
        let transpose_2 = b.node("Transpose", &[add_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[2, 0, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestShape`.
#[test]
fn shape() {
    for opset in [7, 18, 21, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 6, -1]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let shape_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        b.node("Shape", &[transpose_1_out_0], &[shape_1_out_0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestShapeOpset15`.
#[test]
fn shape_opset15() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 6, -1]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let shape_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        b.node("Shape", &[transpose_1_out_0], &[shape_1_out_0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestShapeSliceNoStart`.
#[test]
fn shape_slice_no_start() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 6, -1]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let shape_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let shape_1 = b.node("Shape", &[transpose_1_out_0], &[shape_1_out_0]);
        b.int(shape_1, "end", 5);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestShapeSliceNegativeEnd`.
#[test]
fn shape_slice_negative_end() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 6, -1]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let shape_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let shape_1 = b.node("Shape", &[transpose_1_out_0], &[shape_1_out_0]);
        b.int(shape_1, "end", -1);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestShapeSliceNegativeStartNoEnd`.
#[test]
fn shape_slice_negative_start_no_end() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 6, -1]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let shape_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let shape_1 = b.node("Shape", &[transpose_1_out_0], &[shape_1_out_0]);
        b.int(shape_1, "start", -30);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestShapeSliceStartAndEnd`.
#[test]
fn shape_slice_start_and_end() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 6, -1]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let shape_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let shape_1 = b.node("Shape", &[transpose_1_out_0], &[shape_1_out_0]);
        b.int(shape_1, "start", 1);
        b.int(shape_1, "end", 2);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestShapeSliceEmptyResult`.
#[test]
fn shape_slice_empty_result() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 6, -1]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let shape_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let shape_1 = b.node("Shape", &[transpose_1_out_0], &[shape_1_out_0]);
        b.int(shape_1, "start", 2);
        b.int(shape_1, "end", 1);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}
