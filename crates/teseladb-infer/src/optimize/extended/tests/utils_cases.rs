//! The helpers of the encoder fusions (026 T374, FR-126) on values the fusions' graphs do not reach: a `Shape` with an
//! `end`, floats that are not finite, the bounds of a `Clip` that may change, shapes of any size, and the removal of a
//! node read twice by the same node or that reads a value nothing writes.

use crate::model::AttrValue;
use crate::optimize::extended::utils::{
    clip_constant_min_max, is_full_shape_node, is_initializer_with_expected_value,
    remove_nodes_with_one_output_bottom_up, scalar_initializer_f32, validate_shape,
};
use crate::optimize::graph_edit::Editor;
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

#[test]
fn a_shape_node_with_an_end_is_full_only_to_the_largest_integer() {
    let mut b = Builder::named("shape_end");
    b.input("x", ty(DataType::F32, &[2, 3]));
    let full = b.node_in("", 21, "full", "Shape", &["x"], &["s1"]);
    b.attribute(full, "end", AttrValue::Int(i64::MAX));
    let part = b.node_in("", 21, "part", "Shape", &["x"], &["s2"]);
    b.attribute(part, "end", AttrValue::Int(1));
    assert!(is_full_shape_node(&b.graph.nodes[full]));
    assert!(!is_full_shape_node(&b.graph.nodes[part]));
}

/// A graph whose only value `s` is a constant scalar of `dtype` with the bytes `data`.
fn scalar(dtype: DataType, data: Vec<u8>) -> (Editor, Vec<crate::model::Weight<'static>>, u32) {
    let mut b = Builder::named("scalar");
    let s = b.weight("s", dtype, &[], data);
    (Editor::new(b.graph), b.weights, s)
}

#[test]
fn expected_floats_that_are_not_finite() {
    let f32s = |v: f32| scalar(DataType::F32, v.to_le_bytes().to_vec());
    let f64s = |v: f64| scalar(DataType::F64, v.to_le_bytes().to_vec());
    let is = |(g, w, s): (Editor, Vec<crate::model::Weight<'static>>, u32), e: f32| {
        is_initializer_with_expected_value(&g, &w, Some(s), e)
    };
    assert!(is(f32s(f32::INFINITY), f32::INFINITY));
    assert!(is(f32s(f32::NEG_INFINITY), f32::NEG_INFINITY));
    assert!(!is(f32s(f32::NEG_INFINITY), f32::INFINITY));
    assert!(!is(f32s(f32::INFINITY), 1.0));
    assert!(!is(f32s(f32::NAN), f32::INFINITY));
    assert!(!is(f32s(f32::NAN), 1.0));
    assert!(is(f64s(2.0), 2.0));
    assert!(!is(f64s(f64::NAN), 2.0));
    assert!(!is(f64s(f64::INFINITY), f32::INFINITY));
    assert!(!is(f64s(3.0), 2.0));
    // A scalar of no bytes has no first element.
    assert!(!is(scalar(DataType::F32, Vec::new()), 0.0));
    // An integer scalar is not a float.
    assert!(!is(scalar(DataType::I32, 2i32.to_le_bytes().to_vec()), 2.0));
    let (g, w, s) = scalar(DataType::I32, 2i32.to_le_bytes().to_vec());
    assert_eq!(scalar_initializer_f32(&g, &w, Some(s), true), None);
}

/// `Clip(x, min, max)` at opset 13 whose `min` the builder `min` writes.
fn clip(min: impl Fn(&mut Builder)) -> Option<(f32, f32)> {
    let mut b = Builder::named("clip");
    b.input("x", ty(DataType::F32, &[4]));
    b.f32_weight("max", &[], &[6.0]);
    min(&mut b);
    let clip = b.node("clip", "Clip", &["x", "min", "max"], &["y"]);
    b.output("y");
    let g = Editor::new(b.graph);
    clip_constant_min_max(&g, &b.weights, clip)
}

