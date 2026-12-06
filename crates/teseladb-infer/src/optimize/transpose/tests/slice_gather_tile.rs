// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases of Slice, Gather and Tile, generated from its test file by the lane's translator.

use super::*;
use crate::tensor::DataType;

/// The original's `TestSlice`.
#[test]
fn slice() {
    {
        let opset = 7;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let slice_1 = b.node("Slice", &[transpose_1_out_0], &[slice_1_out_0]);
        b.ints(slice_1, "axes", &[2]);
        b.ints(slice_1, "starts", &[1]);
        b.ints(slice_1, "ends", &[-1]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceNoAxes`.
#[test]
fn slice_no_axes() {
    {
        let opset = 7;
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let slice_1 = b.node("Slice", &[transpose_1_out_0], &[slice_1_out_0]);
        b.ints(slice_1, "starts", &[1, -3, 0, 0]);
        b.ints(slice_1, "ends", &[2, 4, 10, 10]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceOpset15`.
#[test]
fn slice_opset15() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[1], &[1]);
        let const_2 = b.init_i64(&[1], &[-1]);
        let const_3 = b.init_i64(&[1], &[2]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2, const_3], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceNoAxesOpset15`.
#[test]
fn slice_no_axes_opset15() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[4], &[1, -3, 0, 0]);
        let const_2 = b.init_i64(&[4], &[2, 4, 10, 10]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceNegativeAxesInt32`.
#[test]
fn slice_negative_axes_int32() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i32(&[2], &[1, -3]);
        let const_2 = b.init_i32(&[2], &[2, 4]);
        let const_3 = b.init_i32(&[2], &[1, -2]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2, const_3], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceStepsInt32`.
#[test]
fn slice_steps_int32() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i32(&[2], &[1, 4]);
        let const_2 = b.init_i32(&[2], &[2, -3]);
        let const_3 = b.init_i32(&[2], &[1, -2]);
        let const_4 = b.init_i32(&[2], &[2, -1]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2, const_3, const_4], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceNegativeAxes`.
#[test]
fn slice_negative_axes() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[2], &[1, -3]);
        let const_2 = b.init_i64(&[2], &[2, 4]);
        let const_3 = b.init_i64(&[2], &[1, -2]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2, const_3], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceSteps`.
#[test]
fn slice_steps() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let const_1 = b.init_i64(&[2], &[1, 4]);
        let const_2 = b.init_i64(&[2], &[2, -3]);
        let const_3 = b.init_i64(&[2], &[1, -2]);
        let const_4 = b.init_i64(&[2], &[2, -1]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2, const_3, const_4], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceNonconstNoOpt`.
#[test]
fn slice_nonconst_no_opt() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, Some(&[2]));
        b.feed_values(input1_arg, &[2], &[1.0, -2.0]);
        let const_1 = b.init_i64(&[2], &[1, -3]);
        let const_2 = b.init_i64(&[2], &[2, 4]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2, input1_arg], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |_| {});
    }
}

/// The original's `TestSliceNonconstInt32NoOpt`.
#[test]
fn slice_nonconst_int32_no_opt() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I32, Some(&[2]));
        b.feed_values(input1_arg, &[2], &[1.0, -2.0]);
        let const_1 = b.init_i32(&[2], &[1, -3]);
        let const_2 = b.init_i32(&[2], &[2, 4]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, const_1, const_2, input1_arg], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |_| {});
    }
}

/// The original's `TestSliceDefaultAxesNonconstStarts`.
#[test]
fn slice_default_axes_nonconst_starts() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, Some(&[4]));
        b.feed_values(input1_arg, &[4], &[1.0, -3.0, 0.0, 0.0]);
        let input2_arg = b.input(DataType::I64, Some(&[4]));
        b.feed_values(input2_arg, &[4], &[2.0, 4.0, 10.0, 10.0]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, input1_arg, input2_arg], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceDefaultAxesNonconstStartsUnknownLengthNoOpt`.
#[test]
fn slice_default_axes_nonconst_starts_unknown_length_no_opt() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, None);
        b.feed_values(input1_arg, &[4], &[1.0, -3.0, 0.0, 0.0]);
        let input2_arg = b.input(DataType::I64, None);
        b.feed_values(input2_arg, &[4], &[2.0, 4.0, 10.0, 10.0]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, input1_arg, input2_arg], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |_| {});
    }
}

/// The original's `TestSliceDefaultAxesNonconstStartsInt32`.
#[test]
fn slice_default_axes_nonconst_starts_int32() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I32, Some(&[4]));
        b.feed_values(input1_arg, &[4], &[1.0, -3.0, 0.0, 0.0]);
        let input2_arg = b.input(DataType::I32, Some(&[4]));
        b.feed_values(input2_arg, &[4], &[2.0, 4.0, 10.0, 10.0]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, input1_arg, input2_arg], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestSliceDefaultAxesNonconstStartsUnknownLengthInt32NoOpt`.
