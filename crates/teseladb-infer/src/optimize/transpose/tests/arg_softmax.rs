// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of ArgMin, ArgMax, Softmax, Hardmax and LogSoftmax, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestArgMinNoAxisKeepdimsTrue`.
#[test]
fn arg_min_no_axis_keepdims_true() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, -1, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let argmin_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let argmin_1 = b.node("ArgMin", &[transpose_1_out_0], &[argmin_1_out_0]);
        b.int(argmin_1, "keepdims", 1);
        let transpose_2 = b.node("Transpose", &[argmin_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestArgMinNoAxisKeepdimsFalse`.
#[test]
fn arg_min_no_axis_keepdims_false() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, -1, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let argmin_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let argmin_1 = b.node("ArgMin", &[transpose_1_out_0], &[argmin_1_out_0]);
        b.int(argmin_1, "keepdims", 0);
        let transpose_2 = b.node("Transpose", &[argmin_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 2, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestArgMinNoAxis`.
#[test]
fn arg_min_no_axis() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, -1, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let argmin_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("ArgMin", &[transpose_1_out_0], &[argmin_1_out_0]);
        let transpose_2 = b.node("Transpose", &[argmin_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestArgMinKeepdimsTrue`.
#[test]
fn arg_min_keepdims_true() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, -1, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let argmin_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let argmin_1 = b.node("ArgMin", &[transpose_1_out_0], &[argmin_1_out_0]);
        b.int(argmin_1, "axis", -2);
        b.int(argmin_1, "keepdims", 1);
        let transpose_2 = b.node("Transpose", &[argmin_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestArgMinKeepdimsFalse`.
#[test]
fn arg_min_keepdims_false() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, -1, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let argmin_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let argmin_1 = b.node("ArgMin", &[transpose_1_out_0], &[argmin_1_out_0]);
        b.int(argmin_1, "axis", -2);
        b.int(argmin_1, "keepdims", 0);
        let transpose_2 = b.node("Transpose", &[argmin_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestArgMin`.
#[test]
fn arg_min() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, -1, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let argmin_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let argmin_1 = b.node("ArgMin", &[transpose_1_out_0], &[argmin_1_out_0]);
        b.int(argmin_1, "axis", -2);
        let transpose_2 = b.node("Transpose", &[argmin_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestArgMax`.
#[test]
fn arg_max() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, -1, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let argmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let argmax_1 = b.node("ArgMax", &[transpose_1_out_0], &[argmax_1_out_0]);
        b.int(argmax_1, "axis", -2);
        b.int(argmax_1, "keepdims", 1);
        let transpose_2 = b.node("Transpose", &[argmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSoftmax`.
#[test]
fn softmax() {
    for opset in [12, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let softmax_1 = b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        b.int(softmax_1, "axis", 0);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSoftmaxNoAxis`.
#[test]
fn softmax_no_axis() {
    for opset in [12, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSoftmax_2`.
#[test]
fn softmax_2() {
    for opset in [12, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5, 6], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 0, 3, 2, 4]);
        let softmax_1 = b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        b.int(softmax_1, "axis", -3);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0, 3, 2, 4]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSoftmaxNoOptimization`.
#[test]
fn softmax_no_optimization() {
    for opset in [12, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let softmax_1 = b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        b.int(softmax_1, "axis", 2);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |_| {});
    }
}

/// The original's `TestSoftmaxNoOptimization_2`.
#[test]
fn softmax_no_optimization_2() {
    for opset in [12, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5, 6], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 0, 3, 2, 4]);
        let softmax_1 = b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        b.int(softmax_1, "axis", -2);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0, 3, 2, 4]);
        b.tolerance(1e-07, 1e-06);
        check(b, |_| {});
    }
}

/// The original's `TestSoftmaxNoOptimization_3`.
#[test]
fn softmax_no_optimization_3() {
    for opset in [12, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5, 6], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2, 4]);
        let softmax_1 = b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        b.int(softmax_1, "axis", -3);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1, 4]);
        b.tolerance(1e-07, 1e-06);
        check(b, |_| {});
    }
}

/// The original's `TestSoftmaxNoAxisOpset15`.
#[test]
fn softmax_no_axis_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSoftmaxOpset15`.
#[test]
fn softmax_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5, 6], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let softmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2, 4]);
        let softmax_1 = b.node("Softmax", &[transpose_1_out_0], &[softmax_1_out_0]);
        b.int(softmax_1, "axis", -3);
        let transpose_2 = b.node("Transpose", &[softmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1, 4]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestHardmaxAndLogSoftmaxNoAxis`.
#[test]
fn hardmax_and_log_softmax_no_axis() {
    for opset in [15, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let hardmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Hardmax", &[transpose_1_out_0], &[hardmax_1_out_0]);
        let transpose_2 = b.node("Transpose", &[hardmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestHardmaxAndLogSoftmaxNoAxis_2`.
#[test]
fn hardmax_and_log_softmax_no_axis_2() {
    for opset in [15, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, None);
        b.feed_range(input0_arg, &[2, 3, 4, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let logsoftmax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("LogSoftmax", &[transpose_1_out_0], &[logsoftmax_1_out_0]);
        let transpose_2 = b.node("Transpose", &[logsoftmax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}
