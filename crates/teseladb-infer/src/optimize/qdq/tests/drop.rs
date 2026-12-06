// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of the rules of level 2 that drop the DQ and Q around an operator that moves data alone:
//! `Gather`, `ReshapeDropQDQ`, `MaxpoolDontDropQDQForNegativeScale`, `MaxpoolDropQDQOpset22`, `SqueezeDropQDQ`,
//! `UnsqueezeDropQDQ`, `FlattenDropQDQ`, `ExpandDropQDQ`, `TileDropQDQ`, `SliceDropQDQ`, `GatherElementsDropQDQ` and
//! `ReduceExtremumDropQDQ`.

use super::{Options, QdqBuilder, count, dq_count, level2, q_count};
use crate::model::AttrValue;
use crate::tensor::DataType;

const I8: DataType = DataType::I8;
const U8: DataType = DataType::U8;
const I16: DataType = DataType::I16;
const U16: DataType = DataType::U16;
const I64: DataType = DataType::I64;

/// `1 + (max + min) / 2` of a type, as the original's tests write zero points.
fn zero_point(dtype: DataType) -> f64 {
    let (min, max): (i64, i64) = match dtype {
        DataType::I8 => (i8::MIN.into(), i8::MAX.into()),
        DataType::U8 => (0, u8::MAX.into()),
        DataType::I16 => (i16::MIN.into(), i16::MAX.into()),
        _ => (0, u16::MAX.into()),
    };
    (1 + (max + min) / 2) as f64
}

/// A quantized input of `shape`, a DQ of `scale`, the operator `build` adds on its output, and a Q of the same scale
/// and zero point to the graph output; the graph after level 2.
fn drop_case(
    dtype: DataType,
    shape: &[usize],
    (scale, contrib, opset): (f32, bool, i64),
    build: impl FnOnce(&mut QdqBuilder, &str, &str),
) -> crate::model::Graph {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(dtype, shape);
    let output = t.output();
    let zp = Some((dtype, zero_point(dtype)));
    let (dq_output, op_output) = (t.intermediate(), t.intermediate());
    t.dq(&input, scale, zp, &dq_output);
    build(&mut t, &dq_output, &op_output);
    t.q(&op_output, scale, zp, &output);
    let (mut g, mut w) = t.build();
    level2(&mut g, &mut w, Options::default());
    g
}

/// The operator is left alone, without its DQ and Q, or with them when `kept`.
fn assert_dropped(g: &crate::model::Graph, op: &str, contrib: bool, kept: bool) {
    assert_eq!(count(g, op), 1, "{op}");
    let left = usize::from(kept);
    assert_eq!((q_count(g, contrib), dq_count(g, contrib)), (left, left), "{op} contrib {contrib}");
}

/// The 8-bit and 16-bit cases most of the original's tests run: `i8` of the standard and the contrib domain, and
/// `i16` and `u16` of both at the opsets the original gives them.
fn type_cases(default_opset: i64, contrib_opset: i64) -> Vec<(DataType, bool, i64)> {
    vec![
        (I8, false, default_opset),
        (I8, true, contrib_opset),
        (I16, true, contrib_opset),
        (U16, true, contrib_opset),
        (I16, false, 21),
        (U16, false, 21),
    ]
}

#[test]
fn gather() {
    for (dtype, contrib, opset) in
        [(I8, false, 12), (I8, true, 12), (I16, true, 12), (I16, false, 21)]
    {
        let mut t = QdqBuilder::new(opset, contrib);
        let indices = t.input(I64, &[12, 37]);
        let output = t.output();
        let weight = t.initializer(dtype, &[24, 12], &[1.0; 288]);
        let (dq_w, gather_output) = (t.intermediate(), t.intermediate());
        t.dq(&weight, 0.003, Some((dtype, 1.0)), &dq_w);
        t.node("Gather", &[&dq_w, &indices], &[&gather_output]);
        t.q(&gather_output, 0.003, Some((dtype, 1.0)), &output);
        let (mut g, mut w) = t.build();
        level2(&mut g, &mut w, Options::default());
        assert_dropped(&g, "Gather", contrib, false);
    }
}

#[test]
fn reshape_drop_qdq() {
    for (dtype, contrib, opset) in type_cases(12, 12) {
        let g = drop_case(dtype, &[1, 3, 2, 2], (0.003, contrib, opset), |t, dq, out| {
            let shape = t.initializer(I64, &[2], &[1.0, 12.0]);
            t.node("Reshape", &[dq, &shape], &[out]);
        });
        assert_dropped(&g, "Reshape", contrib, false);
    }
}

