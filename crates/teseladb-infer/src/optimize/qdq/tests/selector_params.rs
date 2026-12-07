//! The selectors of level 2 against parameters the group builder does not make: a scale or zero point of another
//! type, a scale of unknown shape or of no value, a Clip read by no Q, and Q nodes that are not all the readers of the
//! node.

use super::QdqBuilder;
use super::element_bytes;
use super::groups::{Group, In, Out, P, group, group21};
use crate::model::AttrValue;
use crate::optimize::graph_edit::Editor;
use crate::optimize::qdq::{
    GemmNodeGroupSelector, SplitNodeGroupSelector, UnaryNodeGroupSelector,
    is_clip_made_redundant_by_q,
};
use crate::tensor::DataType::{self, F32, F64, I8, I32, U8};

/// The weight read at input `k` of node `node`, given type `dtype` and the single value `value`.
fn retype_input(g: &mut Group, node: usize, k: usize, dtype: DataType, value: f64) {
    let id = g.e.node(node).and_then(|n| n.inputs[k]).expect("the input");
    let name = g.e.value_name(id).to_string();
    let weight = g.w.iter_mut().find(|w| w.name == name).expect("a weight");
    weight.dtype = dtype;
    weight.data = element_bytes(dtype, value).into();
}

fn producer(g: &Group, k: usize) -> usize {
    g.e.input_node(g.node, k).expect("a DQ feeds the input")
}

#[test]
fn qs_that_are_not_all_the_readers_of_the_node_are_no_group() {
    // A Split whose first output two Q nodes read and whose second a Relu reads: as many Q nodes as outputs, fewer
    // than the edges out of the node.
    let mut t = QdqBuilder::new(21, false);
    let x = super::groups::dq_of_input(&mut t, U8, &[4]);
    let (a, b) = (t.intermediate(), t.intermediate());
    let split = t.node("Split", &[&x], &[&a, &b]);
    t.attribute(split, "axis", AttrValue::Int(0));
    t.attribute(split, "num_outputs", AttrValue::Int(2));
    for _ in 0..2 {
        let y = t.output();
        t.q(&a, 0.5, Some((U8, 0.0)), &y);
    }
    let r = t.output();
    t.node("Relu", &[&b], &[&r]);
    let (graph, w) = t.build();
    let g = Group { e: Editor::new(graph), w, node: split };
    assert!(!g.takes(&SplitNodeGroupSelector::default()));
}

#[test]
fn a_relu_read_by_no_q_is_no_group() {
    let mut t = QdqBuilder::new(21, false);
    let x = super::groups::dq_of_input(&mut t, U8, &[4]);
    let (s, r, y) = (t.intermediate(), t.intermediate(), t.output());
    let node = t.node("Sigmoid", &[&x], &[&s]);
    t.node("Relu", &[&s], &[&r]);
    t.node("Sigmoid", &[&r], &[&y]);
    let (graph, w) = t.build();
    let g = Group { e: Editor::new(graph), w, node };
    assert!(g.by(&UnaryNodeGroupSelector::default()).is_none());
}

#[test]
fn a_q_of_a_scale_of_another_type_makes_no_relu_redundant() {
    let mut t = QdqBuilder::new(21, false);
    let x = t.input(F32, &[4]);
    let relu = t.intermediate();
    let relu_node = t.node("Relu", &[&x], &[&relu]);
    let y = t.output();
    let q = t.q(&relu, 0.5, Some((U8, 0.0)), &y);
    let (graph, w) = t.build();
    let mut g = Group { e: Editor::new(graph), w, node: relu_node };
    assert!(is_clip_made_redundant_by_q(&g.e, &g.w, relu_node, q));
    retype_input(&mut g, q, 1, F64, 0.5);
    assert!(!is_clip_made_redundant_by_q(&g.e, &g.w, relu_node, q));
}

fn conv() -> Group {
    let scalar = |v: &'static [f64]| P::Const(&[], v);
    let x = In::DqWith(U8, &[1, 1, 3, 3], scalar(&[0.5]), scalar(&[0.0]), None);
    let weight = In::DqWith(U8, &[2, 1, 1, 1], scalar(&[0.25]), scalar(&[0.0]), None);
    let bias = In::DqWith(I32, &[2], scalar(&[0.125]), scalar(&[0.0]), None);
    group21("Conv", &[x, weight, bias], &[Out::Q(U8)])
}

#[test]
fn conv_takes_f32_scales_and_an_i32_zero_point_of_the_bias() {
    assert!(conv().managed().is_some());
    let mut g = conv();
    let x_dq = producer(&g, 0);
    retype_input(&mut g, x_dq, 1, F64, 0.5);
    assert_eq!(g.managed(), None);
    let mut g = conv();
    let bias_dq = producer(&g, 2);
    retype_input(&mut g, bias_dq, 2, I8, 0.0);
    assert_eq!(g.managed(), None);
}

const A: In<'static> = In::Dq(U8, &[2, 3]);
const B: In<'static> = In::Dq(U8, &[3, 4]);

fn gemm(a: In<'_>, b: In<'_>) -> Group {
    group(21, "Gemm", &[a, b], &[Out::Q(U8)], &[])
}

#[test]
fn gemm_takes_scales_of_known_shape_and_zero_points_that_fit() {
    let gemm_selector = GemmNodeGroupSelector::default();
    assert!(gemm(A, B).takes(&gemm_selector));
    // A scale of A of no value: nothing to check of it.
    let mut g = gemm(A, B);
    let a_dq = producer(&g, 0);
    g.e.node_mut(a_dq).expect("the DQ").inputs[1] = None;
    assert!(g.takes(&gemm_selector));
    // A scale of A of unknown shape.
    let mut g = gemm(A, B);
    let a_dq = producer(&g, 0);
    let scale = g.e.node(a_dq).and_then(|n| n.inputs[1]).expect("the scale");
    g.e.values[scale as usize].ty = None;
    assert!(!g.takes(&gemm_selector));
    // A zero point of A that is not a scalar.
    let zeros2 = P::Const(&[2], &[0.0, 0.0]);
    let a = In::DqWith(U8, &[2, 3], P::Const(&[], &[0.5]), zeros2, None);
    assert!(!gemm(a, B).takes(&gemm_selector));
    // A zero point of B of neither one value nor one per column.
    let b = In::DqWith(U8, &[3, 4], P::Const(&[4], &[0.5; 4]), zeros2, Some(1));
    assert!(!gemm(A, b).takes(&gemm_selector));
}
