//! Constant folding of units of quantized nodes that do not fold whole, with no output limit, of a Shape counted from
//! the end and of an `If` whose condition is not one element (026 T374).

use super::{branch_of_x, dequantize_graph, weight_of};
use crate::model::{AttrValue, Graph, Weight};
use crate::optimize::basic::constant_folding::ConstantFolding;
use crate::optimize::basic::elimination_tests::{count, infer};
use crate::optimize::basic::test_kernels::registry;
use crate::optimize::rule::apply_transformers;
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

const STEPS: usize = 5;

fn fold_with(folding: &ConstantFolding<'_>, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(&[folding], graph, weights, STEPS).expect("the transformers apply");
}

/// Dequantize, a node of `op` with `second` as its second input (none when empty), then `last`.
fn unit(op: &str, second: &str, last: &str) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("unit");
    b.weight("q", DataType::U8, &[1, 2], vec![3, 5]);
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zero", 1);
    b.f32_weight("other", &[1, 2], &[1.0, 2.0]);
    b.node("dq", "DequantizeLinear", &["q", "scale", "zero"], &["dq_out"]);
    let inputs: Vec<&str> = if second.is_empty() { vec!["dq_out"] } else { vec!["dq_out", second] };
    b.node("middle", op, &inputs, &["u_out"]);
    if last == "QuantizeLinear" {
        b.node("last", last, &["u_out", "scale", "zero"], &["out"]);
    } else {
        b.node("last", last, &["u_out"], &["out"]);
    }
    b.output("out");
    infer(b, 13)
}

#[test]
fn a_dequantize_whose_unit_does_not_fold_whole_is_kept() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, true);
    let (mut g, mut w) = unit("Add", "other", "QuantizeLinear");
    fold_with(&folding, &mut g, &mut w);
    assert_eq!(count(&g, "DequantizeLinear"), 1, "a node of two inputs in the unit");
    let (mut g, mut w) = unit("Transpose", "", "Relu");
    fold_with(&folding, &mut g, &mut w);
    assert_eq!(count(&g, "DequantizeLinear"), 1, "no QuantizeLinear after the node");
    let (mut g, mut w) = dequantize_graph(true);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!(count(&g, "DequantizeLinear"), 0, "a whole unit folds");
}

#[test]
fn a_limit_of_zero_folds_outputs_of_any_size() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false).with_max_output_bytes(0);
    let mut b = Builder::named("unlimited");
    b.f32_weight("input", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.node("identity", "Identity", &["input"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, 14);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!(count(&g, "Identity"), 0);
}

#[test]
fn a_shape_counted_from_the_end_folds_to_its_last_sizes() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let mut b = Builder::named("shape");
    b.input("x", ty(DataType::F32, &[2, 3, 4]));
    let shape = b.node_in("", 15, "shape", "Shape", &["x"], &["s"]);
    b.attribute(shape, "start", AttrValue::Int(-1));
    b.output("s");
    let (mut g, mut w) = infer(b, 15);
    fold_with(&folding, &mut g, &mut w);
    let weight = weight_of(&g, &w, "s").expect("the shape is a weight");
    assert_eq!(
        (weight.dims.clone(), weight.data.to_vec()),
        (vec![1], 4_i64.to_le_bytes().to_vec())
    );
}

fn if_of(condition: &[u8], dims: &[usize], folded_before: bool) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("main");
    b.input("x", ty(DataType::F32, &[1]));
    b.weight("cond", DataType::Bool, dims, condition.to_vec());
    let read = if folded_before {
        b.node("identity", "Identity", &["cond"], &["cond_copy"]);
        "cond_copy"
    } else {
        "cond"
    };
    let node = b.node_in("", 13, "if", "If", &[read], &["if_out"]);
    b.attribute(node, "then_branch", AttrValue::Graph(branch_of_x("then", "Neg")));
    b.attribute(node, "else_branch", AttrValue::Graph(branch_of_x("else", "Abs")));
    b.output("if_out");
    infer(b, 13)
}

#[test]
fn an_if_whose_condition_has_two_elements_is_refused() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let (mut g, mut w) = if_of(&[1, 0], &[2], false);
    let e = apply_transformers(&[&folding], &mut g, &mut w, STEPS).expect_err("refused");
    assert!(e.to_string().contains("is expected to have a single boolean element"), "{e}");
}