#[test]
fn slice_default_axes_nonconst_starts_unknown_length_int32_no_opt() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let input1_arg = b.input(DataType::I32, None);
        b.feed_values(input1_arg, &[4], &[1.0, -3.0, 0.0, 0.0]);
        let input2_arg = b.input(DataType::I32, None);
        b.feed_values(input2_arg, &[4], &[2.0, 4.0, 10.0, 10.0]);
        let transpose_1_out_0 = b.intermediate();
        let slice_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Slice", &[transpose_1_out_0, input1_arg, input2_arg], &[slice_1_out_0]);
        let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |_| {});
    }
}

/// The original's `TestGatherScalarIndices`.
#[test]
fn gather_scalar_indices() {
    for opset in [13, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let indices_const = b.init_i64(&[], &[2]);
        let transpose_1_out_0 = b.intermediate();
        let gather_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let gather_1 = b.node("Gather", &[transpose_1_out_0, indices_const], &[gather_1_out_0]);
        b.int(gather_1, "axis", 2);
        let transpose_2 = b.node("Transpose", &[gather_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestGatherNegativeAxis`.
#[test]
fn gather_negative_axis() {
    for opset in [13, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let indices_const = b.init_i64(&[], &[0]);
        let transpose_1_out_0 = b.intermediate();
        let gather_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let gather_1 = b.node("Gather", &[transpose_1_out_0, indices_const], &[gather_1_out_0]);
        b.int(gather_1, "axis", -1);
        let transpose_2 = b.node("Transpose", &[gather_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestGatherRank1IndicesNoOpt`.
#[test]
fn gather_rank1_indices_no_opt() {
    for opset in [13, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let indices_const = b.init_i64(&[1], &[2]);
        let transpose_1_out_0 = b.intermediate();
        let gather_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let gather_1 = b.node("Gather", &[transpose_1_out_0, indices_const], &[gather_1_out_0]);
        b.int(gather_1, "axis", 2);
        let transpose_2 = b.node("Transpose", &[gather_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 1, 3, 2]);
        check(b, |g| {
            assert_eq!(count(g, "Transpose"), 2);
            assert_eq!(count(g, "Gather"), 1);
            assert_eq!(sorted_perms(g), [vec![0, 1, 3, 2], vec![0, 3, 1, 2]]);
        });
    }
}

/// The original's `TestGatherNonconstIndicesNoOpt`.
#[test]
fn gather_nonconst_indices_no_opt() {
    for opset in [13, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
        b.feed_range(input0_arg, &[2, 4, 6, 5], 0.0, 1.0);
        let indices_arg = b.input(DataType::I64, Some(&[]));
        b.feed_values(indices_arg, &[], &[2.0]);
        let transpose_1_out_0 = b.intermediate();
        let gather_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        let gather_1 = b.node("Gather", &[transpose_1_out_0, indices_arg], &[gather_1_out_0]);
        b.int(gather_1, "axis", 2);
        let transpose_2 = b.node("Transpose", &[gather_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 1]);
        check(b, |g| {
            assert_eq!(count(g, "Transpose"), 2);
            assert_eq!(count(g, "Gather"), 1);
            assert_eq!(sorted_perms(g), [vec![0, 2, 1], vec![0, 3, 1, 2]]);
        });
    }
}

/// The original's `TestSliceUnexpectedAxesTypeNoOpt`: the axes become a weight of 8-bit integers after the inference.
#[test]
fn slice_unexpected_axes_type_no_opt() {
    let mut b = TestBuilder::new(18);
    let input = b.input(DataType::F32, Some(&[2, 4, 6, 5]));
    b.feed_range(input, &[2, 4, 6, 5], 0.0, 1.0);
    let starts = b.init_i64(&[1], &[1]);
    let ends = b.init_i64(&[1], &[-1]);
    let axes = b.init_i64(&[1], &[2]);
    let transpose_out = b.intermediate();
    let slice_out = b.intermediate();
    let output = b.output();
    let transpose = b.node("Transpose", &[input], &[transpose_out]);
    b.ints(transpose, "perm", &[0, 3, 1, 2]);
    b.node("Slice", &[transpose_out, starts, ends, axes], &[slice_out]);
    let output_transpose = b.node("Transpose", &[slice_out], &[output]);
    b.ints(output_transpose, "perm", &[0, 2, 3, 1]);
    check_with_int8_weight(b, axes, 1, |g| {
        assert_eq!(count(g, "Transpose"), 2);
    });
}

/// The original's `TestSliceDefaultAxesStartsLengthExceedsRankNoOpt`: 3 starts for a Transpose of rank 2.
#[test]
fn slice_default_axes_starts_length_exceeds_rank_no_opt() {
    let mut b = TestBuilder::new(18);
    let input0_arg = b.input(DataType::F32, None);
    b.feed_range(input0_arg, &[2, 4], 0.0, 1.0);
    let input1_arg = b.input(DataType::I64, Some(&[3]));
    b.feed_values(input1_arg, &[3], &[0.0, 0.0, 0.0]);
    let input2_arg = b.input(DataType::I64, Some(&[3]));
    b.feed_values(input2_arg, &[3], &[1.0, 1.0, 1.0]);
    let transpose_1_out_0 = b.intermediate();
    let slice_1_out_0 = b.intermediate();
    let transpose_2_out_0 = b.output();
    let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
    b.ints(transpose_1, "perm", &[1, 0]);
    b.node("Slice", &[transpose_1_out_0, input1_arg, input2_arg], &[slice_1_out_0]);
    let transpose_2 = b.node("Transpose", &[slice_1_out_0], &[transpose_2_out_0]);
    b.ints(transpose_2, "perm", &[1, 0]);
    check(b, |g| {
        assert_eq!(count(g, "Transpose"), 2);
    });
}

/// The original's `TestTile`.
#[test]
fn tile() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, -1, 6, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let const_1 = b.init_i64(&[4], &[1, 2, 1, 3]);
        let transpose_1_out_0 = b.intermediate();
        let tile_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Tile", &[transpose_1_out_0, const_1], &[tile_1_out_0]);
        let transpose_2 = b.node("Transpose", &[tile_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}

/// The original's `TestTileRepeatsRankMismatchNoOpt` with constant repeats of `repeats` values for a Transpose of rank
/// 4 and an input of no shape: the handler leaves both Transposes.
fn tile_repeats_rank_mismatch(repeats: &[i64]) {
    let mut b = TestBuilder::new(18);
    let input0_arg = b.input(DataType::F32, None);
    b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
    let const_1 = b.init_i64(&[repeats.len()], repeats);
    let transpose_1_out_0 = b.intermediate();
    let tile_1_out_0 = b.intermediate();
    let transpose_2_out_0 = b.output();
    let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
    b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
    b.node("Tile", &[transpose_1_out_0, const_1], &[tile_1_out_0]);
    let transpose_2 = b.node("Transpose", &[tile_1_out_0], &[transpose_2_out_0]);
    b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
    check(b, |g| {
        assert_eq!((count(g, "Transpose"), count(g, "Tile")), (2, 1), "repeats {repeats:?}");
    });
}

/// The original's `TestTileRepeatsRankMismatchNoOpt`: 2 repeats.
#[test]
fn tile_repeats_rank_mismatch_no_opt() {
    tile_repeats_rank_mismatch(&[1, 2]);
}

/// Its other half: 5 repeats, more than the rank, which the handler would cut to 4 and so change the result.
#[test]
fn tile_repeats_longer_than_rank_no_opt() {
    tile_repeats_rank_mismatch(&[1, 2, 1, 3, 1]);
}

/// The original's `TestTileNonconstReps`.
#[test]
fn tile_nonconst_reps() {
    for opset in [15, 18, 23] {
        let mut b = TestBuilder::new(opset);
        let input0_arg = b.input(DataType::F32, Some(&[2, -1, 6, 3]));
        b.feed_range(input0_arg, &[2, 4, 6, 3], 0.0, 1.0);
        let input1_arg = b.input(DataType::I64, None);
        b.feed_values(input1_arg, &[4], &[1.0, 2.0, 1.0, 3.0]);
        let transpose_1_out_0 = b.intermediate();
        let tile_1_out_0 = b.intermediate();
        let transpose_2_out_0 = b.output();
        let transpose_1 = b.node("Transpose", &[input0_arg], &[transpose_1_out_0]);
        b.ints(transpose_1, "perm", &[0, 3, 1, 2]);
        b.node("Tile", &[transpose_1_out_0, input1_arg], &[tile_1_out_0]);
        let transpose_2 = b.node("Transpose", &[tile_1_out_0], &[transpose_2_out_0]);
        b.ints(transpose_2, "perm", &[0, 2, 3, 1]);
        check(b, |g| {
            assert_eq!(transpose_cost(g), 0);
        });
    }
}
