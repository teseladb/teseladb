// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of the reductions, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestReduceSumKeepdimsTrue`.
#[test]
fn reduce_sum_keepdims_true() {
    for opset in [7, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let init = b.init_i64(&[2], &[0, -2]);
            let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, init], &[reducesum_1_out_0]);
            b.int(reducesum_1, "keepdims", 1);
        } else {
            let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0], &[reducesum_1_out_0]);
            b.ints(reducesum_1, "axes", &[0, -2]);
            b.int(reducesum_1, "keepdims", 1);
        }
        let transpose_2 = b.node("Transpose", &[reducesum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsTrue`.
#[test]
fn reduce_sum_empty_axes_keepdims_true() {
    for opset in [7, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 1);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumKeepdimsFalse`.
#[test]
fn reduce_sum_keepdims_false() {
    for opset in [7, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let init = b.init_i64(&[2], &[0, -2]);
            let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, init], &[reducesum_1_out_0]);
            b.int(reducesum_1, "keepdims", 0);
        } else {
            let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0], &[reducesum_1_out_0]);
            b.ints(reducesum_1, "axes", &[0, -2]);
            b.int(reducesum_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducesum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsFalse`.
#[test]
fn reduce_sum_empty_axes_keepdims_false() {
    for opset in [7, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 0);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumKeepdimsTrueOpset15`.
#[test]
fn reduce_sum_keepdims_true_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[2], &[0, -2]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 1);
        let transpose_2 = b.node("Transpose", &[reducesum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsTrueOpset15`.
#[test]
fn reduce_sum_empty_axes_keepdims_true_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[0], &[]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 1);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsTrueNoopEmptyTrueOpset15`.
#[test]
fn reduce_sum_empty_axes_keepdims_true_noop_empty_true_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[0], &[]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 1);
        b.int(reducesum_1, "noop_with_empty_axes", 1);
        let transpose_2 = b.node("Transpose", &[reducesum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsTrueNoopEmptyFalseOpset15`.
#[test]
fn reduce_sum_empty_axes_keepdims_true_noop_empty_false_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[0], &[]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 1);
        b.int(reducesum_1, "noop_with_empty_axes", 0);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumNoAxesInputOpset15`.
#[test]
fn reduce_sum_no_axes_input_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 1);
        b.int(reducesum_1, "noop_with_empty_axes", 0);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumKeepdimsFalseOpset15`.
#[test]
fn reduce_sum_keepdims_false_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[2], &[0, -2]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 0);
        let transpose_2 = b.node("Transpose", &[reducesum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsFalseOpset15`.
#[test]
fn reduce_sum_empty_axes_keepdims_false_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[0], &[]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 0);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsFalseNoopEmptyTrueOpset15`.
#[test]
fn reduce_sum_empty_axes_keepdims_false_noop_empty_true_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[0], &[]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 0);
        b.int(reducesum_1, "noop_with_empty_axes", 1);
        let transpose_2 = b.node("Transpose", &[reducesum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumEmptyAxesKeepdimsFalseNoopEmptyFalseOpset15`.
#[test]
fn reduce_sum_empty_axes_keepdims_false_noop_empty_false_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[0], &[]);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0, const_1], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 0);
        b.int(reducesum_1, "noop_with_empty_axes", 0);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumNoAxesInput_2Opset15`.
#[test]
fn reduce_sum_no_axes_input_2_opset15() {
    {
        let opset = 15;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducesum_1 = b.node("ReduceSum", &[transpose_1_out_0], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 0);
        b.int(reducesum_1, "noop_with_empty_axes", 0);
        b.tolerance(1e-07, 1e-06);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceSumNonconstKeepdimsTrueNoOptOpset13`.
