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
fn an_if_after_a_fold_is_inlined_without_inferring_it_again() {
    let kernels = registry();
    let folding = ConstantFolding::new(&kernels, false);
    let (mut g, mut w) = if_of(&[1], &[1], true);
    fold_with(&folding, &mut g, &mut w);
    assert_eq!((count(&g, "Identity"), count(&g, "If"), count(&g, "Neg")), (0, 0, 1));
}
