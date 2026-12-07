//! Direct cases of the inlining of an `If`'s branch (026 FR-126): the branches it refuses, and the outputs of the
//! branch that no node of it writes, that it writes twice, or that the `If` leaves unwritten.

use super::inline_if::inline_if_subgraph;
use crate::model::{AttrValue, Graph};
use crate::optimize::graph_edit::Editor;
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

/// A main graph with one `If` of input `c` and outputs `outs` (an empty name leaves the output unwritten), the given
/// branches as its attributes.
fn if_with(outs: &[&str], branches: Vec<(&str, Graph)>) -> Graph {
    let mut b = Builder::named("main");
    b.input("c", ty(DataType::Bool, &[1]));
    b.input("x", ty(DataType::F32, &[1]));
    let node = b.node("if", "If", &["c"], outs);
    for (name, graph) in branches {
        b.attribute(node, name, AttrValue::Graph(graph));
    }
    for out in outs.iter().filter(|o| !o.is_empty()) {
        b.output(out);
    }
    b.graph
}

fn inline(graph: Graph, condition: bool) -> (bool, Graph) {
    let mut editor = Editor::new(graph);
    let done = inline_if_subgraph(&mut editor, 0, condition);
    (done, editor.into_graph())
}

fn ops(g: &Graph) -> Vec<&str> {
    g.nodes.iter().map(|n| n.op_type.as_str()).collect()
}

fn name(g: &Graph, v: Option<u32>) -> &str {
    &g.values[v.expect("a value") as usize].name
}

/// A branch with one Neg of `x` written to `r`, and outputs `outs`.
fn neg_branch(outs: &[&str]) -> Builder {
    let mut sub = Builder::named("branch");
    sub.typed("x", ty(DataType::F32, &[1]));
    sub.node("neg", "Neg", &["x"], &["r"]);
    for out in outs {
        sub.output(out);
    }
    sub
}

#[test]
fn a_missing_branch_is_not_inlined() {
    let graph = if_with(&["y"], vec![("then_branch", neg_branch(&["r"]).graph)]);
    let (done, g) = inline(graph, false);
    assert!(!done);
    assert_eq!(ops(&g), ["If"]);
}

#[test]
fn a_branch_with_inputs_or_other_outputs_is_not_inlined() {
    let mut with_input = neg_branch(&["r"]);
    with_input.input("i", ty(DataType::F32, &[1]));
    let graph = if_with(&["y"], vec![("then_branch", with_input.graph)]);
    assert!(!inline(graph, true).0);
    let graph = if_with(&["y"], vec![("then_branch", neg_branch(&["r", "x"]).graph)]);
    assert!(!inline(graph, true).0);
}

/// An output written twice by the same node: the first `If` output takes the node, the second an Identity of it.
#[test]
fn an_output_the_branch_lists_twice_goes_through_an_identity() {
    let graph = if_with(&["y", "z"], vec![("then_branch", neg_branch(&["r", "r"]).graph)]);
    let (done, g) = inline(graph, true);
    assert!(done);
    assert_eq!(ops(&g), ["Neg", "Identity"]);
    assert_eq!(name(&g, g.nodes[0].outputs[0]), "y");
    assert_eq!(name(&g, g.nodes[1].inputs[0]), "y");
    assert_eq!(name(&g, g.nodes[1].outputs[0]), "z");
}

/// An `If` output left unwritten gets nothing; a weight of the branch becomes a weight of the graph read by an
/// Identity; a value of a scope further out that only the branch outputs is read by name; an unused value of the
/// branch is dropped.
#[test]
fn outputs_no_node_of_the_branch_writes() {
    let mut sub = neg_branch(&["r", "w", "far"]);
    sub.f32_weight("w", &[1], &[2.0]);
    sub.typed("far", ty(DataType::F32, &[1]));
    sub.typed("ghost", ty(DataType::F32, &[1]));
    let graph = if_with(&["y", "", "z"], vec![("then_branch", sub.graph)]);
    let (done, g) = inline(graph, true);
    assert!(done);
    assert_eq!(ops(&g), ["Neg", "Identity"]);
    assert_eq!(name(&g, g.nodes[0].outputs[0]), "y");
    assert_eq!(name(&g, g.nodes[1].inputs[0]), "far");
    assert_eq!(name(&g, g.nodes[1].outputs[0]), "z");
    assert!(g.initializers.is_empty(), "the weight nothing reads is dropped");
    assert!(g.value_id("ghost").is_none());
}

/// A weight of the branch an `If` output reads becomes a weight of the graph.
#[test]
fn a_weight_output_becomes_a_weight_of_the_graph() {
    let mut sub = Builder::named("branch");
    sub.f32_weight("w", &[1], &[2.0]);
    sub.output("w");
    let graph = if_with(&["y"], vec![("else_branch", sub.graph)]);
    let (done, g) = inline(graph, false);
    assert!(done);
    assert_eq!(ops(&g), ["Identity"]);
    assert_eq!(g.initializers.len(), 1);
    assert_eq!(name(&g, g.nodes[0].inputs[0]), "w");
}
