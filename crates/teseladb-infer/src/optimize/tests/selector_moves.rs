//! The moves of values of a selected group of nodes (026 T374): a slot past the destination's values, an output moved
//! within its own node, a value outside its node, a required node the group lacks, and the nodes of the inputs and
//! outputs before a variadic one.

use super::{Builder, float1};
use crate::optimize::graph_edit::Editor;
use crate::optimize::selector_action::{
    ArgType, NodeLocation, NodeType, NodesToOptimize, move_input_output, move_to_slot,
};

/// `x -> Relu -> r -> Neg -> n`.
fn relu_neg() -> Editor {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.node("relu", "Relu", &["x"], &["r"]);
    b.node("neg", "Neg", &["r"], &["n"]);
    b.output("n");
    Editor::new(b.graph)
}

const INPUT_0: NodeLocation = NodeLocation { kind: NodeType::Input, index: 0 };
const TARGET: NodeLocation = NodeLocation { kind: NodeType::Target, index: 0 };

#[test]
fn a_value_moves_to_a_slot_past_the_destination_values() {
    let mut editor = relu_neg();
    let r = editor.value_id("r");
    let selected = NodesToOptimize::new(&[Some(0)], 1, &[], None, None);
    let moves = [move_to_slot(INPUT_0, ArgType::Output, 0, ArgType::Input, 3)];
    move_input_output(&mut editor, &selected, 1, &moves).expect("moves");
    let neg = editor.node(1).expect("the Neg");
    assert_eq!(neg.inputs, vec![r, None, None, r]);
    assert_eq!(editor.node(0).expect("the Relu").outputs, vec![None]);
}

#[test]
fn an_output_moved_within_its_node_stays_written() {
    let mut editor = relu_neg();
    let n = editor.value_id("n");
    let selected = NodesToOptimize::new(&[Some(0)], 1, &[], None, None);
    let moves = [move_to_slot(TARGET, ArgType::Output, 0, ArgType::Output, 1)];
    move_input_output(&mut editor, &selected, 1, &moves).expect("moves");
    assert_eq!(editor.node(1).expect("the Neg").outputs, vec![n, n]);
}

#[test]
fn moves_outside_a_node_or_from_a_missing_node_are_errors() {
    let mut editor = relu_neg();
    let selected = NodesToOptimize::new(&[Some(0)], 1, &[], None, None);
    let moves = [move_to_slot(INPUT_0, ArgType::Output, 5, ArgType::Input, 0)];
    let error = move_input_output(&mut editor, &selected, 1, &moves).expect_err("out of range");
    assert!(error.to_string().contains("Index out of range"), "{error}");
    let selected = NodesToOptimize::new(&[Some(0)], 1, &[None], None, None);
    let output_0 = NodeLocation { kind: NodeType::Output, index: 0 };
    let moves = [move_to_slot(output_0, ArgType::Output, 0, ArgType::Output, 0)];
    let error = move_input_output(&mut editor, &selected, 1, &moves).expect_err("missing");
    assert!(error.to_string().contains("a required node is missing"), "{error}");
}

#[test]
fn inputs_and_outputs_before_a_variadic_one() {
    let selected = NodesToOptimize::new(
        &[Some(0), Some(1), Some(2)],
        5,
        &[Some(6), Some(7), Some(8)],
        Some(2),
        Some(2),
    );
    assert_eq!(selected.inputs(&[0]), vec![Some(0)]);
    assert_eq!(selected.inputs(&[1]), vec![Some(1), Some(2)]);
    assert_eq!(selected.outputs(&[0]), vec![Some(6)]);
    assert_eq!(selected.outputs(&[1]), vec![Some(7), Some(8)]);
}
