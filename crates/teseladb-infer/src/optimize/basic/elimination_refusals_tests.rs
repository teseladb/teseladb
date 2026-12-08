//! The Slice and the Expand the eliminations keep (026 FR-126, T374): each built graph has one thing that makes the
//! node change its input, or that the rule cannot read, and the node stays. Also the attributes that keep two nodes
//! out of one class of the common subexpression elimination.

use super::elimination::{
    CastElimination, CommonSubexpressionElimination, ConstantSharing, EliminateDropout,
    EliminateSlice, ExpandElimination, NoopElimination, PreShapeNodeElimination,
};
use super::elimination_tests::count;
use crate::model::{AttrValue, Graph, TensorValue, Weight};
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

/// `Relu(x) -> op(...) -> Neg`, `op` reading `inputs` (`r` the Relu's output, `c` and `d` weights of `dtype` and one
/// element `value`), `r` untyped when `untyped`: how many `op` stay after `rule`.
fn after_relu(
    rule: Box<dyn RewriteRule>,
    op: &str,
    inputs: &[&str],
    (dtype, value): (DataType, u8),
    untyped: bool,
) -> usize {
    let mut b = Builder::named("after_relu");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["x"], &["r"]);
    if !untyped {
        b.typed("r", ty(DataType::F32, &[2, 3]));
    }
    let size = if dtype == DataType::U8 { 1 } else { 4 };
    for name in ["c", "d"] {
        let mut data = vec![0; size];
        data[0] = value;
        b.weight(name, dtype, &[1], data);
    }
    let node = b.node(op, op, inputs, &["o"]);
    if op == "Cast" {
        b.attribute(node, "to", AttrValue::Int(1));
    }
    b.node("neg", "Neg", &["o"], &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run_rule(rule, &mut g, &mut w);
    count(&g, op)
}

#[test]
fn noops_of_constants_they_cannot_read_stay() {
    let zero = (DataType::I32, 0);
    let noop = |op: &str, inputs: &[&str], c: (DataType, u8)| {
        after_relu(Box::new(NoopElimination), op, inputs, c, false)
    };
    assert_eq!(noop("Add", &["r", "c"], zero), 0);
    assert_eq!(noop("Add", &["c", "r"], zero), 0);
    assert_eq!(noop("Add", &["c", "d"], zero), 1, "two constants");
    assert_eq!(noop("Add", &["r", "r"], zero), 1, "no constant");
    assert_eq!(noop("Sub", &["c", "r"], zero), 1, "0 - x");
    assert_eq!(noop("Div", &["c", "r"], (DataType::I32, 1)), 1, "1 / x");
    assert_eq!(noop("Add", &["r", "c"], (DataType::U8, 0)), 1, "a constant of 8-bit integers");
}

#[test]
fn casts_and_expands_of_untyped_inputs_stay() {
    let one = (DataType::I64, 1);
    assert_eq!(after_relu(Box::new(CastElimination), "Cast", &["r"], one, true), 1);
    assert_eq!(after_relu(Box::new(ExpandElimination), "Expand", &["r", "c"], one, true), 1);
}

#[test]
fn slice_v1_without_ends_stays() {
    let mut b = Builder::named("slice_v1");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["x"], &["r"]);
    let slice = b.node_in("", 9, "slice", "Slice", &["r"], &["s"]);
    b.attribute(slice, "starts", AttrValue::Ints(vec![0]));
    b.node("neg", "Neg", &["s"], &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run_rule(Box::new(EliminateSlice), &mut g, &mut w);
    assert_eq!(count(&g, "Slice"), 1);
}

