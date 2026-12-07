//! The Slice and the Expand the eliminations keep (026 FR-126, T374): each built graph has one thing that makes the
//! node change its input, or that the rule cannot read, and the node stays.

use super::elimination::{EliminateSlice, ExpandElimination};
use super::elimination_tests::count;
use crate::model::{AttrValue, Graph, Weight};
use crate::optimize::rule::{RewriteRule, RuleBasedTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

/// The steps of the transformer manager.
const STEPS: usize = 5;

fn i64_bytes(values: &[i64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// Runs one rule on the graph, and on every one-change copy of it.
fn run_rule(rule: Box<dyn RewriteRule>, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let mut t = RuleBasedTransformer::new("refusals");
    t.register(rule);
    crate::optimize::mutation_tests::sweep_mutations(graph, weights, &|g, w| {
        let _refused = apply_transformers(&[&t], g, w, STEPS);
    });
    apply_transformers(&[&t], graph, weights, STEPS).expect("the rule applies");
}

/// A Slice of version 1 (in a model of opset 9), its `starts`, `ends` and `axes` given, between a Relu and a Neg.
fn slice_v1(starts: &[i64], ends: &[i64], axes: Option<&[i64]>) -> usize {
    let mut b = Builder::named("slice_v1");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["x"], &["r"]);
    let slice = b.node_in("", 9, "slice", "Slice", &["r"], &["s"]);
    b.attribute(slice, "starts", AttrValue::Ints(starts.to_vec()));
    b.attribute(slice, "ends", AttrValue::Ints(ends.to_vec()));
    if let Some(axes) = axes {
        b.attribute(slice, "axes", AttrValue::Ints(axes.to_vec()));
    }
    b.node("neg", "Neg", &["s"], &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run_rule(Box::new(EliminateSlice), &mut g, &mut w);
    count(&g, "Slice")
}

#[test]
fn slice_v1_of_mismatched_attributes_stays() {
    let max = i64::MAX;
    assert_eq!(slice_v1(&[0], &[max, max], None), 1);
    assert_eq!(slice_v1(&[0], &[max], Some(&[0, 1])), 1);
    assert_eq!(slice_v1(&[0], &[max], Some(&[0])), 0);
}

/// A Slice of version 13 whose inputs are weights of the given values (`None` leaves an optional input out), between
/// a Relu and the graph output.
fn slice_v13(inputs: [Option<(&[usize], &[i64])>; 4]) -> usize {
    let mut b = Builder::named("slice_v13");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["x"], &["r"]);
    let mut names = vec!["r".to_string()];
    for (k, input) in inputs.iter().enumerate() {
        match input {
            Some((dims, values)) => {
                let name = format!("in{k}");
                b.weight(&name, DataType::I64, dims, i64_bytes(values));
                names.push(name);
            }
            None => names.push(String::new()),
        }
    }
    while names.last().is_some_and(String::is_empty) {
        names.pop();
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    b.node_in("", 13, "slice", "Slice", &names, &["s"]);
    b.node("neg", "Neg", &["s"], &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run_rule(Box::new(EliminateSlice), &mut g, &mut w);
    count(&g, "Slice")
}

#[test]
fn slice_of_unreadable_or_changing_inputs_stays() {
    let max = i64::MAX;
    let one: &[usize] = &[1];
    // Empty starts or ends, or of other lengths.
    assert_eq!(slice_v13([Some((&[0], &[])), Some((one, &[max])), None, None]), 1);
    assert_eq!(slice_v13([Some((one, &[0])), Some((&[0], &[])), None, None]), 1);
    assert_eq!(slice_v13([Some((one, &[0])), Some((&[2], &[max, max])), None, None]), 1);
    // Axes of two dimensions, or of another length.
    assert_eq!(slice_v13([Some((one, &[0])), Some((one, &[max])), Some((&[1, 1], &[0])), None]), 1);
    assert_eq!(slice_v13([Some((one, &[0])), Some((one, &[max])), Some((&[2], &[0, 1])), None]), 1);
    // Steps of another length, or not 1.
    let axes = Some((one, &[0][..]));
    assert_eq!(slice_v13([Some((one, &[0])), Some((one, &[max])), axes, Some((&[2], &[1, 1]))]), 1);
    assert_eq!(slice_v13([Some((one, &[0])), Some((one, &[max])), axes, Some((one, &[2]))]), 1);
    // All of them as the rule asks: the Slice goes.
    assert_eq!(slice_v13([Some((one, &[0])), Some((one, &[max])), axes, Some((one, &[1]))]), 0);
}

/// An Expand of a `(2, 3)` input to a shape weight of `dtype`, `dims` and `values`.
fn expand(dtype: DataType, dims: &[usize], data: Vec<u8>) -> usize {
    let mut b = Builder::named("expand");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["x"], &["r"]);
    b.weight("shape", dtype, dims, data);
    b.node_in("", 13, "expand", "Expand", &["r", "shape"], &["e"]);
    b.node("neg", "Neg", &["e"], &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    // The rule reads the shape of the Expand's input, which the inference would give.
    let r = g.value_id("r").expect("r") as usize;
    g.values[r].ty = Some(ty(DataType::F32, &[2, 3]));
    run_rule(Box::new(ExpandElimination), &mut g, &mut w);
    count(&g, "Expand")
}

#[test]
fn expand_to_a_shape_it_cannot_read_stays() {
    assert_eq!(expand(DataType::I64, &[1, 2], i64_bytes(&[2, 3])), 1);
    assert_eq!(expand(DataType::I64, &[0], Vec::new()), 1);
    let i32_bytes: Vec<u8> = [2i32, 3].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(expand(DataType::I32, &[2], i32_bytes), 1);
    assert_eq!(expand(DataType::I64, &[2], i64_bytes(&[2, 3])), 0);
}