#[test]
fn an_if_whose_condition_has_no_data_is_refused() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let (mut g, mut w) = if_of(&[], &[1], false);
    let e = apply_transformers(&[&folding], &mut g, &mut w, STEPS).expect_err("refused");
    assert!(e.to_string().contains("'cond' is expected to have a single boolean element"), "{e}");
}

/// Dequantize, then a node of `op` with `outputs` read by a QuantizeLinear (the first output), with attribute
/// `attribute` set to `value` when it is not empty.
fn unit_of(
    op: &str,
    outputs: &[&str],
    attribute: &str,
    value: i64,
) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("unit");
    b.weight("q", DataType::U8, &[1, 2], vec![3, 5]);
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zero", 1);
    b.node("dq", "DequantizeLinear", &["q", "scale", "zero"], &["dq_out"]);
    let middle = b.node("middle", op, &["dq_out"], outputs);
    if !attribute.is_empty() {
        b.attribute(middle, attribute, AttrValue::Int(value));
    }
    b.node("last", "QuantizeLinear", &[outputs[0], "scale", "zero"], &["out"]);
    b.output("out");
    for o in &outputs[1..] {
        b.output(o);
    }
    infer(b, 13)
}

#[test]
fn a_dequantize_before_a_node_of_two_outputs_or_one_that_does_not_fold_is_kept() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, true);
    let (mut g, mut w) = unit_of("Split", &["u_out", "u2"], "axis", 1);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!(count(&g, "DequantizeLinear"), 1, "a node of two outputs in the unit");
    let (mut g, mut w) = unit_of("Dropout", &["u_out"], "", 0);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!(count(&g, "DequantizeLinear"), 1, "a node that is not deterministic in the unit");
}

#[test]
fn a_shape_without_an_output_is_not_folded() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let mut b = Builder::named("shape");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node_in("", 15, "shape", "Shape", &["x"], &[""]);
    b.node("relu", "Relu", &["x"], &["y"]);
    b.output("y");
    let (mut g, mut w) = infer(b, 15);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!(count(&g, "Shape"), 1);
}

#[test]
fn after_a_fold_a_node_is_inferred_again_with_a_missing_input_and_a_constant_read_twice() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let mut b = Builder::named("clips");
    b.input("x", ty(DataType::F32, &[2]));
    b.f32_weight("w", &[], &[1.0]);
    b.node("identity", "Identity", &["w"], &["c"]);
    b.node("low", "Clip", &["x", "", "c"], &["y1"]);
    b.node("both", "Clip", &["x", "c", "c"], &["y2"]);
    b.output("y1");
    b.output("y2");
    let (mut g, mut w) = infer(b, 13);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!((count(&g, "Identity"), count(&g, "Clip")), (0, 2));
    assert!(weight_of(&g, &w, "c").is_some(), "the folded value is a weight");
}

#[test]
fn a_folded_shape_removes_the_node_above_it_that_reads_a_value_nothing_writes() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let mut b = Builder::named("dangling");
    b.typed("d", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["d"], &["r"]);
    b.node_in("", 15, "shape", "Shape", &["r"], &["s"]);
    b.output("s");
    let (mut g, mut w) = infer(b, 15);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!((count(&g, "Relu"), count(&g, "Shape")), (0, 0));
}

#[test]
fn a_dequantize_of_the_original_domain_is_sized_by_its_output() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let mut b = Builder::named("contrib");
    b.weight("q", DataType::U8, &[2], vec![3, 5]);
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zero", 1);
    b.node_in(
        teseladb_names::ONNX_DOMAIN_CONTRIB,
        1,
        "dq",
        "DequantizeLinear",
        &["q", "scale", "zero"],
        &["y"],
    );
    b.output("y");
    let model = crate::model::Model {
        opsets: vec![
            crate::model::Opset { domain: String::new(), version: 13 },
            crate::model::Opset { domain: teseladb_names::ONNX_DOMAIN_CONTRIB.into(), version: 1 },
        ],
        graph: b.graph,
        functions: Vec::new(),
    };
    let model = crate::shape::infer::infer_model(&model, &b.weights).expect("infers");
    let (mut g, mut w) = (model.graph, b.weights);
    fold_with(&folding, &mut g, &mut w);
    // The test kernels have none of the original's domain: the node fits the limit and stays.
    assert_eq!(count(&g, "DequantizeLinear"), 1);
}

#[test]
fn an_if_after_a_fold_is_inlined_without_inferring_it_again() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let (mut g, mut w) = if_of(&[1], &[1], true);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!((count(&g, "Identity"), count(&g, "If"), count(&g, "Neg")), (0, 0, 1));
}
