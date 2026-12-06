// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of Squeeze and Unsqueeze, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestSqueezeOpset7`.
#[test]
fn squeeze_opset7() {
    {
        let opset = 7;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, -1, 1, 2]));
        b.feed_range(input0_arg, &[1, 4, 1, 2], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let squeeze_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let squeeze_1 = b.node("Squeeze", &[transpose_1_out_0], &[squeeze_1_out_0]);
        b.ints(squeeze_1, "axes", &[0, 3]);
        let transpose_2 = b.node("Transpose", &[squeeze_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSqueezeOpset11`.
#[test]
fn squeeze_opset11() {
    {
        let opset = 11;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, -1, 1, 2]));
        b.feed_range(input0_arg, &[1, 4, 1, 2], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let squeeze_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let squeeze_1 = b.node("Squeeze", &[transpose_1_out_0], &[squeeze_1_out_0]);
        b.ints(squeeze_1, "axes", &[0, -1]);
        let transpose_2 = b.node("Transpose", &[squeeze_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSqueezeOpset15`.
#[test]
fn squeeze_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, -1, 1, 2]));
        b.feed_range(input0_arg, &[1, 4, 1, 2], 0.0, 1.0);
        let const_1 = b.init_i64(&[2], &[0, -1]);
        let transpose_1_out_0 = b.intermediate();
        let squeeze_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Squeeze", &[transpose_1_out_0, const_1], &[squeeze_1_out_0]);
        let transpose_2 = b.node("Transpose", &[squeeze_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSqueezeEmptyNoOpt`.
#[test]
fn squeeze_empty_no_opt() {
    for opset in [7, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, -1, 1, 2]));
        b.feed_range(input0_arg, &[1, 4, 1, 2], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let squeeze_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Squeeze", &[transpose_1_out_0], &[squeeze_1_out_0]);
        check(b, |_| {});
    }
}

/// The original's `TestSqueezeEmptyNoOptOpset15`.
#[test]
fn squeeze_empty_no_opt_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, -1, 1, 2]));
        b.feed_range(input0_arg, &[1, 4, 1, 2], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let squeeze_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Squeeze", &[transpose_1_out_0], &[squeeze_1_out_0]);
        check(b, |_| {});
    }
}

/// The original's `TestSqueezeNonconstNoOpt`.
#[test]
fn squeeze_nonconst_no_opt() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, -1, 1, 2]));
        b.feed_range(input0_arg, &[1, 4, 1, 2], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, Some(&[-1]));
        b.feed_values(input1_arg, &[2], &[0.0, -1.0]);
        let transpose_1_out_0 = b.intermediate();
        let squeeze_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Squeeze", &[transpose_1_out_0, input1_arg], &[squeeze_1_out_0]);
        check(b, |_| {});
    }
}

/// The original's `TestUnsqueezeOpset7`.
#[test]
fn unsqueeze_opset7() {
    {
        let opset = 7;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, -1, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let unsqueeze_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let unsqueeze_1 = b.node("Unsqueeze", &[transpose_1_out_0], &[unsqueeze_1_out_0]);
        b.ints(unsqueeze_1, "axes", &[0, 4, 7, 5]);
        let transpose_2 = b.node("Transpose", &[unsqueeze_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 1, 3, 6, 4, 5, 2, 7]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestUnsqueezeOpset11`.
#[test]
fn unsqueeze_opset11() {
    {
        let opset = 11;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, -1, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let unsqueeze_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let unsqueeze_1 = b.node("Unsqueeze", &[transpose_1_out_0], &[unsqueeze_1_out_0]);
        b.ints(unsqueeze_1, "axes", &[0, -4, -1, 5]);
        let transpose_2 = b.node("Transpose", &[unsqueeze_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 1, 3, 6, 4, 5, 2, 7]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestUnsqueezeOpset15`.
#[test]
fn unsqueeze_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, -1, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[4], &[0, -4, -1, 5]);
        let transpose_1_out_0 = b.intermediate();
        let unsqueeze_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Unsqueeze", &[transpose_1_out_0, const_1], &[unsqueeze_1_out_0]);
        let transpose_2 = b.node("Transpose", &[unsqueeze_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 1, 3, 6, 4, 5, 2, 7]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestUnsqueezeNonconstNoOpt`.
#[test]
fn unsqueeze_nonconst_no_opt() {
    for opset in [14, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, -1, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, Some(&[4]));
        b.feed_values(input1_arg, &[4], &[0.0, -4.0, -1.0, 5.0]);
        let transpose_1_out_0 = b.intermediate();
        let unsqueeze_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Unsqueeze", &[transpose_1_out_0, input1_arg], &[unsqueeze_1_out_0]);
        let transpose_2 = b.node("Transpose", &[unsqueeze_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 3, 6, 2, 0, 4, 5, 7]);
        check(b, |_| {});
    }
}