#[test]
fn maxpool_dont_drop_qdq_for_negative_scale() {
    for dtype in [I8, U8, I16, U16] {
        let g = drop_case(dtype, &[1, 17, 17, 3], (-0.003, false, 21), |t, dq, out| {
            let pool = t.node("MaxPool", &[dq], &[out]);
            t.attribute(pool, "auto_pad", AttrValue::String(b"VALID".to_vec()));
            t.attribute(pool, "kernel_shape", AttrValue::Ints(vec![2, 2]));
        });
        assert_dropped(&g, "MaxPool", false, true);
    }
}

#[test]
fn maxpool_drop_qdq_opset22() {
    let mut t = QdqBuilder::new(22, false);
    let input = t.input(U8, &[1, 17, 17, 3]);
    let (dq_output, pool_output, output) = (t.intermediate(), t.intermediate(), t.output());
    t.dq(&input, 0.003, Some((U8, 128.0)), &dq_output);
    let pool = t.node("MaxPool", &[&dq_output], &[&pool_output]);
    t.attribute(pool, "kernel_shape", AttrValue::Ints(vec![2, 2]));
    t.q(&pool_output, 0.003, Some((U8, 128.0)), &output);
    let (mut g, mut w) = t.build();
    level2(&mut g, &mut w, Options::default());
    assert_dropped(&g, "MaxPool", false, false);
}

fn squeeze_unsqueeze(op: &str) {
    for (dtype, contrib, opset) in type_cases(13, 13) {
        let g = drop_case(dtype, &[1, 3, 2, 2], (0.003, contrib, opset), |t, dq, out| {
            let axes = t.initializer(I64, &[1], &[0.0]);
            t.node(op, &[dq, &axes], &[out]);
        });
        assert_dropped(&g, op, contrib, false);
    }
}

#[test]
fn squeeze_drop_qdq() {
    squeeze_unsqueeze("Squeeze");
}

#[test]
fn unsqueeze_drop_qdq() {
    squeeze_unsqueeze("Unsqueeze");
}

#[test]
fn flatten_drop_qdq() {
    for axis in [0, 1, 3] {
        for (dtype, contrib, opset) in type_cases(21, 13) {
            let g = drop_case(dtype, &[1, 3, 2, 2], (0.003, contrib, opset), |t, dq, out| {
                let flatten = t.node("Flatten", &[dq], &[out]);
                t.attribute(flatten, "axis", AttrValue::Int(axis));
            });
            assert_dropped(&g, "Flatten", contrib, false);
        }
    }
}

#[test]
fn expand_drop_qdq() {
    for (dtype, contrib, opset) in type_cases(21, 13) {
        let g = drop_case(dtype, &[1, 3, 1, 1], (0.003, contrib, opset), |t, dq, out| {
            let shape = t.initializer(I64, &[4], &[1.0, 3.0, 7.0, 13.0]);
            t.node("Expand", &[dq, &shape], &[out]);
        });
        assert_dropped(&g, "Expand", contrib, false);
    }
}

#[test]
fn tile_drop_qdq() {
    for (dtype, contrib, opset) in type_cases(21, 13) {
        let g = drop_case(dtype, &[1, 3, 2, 2], (0.003, contrib, opset), |t, dq, out| {
            let repeats = t.initializer(I64, &[4], &[1.0, 1.0, 3.0, 3.0]);
            t.node("Tile", &[dq, &repeats], &[out]);
        });
        assert_dropped(&g, "Tile", contrib, false);
    }
}

#[test]
fn slice_drop_qdq() {
    for (dtype, contrib, opset) in type_cases(21, 13) {
        let g = drop_case(dtype, &[1, 3, 5, 5], (0.003, contrib, opset), |t, dq, out| {
            let starts = t.initializer(I64, &[4], &[0.0, 1.0, 1.0, 1.0]);
            let ends = t.initializer(I64, &[4], &[1.0, 3.0, 4.0, 4.0]);
            t.node("Slice", &[dq, &starts, &ends], &[out]);
        });
        assert_dropped(&g, "Slice", contrib, false);
    }
}

#[test]
fn gather_elements_drop_qdq() {
    for (dtype, contrib, opset) in type_cases(21, 13) {
        let g = drop_case(dtype, &[3, 3], (0.003, contrib, opset), |t, dq, out| {
            let indices = t.initializer(I64, &[2, 3], &[1.0, 2.0, 0.0, 2.0, 0.0, 0.0]);
            t.node("GatherElements", &[dq, &indices], &[out]);
        });
        assert_dropped(&g, "GatherElements", contrib, false);
    }
}

#[test]
fn reduce_extremum_drop_qdq() {
    for (scale, dropped) in [(0.003, true), (-0.003, false)] {
        for op in ["ReduceMin", "ReduceMax"] {
            for (contrib, opset) in [(false, 21), (true, 13)] {
                let g = drop_case(I8, &[3, 3], (scale, contrib, opset), |t, dq, out| {
                    t.node(op, &[dq], &[out]);
                });
                assert_dropped(&g, op, contrib, !dropped);
            }
        }
    }
}