#[test]
fn reduce_sum_nonconst_keepdims_true_no_opt_opset13() {
    {
        let opset = 13;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, Some(&[]));
        b.feed_values(input1_arg, &[], &[-1.0]);
        let const_1 = b.init_i64(&[2], &[0, -1]);
        let transpose_1_out_0 = b.intermediate();
        let add_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Add", &[input1_arg, const_1], &[add_1_out_0]);
        let reducesum_1 =
            b.node("ReduceSum", &[transpose_1_out_0, add_1_out_0], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 1);
        check(b, |_| {});
    }
}

/// The original's `TestReduceSumNonconstKeepdimsFalseNoOptOpset13`.
#[test]
fn reduce_sum_nonconst_keepdims_false_no_opt_opset13() {
    {
        let opset = 13;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, Some(&[]));
        b.feed_values(input1_arg, &[], &[-1.0]);
        let const_1 = b.init_i64(&[2], &[0, -1]);
        let transpose_1_out_0 = b.intermediate();
        let add_1_out_0 = b.intermediate();
        let reducesum_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Add", &[input1_arg, const_1], &[add_1_out_0]);
        let reducesum_1 =
            b.node("ReduceSum", &[transpose_1_out_0, add_1_out_0], &[reducesum_1_out_0]);
        b.int(reducesum_1, "keepdims", 0);
        check(b, |_| {});
    }
}