/// A Cast whose output nothing reads is no Cast before Shape nodes.
#[test]
fn a_cast_nothing_reads_is_not_removed_before_shapes() {
    let mut b = Builder::named("cast");
    b.input("x", ty(DataType::F32, &[2, 3]));
    b.node("relu", "Relu", &["x"], &["r"]);
    let cast = b.node("cast", "Cast", &["r"], &["c"]);
    b.attribute(cast, "to", AttrValue::Int(1));
    b.node("neg", "Neg", &["r"], &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run_rule(Box::new(PreShapeNodeElimination), &mut g, &mut w);
    assert_eq!(count(&g, "Cast"), 1);
}

/// Two `op` nodes of the same input with attributes `a` and `b` and outputs `outputs` (the first read by a Neg); how
/// many of them the common subexpression elimination leaves.
fn twins(
    op: &str,
    outputs: &[&str],
    a: &[(&str, AttrValue)],
    b_attrs: &[(&str, AttrValue)],
) -> usize {
    let mut b = Builder::named("twins");
    b.input("x", ty(DataType::F32, &[2]));
    for (k, attrs) in [a, b_attrs].into_iter().enumerate() {
        let outs: Vec<String> = outputs
            .iter()
            .map(|o| if o.is_empty() { String::new() } else { format!("{o}{k}") })
            .collect();
        let refs: Vec<&str> = outs.iter().map(String::as_str).collect();
        let node = b.node(&format!("{op}{k}"), op, &["x"], &refs);
        for (name, value) in attrs {
            b.attribute(node, name, value.clone());
        }
        b.node(&format!("neg{k}"), "Neg", &[&outs[0]], &[&format!("y{k}")]);
        b.output(&format!("y{k}"));
    }
    let (mut g, mut w) = (b.graph, b.weights);
    apply_transformers(&[&CommonSubexpressionElimination], &mut g, &mut w, STEPS)
        .expect("the elimination applies");
    count(&g, op)
}

fn tensor(dims: &[usize]) -> AttrValue {
    let data = dims.iter().product::<usize>();
    AttrValue::Tensor(TensorValue::Inline {
        dtype: DataType::F32,
        dims: dims.to_vec(),
        data: vec![0; data * 4],
    })
}

/// Nodes of equal attributes merge; another name, another count of attributes or a tensor of more than one element
/// keep both. An output of no name is no class.
#[test]
fn common_subexpressions_need_attributes_the_original_compares() {
    let alpha = || ("alpha", AttrValue::Float(0.1));
    assert_eq!(twins("LeakyRelu", &["r"], &[alpha()], &[alpha()]), 1);
    assert_eq!(twins("LeakyRelu", &["r"], &[alpha()], &[("gamma", AttrValue::Float(0.1))]), 2);
    assert_eq!(twins("LeakyRelu", &["r"], &[alpha()], &[]), 2);
    let value = |dims: &[usize]| [("value", tensor(dims))];
    assert_eq!(twins("ConstantOfShape", &["c"], &value(&[1]), &value(&[1])), 1);
    assert_eq!(twins("ConstantOfShape", &["c"], &value(&[2]), &value(&[2])), 2);
    assert_eq!(twins("TopK", &["d", ""], &[], &[]), 1);
}

/// `Add(x, a)` and `Add(x, b)` of two equal weights of two floats, with `change` applied to the graph of `b`'s value
/// id, and an equal weight `c` that nothing reads; whether the Adds read one weight after the sharing.
fn shared_weights(change: &dyn Fn(&mut Graph, u32)) -> bool {
    let mut b = Builder::named("sharing");
    b.input("x", ty(DataType::F32, &[2]));
    let data: Vec<u8> = [1f32, 2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    b.weight("a", DataType::F32, &[2], data.clone());
    let second = b.weight("b", DataType::F32, &[2], data.clone());
    b.weight("c", DataType::F32, &[2], data);
    b.node("add_a", "Add", &["x", "a"], &["ya"]);
    b.node("add_b", "Add", &["x", "b"], &["yb"]);
    b.output("ya");
    b.output("yb");
    let (mut g, mut w) = (b.graph, b.weights);
    change(&mut g, second);
    apply_transformers(&[&ConstantSharing::default()], &mut g, &mut w, STEPS)
        .expect("the sharing applies");
    g.nodes[0].inputs[1] == g.nodes[1].inputs[1]
}

/// A Dropout of a graph input and a weight of its ratio: the original's `RemoveNode` keeps a node of several inputs
/// and no input edge, so it stays; one of the input alone goes.
#[test]
fn a_dropout_of_no_input_edge_and_two_inputs_stays() {
    for inputs in [&["x"][..], &["x", "ratio"]] {
        let mut b = Builder::named("dropout");
        b.input("x", ty(DataType::F32, &[2]));
        b.f32_weight("ratio", &[], &[0.5]);
        b.node("dropout", "Dropout", inputs, &["d"]);
        b.node("neg", "Neg", &["d"], &["y"]);
        b.output("y");
        let (mut g, mut w) = (b.graph, b.weights);
        run_rule(Box::new(EliminateDropout), &mut g, &mut w);
        assert_eq!(count(&g, "Dropout"), inputs.len() - 1, "{inputs:?}");
    }
}

/// A weight that a graph input may replace, or of a dimension of no size, is not shared.
#[test]
fn constant_sharing_needs_constant_weights_of_known_sizes() {
    assert!(shared_weights(&|_, _| {}));
    assert!(!shared_weights(&|g, b| g.inputs.push(b)));
    assert!(!shared_weights(&|g, b| {
        let dims = vec![crate::tensor::Dim::Param("n".to_string())];
        let shape = crate::tensor::SymbolicShape::new(dims).expect("a shape");
        g.values[b as usize].ty =
            Some(crate::model::ValueType { dtype: DataType::F32, shape: Some(shape) });
    }));
}