/// `min = DequantizeLinear(q, scale, zp)` of constants of the given types and dimensions.
fn dq_min(
    b: &mut Builder,
    q: (DataType, &[usize]),
    scale: (DataType, &[usize]),
    zp: (DataType, &[usize]),
) {
    let bytes =
        |dtype: DataType, dims: &[usize]| vec![1u8; dtype.size() * dims.iter().product::<usize>()];
    b.weight("q", q.0, q.1, bytes(q.0, q.1));
    b.weight("scale", scale.0, scale.1, bytes(scale.0, scale.1));
    b.weight("zp", zp.0, zp.1, bytes(zp.0, zp.1));
    b.node("dq", "DequantizeLinear", &["q", "scale", "zp"], &["min"]);
}

#[test]
fn clip_bounds_that_may_change() {
    assert_eq!(clip(|b| _ = b.f32_weight("min", &[], &[0.0])), Some((0.0, 6.0)));
    // A constant of two elements, or of integers.
    assert_eq!(clip(|b| _ = b.f32_weight("min", &[2], &[0.0, 1.0])), None);
    assert_eq!(clip(|b| _ = b.weight("min", DataType::I32, &[], vec![0; 4])), None);
    // A value another operator writes.
    assert_eq!(
        clip(|b| {
            b.f32_weight("c", &[], &[1.0]);
            b.node("neg", "Neg", &["c"], &["min"]);
        }),
        None
    );
    let (u8s, f32s, one): (DataType, DataType, &[usize]) = (DataType::U8, DataType::F32, &[]);
    assert!(clip(|b| dq_min(b, (u8s, one), (f32s, one), (u8s, one))).is_some());
    for (q, scale, zp) in [
        ((u8s, &[2][..]), (f32s, one), (u8s, one)),
        ((u8s, one), (f32s, &[2][..]), (u8s, one)),
        ((u8s, one), (f32s, one), (u8s, &[2][..])),
        ((u8s, one), (DataType::F64, one), (u8s, one)),
        ((u8s, one), (f32s, one), (f32s, one)),
        ((f32s, one), (f32s, one), (u8s, one)),
    ] {
        assert_eq!(clip(|b| dq_min(b, q, scale, zp)), None, "{q:?} {scale:?} {zp:?}");
    }
}

#[test]
fn a_shape_matches_any_size_where_zero_or_less_is_expected() {
    let mut b = Builder::named("shape");
    let x = b.input("x", ty(DataType::F32, &[2, 3]));
    let g = Editor::new(b.graph);
    assert!(validate_shape(&g, Some(x), &[-1, 3]));
    assert!(validate_shape(&g, Some(x), &[0, 3]));
    assert!(!validate_shape(&g, Some(x), &[-1, 4]));
}

#[test]
fn removal_up_from_a_node_that_reads_one_parent_twice() {
    let mut b = Builder::named("twice");
    b.input("x", ty(DataType::F32, &[2]));
    b.node("neg", "Neg", &["x"], &["n"]);
    let add = b.node("add", "Add", &["n", "n"], &["a"]);
    b.node("other", "Abs", &["x"], &["y"]);
    b.output("y");
    let mut g = Editor::new(b.graph);
    assert!(remove_nodes_with_one_output_bottom_up(&mut g, add));
    let left: Vec<String> =
        g.node_indices().iter().filter_map(|&i| g.node(i)).map(|n| n.op_type.clone()).collect();
    assert_eq!(left, ["Abs"]);
}

#[test]
fn removal_up_from_a_node_that_reads_a_value_nothing_writes() {
    let mut b = Builder::named("dangling");
    b.input("x", ty(DataType::F32, &[2]));
    let add = b.node("add", "Add", &["x", "nowhere"], &["a"]);
    b.node("other", "Abs", &["x"], &["y"]);
    b.output("y");
    let mut g = Editor::new(b.graph);
    assert!(remove_nodes_with_one_output_bottom_up(&mut g, add));
    assert!(g.node(add).is_none());
}
