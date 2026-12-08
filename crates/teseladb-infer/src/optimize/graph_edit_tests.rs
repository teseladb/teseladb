//! The edits of a graph in the cases the optimizers' tests do not reach (026 T374): renaming a value its subgraphs
//! read from outside when a nested graph writes a value of that name, the constants a subgraph sees, nodes that cannot
//! be removed or replaced, graphs with cycles and paths with more than one match.

use std::collections::BTreeMap;

use super::{EdgeEndToMatch, Editor, is_operation_deterministic, update_implicit_input_name};
use crate::model::{AttrValue, Graph, Node};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

fn index(e: &Editor, name: &str) -> usize {
    e.indexed_nodes().find(|(_, n)| n.name == name).map(|(i, _)| i).expect("a node")
}

/// A subgraph that reads `x` from outside.
fn reads_x() -> Graph {
    let mut g = Builder::named("reads");
    g.node("r", "Identity", &["x"], &["o"]);
    g.output("o");
    g.graph
}

/// A subgraph that writes its own `x`: as an input, a weight or a node's output.
fn writes_x(how: &str) -> Graph {
    let mut g = Builder::named(how);
    match how {
        "input" => {
            g.input("x", ty(DataType::F32, &[1]));
        }
        "weight" => {
            g.f32_weight("x", &[1], &[1.0]);
        }
        _ => {
            g.node("w", "Identity", &["z"], &["x"]);
        }
    }
    g.node("r", "Identity", &["x"], &["o"]);
    g.output("o");
    g.graph
}

fn has_value(g: &Graph, name: &str) -> bool {
    g.value_id(name).is_some()
}

#[test]
fn renaming_an_outer_value_leaves_the_subgraphs_that_write_their_own() {
    let graphs = vec![
        reads_x(),
        writes_x("input"),
        writes_x("weight"),
        writes_x("node"),
        Builder::named("other").graph,
    ];
    let mut node = Node {
        name: "n".into(),
        domain: String::new(),
        op_type: "Custom".into(),
        overload: String::new(),
        version: 1,
        inputs: Vec::new(),
        outputs: Vec::new(),
        attributes: vec![
            crate::model::Attribute { name: "gs".into(), value: AttrValue::Graphs(graphs) },
            crate::model::Attribute { name: "k".into(), value: AttrValue::Int(1) },
        ],
    };
    update_implicit_input_name(&mut node, "x", "x2");
    let AttrValue::Graphs(gs) = &node.attributes[0].value else { panic!("graphs") };
    assert!(has_value(&gs[0], "x2") && !has_value(&gs[0], "x"));
    for g in &gs[1..4] {
        assert!(has_value(g, "x") && !has_value(g, "x2"), "{}", g.name);
    }
    assert!(gs[4].values.is_empty());
}

#[test]
fn a_weight_of_the_graph_hides_an_outer_constant_of_its_name() {
    let mut b = Builder::named("g");
    b.f32_weight("w", &[1], &[1.0]);
    let outer = BTreeMap::from([("w".to_string(), 7), ("v".to_string(), 8)]);
    let e = Editor::with_outer_constants(b.graph, outer);
    let constants = e.constants_for_subgraphs();
    assert_eq!(constants, BTreeMap::from([("w".to_string(), 0), ("v".to_string(), 8)]));
}

#[test]
fn a_node_without_a_single_input_is_not_removed() {
    let mut b = Builder::named("g");
    b.input("a", ty(DataType::F32, &[1]));
    b.input("b", ty(DataType::F32, &[1]));
    b.node("add", "Add", &["a", "b"], &["y"]);
    b.node_in("", 13, "none", "Identity", &[""], &["z"]);
    b.output("y");
    b.output("z");
    let e = Editor::new(b.graph);
    let (add, none) = (index(&e, "add"), index(&e, "none"));
    assert_eq!(e.removable_node(add), None);
    assert_eq!(e.removable_node(none), None);
    assert_eq!(e.node_count(), 2);
}

/// The token of a removable node holds how it goes: through the node before it, whose output its readers read then,
/// or through its single input; the removal it allows cannot fail, also for a node whose output nothing reads.
#[test]
fn the_token_of_a_removable_node_removes_it() {
    let mut b = Builder::named("g");
    b.input("x", ty(DataType::F32, &[2]));
    b.node("first", "Relu", &["x"], &["a"]);
    b.node("second", "Relu", &["a"], &["b"]);
    b.node("unread", "Relu", &["b"], &["u"]);
    b.node("last", "Neg", &["b"], &["y"]);
    b.output("y");
    let mut e = Editor::new(b.graph);
    let (first, second, unread) = (index(&e, "first"), index(&e, "second"), index(&e, "unread"));
    let through_input = e.removable_node(first).expect("first");
    let through_node = e.removable_node(second).expect("second");
    assert_ne!(through_input, through_node);
    assert_eq!(e.removable_node(second), Some(through_node));
    e.remove_node_and_merge(e.removable_node(unread).expect("unread"));
    e.remove_node_and_merge(through_node);
    let a = e.value_id("a").expect("a");
    assert_eq!(e.node(index(&e, "last")).expect("last").inputs[0], Some(a));
    e.remove_node_and_merge(e.removable_node(first).expect("first"));
    let x = e.value_id("x").expect("x");
    assert_eq!(e.node(index(&e, "last")).expect("last").inputs[0], Some(x));
    assert_eq!(e.node_count(), 1);
}

