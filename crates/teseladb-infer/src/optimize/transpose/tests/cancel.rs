// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of transposes that cancel and the choice of where to push them, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestTransposeGraphOutput`.
#[test]
fn transpose_graph_output() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, -1, -1, -1]));
        b.feed_range(input0_arg, &[1, 2, 3, 4], 0.0, 1.0);
        let transpose_1_out_0 = b.output();
        let transpose_2_out_0 = b.output();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let transpose_2 = b.node("Transpose", &[transpose_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        let transpose_3 = b.node("Transpose", &[transpose_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[2, 0, 1, 3]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 8);
        });
    }
}

/// The original's `TestCancelingNodesGraphOutputs`.
#[test]
fn canceling_nodes_graph_outputs() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[1, 1, 1, 3]));
        b.feed_range(input0_arg, &[1, 1, 1, 3], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[1, 3]));
        b.feed_range(input1_arg, &[1, 3], 0.0, 1.0);
        let const_1 = b.init_i64(&[4], &[1, 1, 1, 3]);
        let mul_1_out_0 = b.output();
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

/// The original's `TestPushBroadcastUnsqueezeTranspose`.
#[test]
fn push_broadcast_unsqueeze_transpose() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 10]));
        b.feed_range(input1_arg, &[4, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let relu_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let relu_2_out_0 = b.intermediate();
        let mul_1_out_0 = b.intermediate();
        let transpose_3_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        b.node("Relu", &[transpose_1_out_0], &[relu_1_out_0]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.node("Relu", &[transpose_2_out_0], &[relu_2_out_0]);
        b.node("Mul", &[relu_1_out_0, relu_2_out_0], &[mul_1_out_0]);
        let transpose_3 = b.node("Transpose", &[mul_1_out_0], &[transpose_3_out_0]);
        b.ints(transpose_3, "perm", &[2, 0, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 2);
        });
    }
}

/// The original's `TestOptimizeTowardsTranspose`.
#[test]
fn optimize_towards_transpose() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[10, 4]));
        b.feed_range(input1_arg, &[10, 4], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let mul_1_out_0 = b.intermediate();
        let relu_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        b.node("Mul", &[transpose_1_out_0, input1_arg], &[mul_1_out_0]);
        b.node("Relu", &[mul_1_out_0], &[relu_1_out_0]);
        let transpose_2 = b.node("Transpose", &[relu_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[2, 0, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 2);
        });
    }
}

/// The original's `TestOnlyOptimizeTowardsTranspose`.
#[test]
fn only_optimize_towards_transpose() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[10, 4]));
        b.feed_range(input1_arg, &[10, 4], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let mul_1_out_0 = b.intermediate();
        let relu_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        b.node("Mul", &[transpose_1_out_0, input1_arg], &[mul_1_out_0]);
        b.node("Relu", &[mul_1_out_0], &[relu_1_out_0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 3);
        });
    }
}

/// The original's `TestDontOptimizeWrongInput`.
#[test]
fn dont_optimize_wrong_input() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::I32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], -1.0, 5.0);
        let input1_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input1_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let castlike_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input1_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("CastLike", &[input0_arg, transpose_1_out_0], &[castlike_1_out_0]);
        let transpose_2 = b.node("Transpose", &[castlike_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |_| {});
    }
}

/// The original's `TestOptimizeBothInputs`.
#[test]
fn optimize_both_inputs() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input0_arg, &[4, 6, 10], 0.0, 1.0);
        let input1_arg = b.input(DataType::F32, Some(&[4, 6, 10]));
        b.feed_range(input1_arg, &[4, 6, 10], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.intermediate();
        let mul_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[1, 2, 0]);
        let transpose_2 = b.node("Transpose", &[input1_arg], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 2, 0]);
        b.node("Mul", &[transpose_1_out_0, transpose_2_out_0], &[mul_1_out_0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 3);
        });
    }
}

/// The original's `TestOmitIdentityTranspose`.
#[test]
fn omit_identity_transpose() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let init = b.init_i64(&[1], &[1]);
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0, init], &[reducemax_1_out_0]);
            b.int(reducemax_1, "keepdims", 0);
        } else {
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
            b.ints(reducemax_1, "axes", &[1]);
            b.int(reducemax_1, "keepdims", 0);
        }
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}
