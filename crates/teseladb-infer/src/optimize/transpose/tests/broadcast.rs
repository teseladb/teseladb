// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of the operators that broadcast their inputs and Where, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestBroadcastOpsAdd`.
#[test]
fn broadcast_ops_add() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let add_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Add", &[transpose_1_out_0, transpose_2_out_0], &[add_1_out_0]);
        let transpose_3 = b.node("Transpose", &[add_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsMul`.
#[test]
fn broadcast_ops_mul() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let mul_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Mul", &[transpose_1_out_0, transpose_2_out_0], &[mul_1_out_0]);
        let transpose_3 = b.node("Transpose", &[mul_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsSub`.
#[test]
fn broadcast_ops_sub() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let sub_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Sub", &[transpose_1_out_0, transpose_2_out_0], &[sub_1_out_0]);
        let transpose_3 = b.node("Transpose", &[sub_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsDiv`.
#[test]
fn broadcast_ops_div() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let div_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Div", &[transpose_1_out_0, transpose_2_out_0], &[div_1_out_0]);
        let transpose_3 = b.node("Transpose", &[div_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsPRelu`.
#[test]
fn broadcast_ops_p_relu() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let prelu_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("PRelu", &[transpose_1_out_0, transpose_2_out_0], &[prelu_1_out_0]);
        let transpose_3 = b.node("Transpose", &[prelu_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsGreater`.
#[test]
fn broadcast_ops_greater() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let greater_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Greater", &[transpose_1_out_0, transpose_2_out_0], &[greater_1_out_0]);
        let transpose_3 = b.node("Transpose", &[greater_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsLess`.
#[test]
fn broadcast_ops_less() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let less_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Less", &[transpose_1_out_0, transpose_2_out_0], &[less_1_out_0]);
        let transpose_3 = b.node("Transpose", &[less_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsPow`.
#[test]
fn broadcast_ops_pow() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let pow_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Pow", &[transpose_1_out_0, transpose_2_out_0], &[pow_1_out_0]);
        let transpose_3 = b.node("Transpose", &[pow_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsMax`.
#[test]
fn broadcast_ops_max() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let max_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Max", &[transpose_1_out_0, transpose_2_out_0], &[max_1_out_0]);
        let transpose_3 = b.node("Transpose", &[max_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsMin`.
#[test]
fn broadcast_ops_min() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let min_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Min", &[transpose_1_out_0, transpose_2_out_0], &[min_1_out_0]);
        let transpose_3 = b.node("Transpose", &[min_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsMean`.
#[test]
fn broadcast_ops_mean() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let mean_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Mean", &[transpose_1_out_0, transpose_2_out_0], &[mean_1_out_0]);
        let transpose_3 = b.node("Transpose", &[mean_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsSum`.
#[test]
fn broadcast_ops_sum() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let sum_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Sum", &[transpose_1_out_0, transpose_2_out_0], &[sum_1_out_0]);
        let transpose_3 = b.node("Transpose", &[sum_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsGreaterOrEqual`.
#[test]
fn broadcast_ops_greater_or_equal() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let greaterorequal_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node(
            "GreaterOrEqual",
            &[transpose_1_out_0, transpose_2_out_0],
            &[greaterorequal_1_out_0],
        );
        let transpose_3 = b.node("Transpose", &[greaterorequal_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsLessOrEqual`.
#[test]
fn broadcast_ops_less_or_equal() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let lessorequal_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("LessOrEqual", &[transpose_1_out_0, transpose_2_out_0], &[lessorequal_1_out_0]);
        let transpose_3 = b.node("Transpose", &[lessorequal_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsEqual`.
#[test]
fn broadcast_ops_equal() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::I32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], -1.0, 5.0);
        let input1_arg = b.input(DataType::I32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], -1.0, 5.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let equal_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Equal", &[transpose_1_out_0, transpose_2_out_0], &[equal_1_out_0]);
        let transpose_3 = b.node("Transpose", &[equal_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsAnd`.
#[test]
fn broadcast_ops_and() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::Bool, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::Bool, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let and_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("And", &[transpose_1_out_0, transpose_2_out_0], &[and_1_out_0]);
        let transpose_3 = b.node("Transpose", &[and_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsOr`.
#[test]
fn broadcast_ops_or() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::Bool, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::Bool, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let or_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Or", &[transpose_1_out_0, transpose_2_out_0], &[or_1_out_0]);
        let transpose_3 = b.node("Transpose", &[or_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsXor`.
#[test]
fn broadcast_ops_xor() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::Bool, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::Bool, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let xor_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Xor", &[transpose_1_out_0, transpose_2_out_0], &[xor_1_out_0]);
        let transpose_3 = b.node("Transpose", &[xor_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsMod`.
#[test]
fn broadcast_ops_mod() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let mod_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        let mod_1 = b.node("Mod", &[transpose_1_out_0, transpose_2_out_0], &[mod_1_out_0]);
        b.int(mod_1, "fmod", 1);
        let transpose_3 = b.node("Transpose", &[mod_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastOpsBitShift`.
#[test]
fn broadcast_ops_bit_shift() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::U32, Some(&[6, 4, 10]));
        b.feed_range(input0_arg, &[6, 4, 10], 0.0, 5.0);
        let input1_arg = b.input(DataType::U32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 5.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let bitshift_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 2, 1]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        let bitshift_1 =
            b.node("BitShift", &[transpose_1_out_0, transpose_2_out_0], &[bitshift_1_out_0]);
        b.string(bitshift_1, "direction", "LEFT");
        let transpose_3 = b.node("Transpose", &[bitshift_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestWhere`.
#[test]
fn where_case() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::Bool, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[]));
        b.feed_range(input1_arg, &[], 0.0, 1.0);
        let input2_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input2_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let where_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let transpose_2 = b.node("Transpose", &[input2_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 2, 0]);
        b.node("Where", &[transpose_1_out_0, input1_arg, transpose_2_out_0], &[where_1_out_0]);
        let transpose_3 = b.node("Transpose", &[where_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[2, 0, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestBroadcastReusedInputs`.
#[test]
fn broadcast_reused_inputs() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, -1, 3, 4]));
        b.feed_range(input0_arg, &[1, 2, 3, 4], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[-1, 3]));
        b.feed_range(input1_arg, &[2, 3], 0.0, 1.0);
        let const_1 = b.init_sequence(DataType::F32, &[2, 3]);
        let transpose_1_out_0 = b.intermediate();
        let sum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node(
            "Sum",
            &[transpose_1_out_0, const_1, input1_arg, const_1, transpose_1_out_0],
            &[sum_1_out_0],
        );
        let transpose_2 = b.node("Transpose", &[sum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        let transpose_3 = b.node("Transpose", &[sum_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 2);
        });
    }
}