/// As the original's `CanRemoveNode`: a node is merged away through its one input edge, or through its one input
/// when it has a single input; a Clip that reads a graph input and two weights has neither, and stays.
#[test]
fn a_node_with_no_input_edge_is_removed_only_with_a_single_input() {
    let mut b = Builder::named("g");
    b.input("x", ty(DataType::F32, &[2]));
    b.f32_weight("lo", &[], &[0.0]);
    b.f32_weight("hi", &[], &[6.0]);
    b.node("clip", "Clip", &["x", "lo", "hi"], &["c"]);
    b.node("relu", "Relu", &["x"], &["r"]);
    b.node("add", "Add", &["c", "r"], &["y"]);
    b.output("y");
    let mut e = Editor::new(b.graph);
    let (clip, relu) = (index(&e, "clip"), index(&e, "relu"));
    assert!(!e.can_remove_node(clip));
    assert_eq!(e.removable_node(clip), None);
    assert!(e.can_remove_node(relu));
    e.remove_node_and_merge(e.removable_node(relu).expect("removable"));
    let x = e.value_id("x").expect("x");
    assert_eq!(e.node(index(&e, "add")).expect("add").inputs[1], Some(x));
}

#[test]
fn a_node_that_writes_a_graph_output_gives_way_only_to_a_value_of_the_same_name() {
    let mut b = Builder::named("g");
    b.input("a", ty(DataType::F32, &[1]));
    b.node("id", "Identity", &["a"], &["y"]);
    b.output("y");
    let e = Editor::new(b.graph);
    let id = index(&e, "id");
    assert!(e.can_replace_node_with_initializer(id, "y"));
    assert!(!e.can_replace_node_with_initializer(id, "w"));
}

#[test]
fn a_node_that_reads_its_own_output_is_replaced_and_ordered() {
    let mut b = Builder::named("g");
    b.input("a", ty(DataType::F32, &[1]));
    b.node("self", "Add", &["a", "y"], &["y"]);
    b.node("reader", "Identity", &["y"], &["z"]);
    b.output("z");
    let mut e = Editor::new(b.graph);
    let (own, reader) = (index(&e, "self"), index(&e, "reader"));
    assert_eq!(e.topological_order(), vec![own, reader]);
    let a = e.value_id("a").expect("a");
    assert!(e.replace_node_with_initializer(own, a));
    assert_eq!(e.node(reader).expect("the reader").inputs, vec![Some(a)]);
}

#[test]
fn nodes_in_a_cycle_keep_the_order_they_were_added_in() {
    let mut b = Builder::named("g");
    b.node("p", "Identity", &["q_out"], &["p_out"]);
    b.node("q", "Identity", &["p_out"], &["q_out"]);
    b.output("q_out");
    let e = Editor::new(b.graph);
    assert_eq!(e.topological_order(), vec![index(&e, "p"), index(&e, "q")]);
}

#[test]
fn readers_keep_their_input_when_the_replacement_has_no_such_output() {
    let mut b = Builder::named("g");
    b.input("a", ty(DataType::F32, &[1]));
    b.node("id", "Identity", &["a"], &["y"]);
    b.node("reader", "Identity", &["y"], &["z"]);
    b.output("z");
    let mut e = Editor::new(b.graph);
    let (id, reader) = (index(&e, "id"), index(&e, "reader"));
    let y = e.value_id("y").expect("y");
    e.replace_downstream_node_input(id, 0, 99, 0);
    e.replace_downstream_node_input(id, 0, reader, 3);
    assert_eq!(e.node(reader).expect("the reader").inputs, vec![Some(y)]);
}

fn relu_step(src_arg_index: usize, domain: &'static str) -> EdgeEndToMatch {
    EdgeEndToMatch { src_arg_index, dst_arg_index: 0, op_type: "Relu", versions: &[13, 14], domain }
}

#[test]
fn a_path_step_matches_one_edge_of_its_output_and_domain() {
    let mut b = Builder::named("g");
    b.input("x", ty(DataType::F32, &[1]));
    b.node("src", "Identity", &["x"], &["y"]);
    b.node("r1", "Relu", &["y"], &["z1"]);
    b.output("z1");
    let mut two = Builder { graph: b.graph.clone(), weights: Vec::new() };
    let e = Editor::new(b.graph);
    let src = index(&e, "src");
    assert_eq!(e.find_path(src, false, &[relu_step(0, "")]), Some(vec![index(&e, "r1")]));
    assert_eq!(e.find_path(src, false, &[relu_step(1, "")]), None);
    assert_eq!(e.find_path(src, false, &[relu_step(0, "ai.other")]), None);
    two.node("r2", "Relu", &["y"], &["z2"]);
    two.output("z2");
    let e = Editor::new(two.graph);
    assert_eq!(e.find_path(src, false, &[relu_step(0, "")]), None, "two readers match");
}

#[test]
fn an_operator_of_another_domain_is_not_taken_as_deterministic() {
    assert!(!is_operation_deterministic("ai.other", "Relu"));
}
