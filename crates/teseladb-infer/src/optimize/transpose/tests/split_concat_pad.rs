// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of Split, Concat and Pad, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestSplit`.
#[test]
fn split() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let split_1_out_0 = b.intermediate();
        let split_1_out_1 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let split_1 = b.node("Split", &[transpose_1_out_0], &[split_1_out_0, split_1_out_1]);
        b.int(split_1, "axis", 1);
        if b.opset() >= 18 {
            b.int(split_1, "num_outputs", 2);
        }
        let transpose_2 = b.node("Transpose", &[split_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[2, 0, 1]);
        let transpose_3 = b.node("Transpose", &[split_1_out_1], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[2, 0, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSplitDefaultAxis`.
#[test]
fn split_default_axis() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let split_1_out_0 = b.intermediate();
        let split_1_out_1 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let split_1 = b.node("Split", &[transpose_1_out_0], &[split_1_out_0, split_1_out_1]);
        if b.opset() >= 18 {
            b.int(split_1, "num_outputs", 2);
        }
        let transpose_2 = b.node("Transpose", &[split_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[2, 0, 1]);
        let transpose_3 = b.node("Transpose", &[split_1_out_1], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[2, 0, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSplitNegativeAxis`.
#[test]
fn split_negative_axis() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let split_1_out_0 = b.intermediate();
        let split_1_out_1 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let split_1 = b.node("Split", &[transpose_1_out_0], &[split_1_out_0, split_1_out_1]);
        b.int(split_1, "axis", 1);
        if b.opset() >= 18 {
            b.int(split_1, "num_outputs", 2);
        }
        let transpose_2 = b.node("Transpose", &[split_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[2, 0, 1]);
        let transpose_3 = b.node("Transpose", &[split_1_out_1], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[2, 0, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestConcat`.
#[test]
fn concat() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, -1, 2, -1]));
        b.feed_range(input0_arg, &[4, 6, 2, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, -1, 2, -1]));
        b.feed_range(input1_arg, &[4, 7, 2, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let concat_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 3, 1, 2]);
        let concat_1 = b.node("Concat", &[transpose_1_out_0, transpose_2_out_0], &[concat_1_out_0]);
        b.int(concat_1, "axis", 2);
        let transpose_3 = b.node("Transpose", &[concat_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestPad`.
#[test]
fn pad() {
    for opset in [10, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, -1, 2, -1]));
        b.feed_range(input0_arg, &[4, 6, 2, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let pad_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let value = b.init_f32(&[1], &[2.3]);
            let pads = b.init_i64(&[8], &[1, -2, 3, 4, 5, 6, 7, 8]);
            let pad_1 = b.node("Pad", &[transpose_1_out_0, pads, value], &[pad_1_out_0]);
            b.string(pad_1, "mode", "constant");
        } else {
            let pad_1 = b.node("Pad", &[transpose_1_out_0], &[pad_1_out_0]);
            b.string(pad_1, "mode", "constant");
            b.float(pad_1, "value", 2.3);
            b.ints(pad_1, "pads", &[1, -2, 3, 4, 5, 6, 7, 8]);
        }
        let transpose_2 = b.node("Transpose", &[pad_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestPadOpset15`.
#[test]
fn pad_opset15() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, -1, 2, -1]));
        b.feed_range(input0_arg, &[4, 6, 2, 10], 0.0, 1.0);
        let const_1 = b.init_i64(&[8], &[1, -2, 3, 4, 5, 6, 7, 8]);
        let const_2 = b.init_f32(&[], &[2.3]);
        let transpose_1_out_0 = b.intermediate();
        let pad_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let pad_1 = b.node("Pad", &[transpose_1_out_0, const_1, const_2], &[pad_1_out_0]);
        b.string(pad_1, "mode", "constant");
        let transpose_2 = b.node("Transpose", &[pad_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestPadNonconst`.
#[test]
fn pad_nonconst() {
    for opset in [11, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, -1, 2, -1]));
        b.feed_range(input0_arg, &[4, 6, 2, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, Some(&[8]));
        b.feed_values(input1_arg, &[8], &[1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 1.0]);
        let const_1 = b.init_i64(&[8], &[1, -2, 3, 4, 5, 6, 7, 8]);
        let const_2 = b.init_f32(&[], &[2.3]);
        let transpose_1_out_0 = b.intermediate();
        let add_1_out_0 = b.intermediate();
        let pad_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Add", &[input1_arg, const_1], &[add_1_out_0]);
        let pad_1 = b.node("Pad", &[transpose_1_out_0, add_1_out_0, const_2], &[pad_1_out_0]);
        b.string(pad_1, "mode", "constant");
        let transpose_2 = b.node("Transpose", &[pad_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}