/// The original's `TestReduceMaxKeepdimsTrue`.
#[test]
fn reduce_max_keepdims_true() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0, axes], &[reducemax_1_out_0]);
            b.int(reducemax_1, "keepdims", 1);
        } else {
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
            b.ints(reducemax_1, "axes", &[0, -2]);
            b.int(reducemax_1, "keepdims", 1);
        }
        let transpose_2 = b.node("Transpose", &[reducemax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceMaxKeepdimsTrueDefaultAxes`.
#[test]
fn reduce_max_keepdims_true_default_axes() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
        b.int(reducemax_1, "keepdims", 1);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceMaxKeepdimsFalse`.
#[test]
fn reduce_max_keepdims_false() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0, axes], &[reducemax_1_out_0]);
            b.int(reducemax_1, "keepdims", 0);
        } else {
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
            b.ints(reducemax_1, "axes", &[0, -2]);
            b.int(reducemax_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducemax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceMaxKeepdimsFalseDefaultAxes`.
#[test]
fn reduce_max_keepdims_false_default_axes() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
        b.int(reducemax_1, "keepdims", 0);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceMax`.
#[test]
fn reduce_max() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            b.node("ReduceMax", &[transpose_1_out_0, axes], &[reducemax_1_out_0]);
        } else {
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
            b.ints(reducemax_1, "axes", &[0, -2]);
        }
        let transpose_2 = b.node("Transpose", &[reducemax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceMaxDefaultAxes`.
#[test]
fn reduce_max_default_axes() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceLogSum`.
#[test]
fn reduce_ops_reduce_log_sum() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducelogsum_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducelogsum_1 =
                b.node("ReduceLogSum", &[transpose_1_out_0, axes], &[reducelogsum_1_out_0]);
            b.int(reducelogsum_1, "keepdims", 0);
        } else {
            let reducelogsum_1 =
                b.node("ReduceLogSum", &[transpose_1_out_0], &[reducelogsum_1_out_0]);
            b.ints(reducelogsum_1, "axes", &[0, -2]);
            b.int(reducelogsum_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducelogsum_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceLogSumExp`.
#[test]
fn reduce_ops_reduce_log_sum_exp() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducelogsumexp_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducelogsumexp_1 =
                b.node("ReduceLogSumExp", &[transpose_1_out_0, axes], &[reducelogsumexp_1_out_0]);
            b.int(reducelogsumexp_1, "keepdims", 0);
        } else {
            let reducelogsumexp_1 =
                b.node("ReduceLogSumExp", &[transpose_1_out_0], &[reducelogsumexp_1_out_0]);
            b.ints(reducelogsumexp_1, "axes", &[0, -2]);
            b.int(reducelogsumexp_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducelogsumexp_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceMax`.
#[test]
fn reduce_ops_reduce_max() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemax_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0, axes], &[reducemax_1_out_0]);
            b.int(reducemax_1, "keepdims", 0);
        } else {
            let reducemax_1 = b.node("ReduceMax", &[transpose_1_out_0], &[reducemax_1_out_0]);
            b.ints(reducemax_1, "axes", &[0, -2]);
            b.int(reducemax_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducemax_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceMean`.
#[test]
fn reduce_ops_reduce_mean() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemean_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducemean_1 =
                b.node("ReduceMean", &[transpose_1_out_0, axes], &[reducemean_1_out_0]);
            b.int(reducemean_1, "keepdims", 0);
        } else {
            let reducemean_1 = b.node("ReduceMean", &[transpose_1_out_0], &[reducemean_1_out_0]);
            b.ints(reducemean_1, "axes", &[0, -2]);
            b.int(reducemean_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducemean_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceMin`.
#[test]
fn reduce_ops_reduce_min() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducemin_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducemin_1 = b.node("ReduceMin", &[transpose_1_out_0, axes], &[reducemin_1_out_0]);
            b.int(reducemin_1, "keepdims", 0);
        } else {
            let reducemin_1 = b.node("ReduceMin", &[transpose_1_out_0], &[reducemin_1_out_0]);
            b.ints(reducemin_1, "axes", &[0, -2]);
            b.int(reducemin_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducemin_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceProd`.
#[test]
fn reduce_ops_reduce_prod() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reduceprod_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reduceprod_1 =
                b.node("ReduceProd", &[transpose_1_out_0, axes], &[reduceprod_1_out_0]);
            b.int(reduceprod_1, "keepdims", 0);
        } else {
            let reduceprod_1 = b.node("ReduceProd", &[transpose_1_out_0], &[reduceprod_1_out_0]);
            b.ints(reduceprod_1, "axes", &[0, -2]);
            b.int(reduceprod_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reduceprod_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceSumSquare`.
#[test]
fn reduce_ops_reduce_sum_square() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducesumsquare_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let init = b.init_i64(&[2], &[0, -2]);
            let reducesumsquare_1 =
                b.node("ReduceSumSquare", &[transpose_1_out_0, init], &[reducesumsquare_1_out_0]);
            b.int(reducesumsquare_1, "keepdims", 0);
        } else {
            let reducesumsquare_1 =
                b.node("ReduceSumSquare", &[transpose_1_out_0], &[reducesumsquare_1_out_0]);
            b.ints(reducesumsquare_1, "axes", &[0, -2]);
            b.int(reducesumsquare_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducesumsquare_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceL1`.
#[test]
fn reduce_ops_reduce_l1() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducel1_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducel1_1 = b.node("ReduceL1", &[transpose_1_out_0, axes], &[reducel1_1_out_0]);
            b.int(reducel1_1, "keepdims", 0);
        } else {
            let reducel1_1 = b.node("ReduceL1", &[transpose_1_out_0], &[reducel1_1_out_0]);
            b.ints(reducel1_1, "axes", &[0, -2]);
            b.int(reducel1_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducel1_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestReduceOpsReduceL2`.
#[test]
fn reduce_ops_reduce_l2() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[-1, 4, -1, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let reducel2_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        if b.opset() >= 18 {
            let axes = b.init_i64(&[2], &[0, -2]);
            let reducel2_1 = b.node("ReduceL2", &[transpose_1_out_0, axes], &[reducel2_1_out_0]);
            b.int(reducel2_1, "keepdims", 0);
        } else {
            let reducel2_1 = b.node("ReduceL2", &[transpose_1_out_0], &[reducel2_1_out_0]);
            b.ints(reducel2_1, "axes", &[0, -2]);
            b.int(reducel2_1, "keepdims", 0);
        }
        let transpose_2 = b.node("Transpose", &[reducel2_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[1, 0]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}
