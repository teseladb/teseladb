//! The inference of `If`, `Loop` and `Scan` (026 FR-120): the types their subgraphs give their outputs, version by
//! version, and the refusal of each node whose subgraphs do not fit it, with the format's message.

use super::InferenceError;
use super::infer_model;
use crate::model::{AttrValue, Graph, Model, Opset};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::{DataType, Dim};

/// The inferred element type and dimensions of a value of the main graph.
type Typed = (DataType, Option<Vec<Dim>>);

/// The model of a built main graph at standard opset 17, inferred.
fn infer_built(b: Builder) -> Result<Graph, InferenceError> {
    let opsets = vec![Opset { domain: String::new(), version: 17 }];
    let model = Model { opsets, graph: b.graph, functions: Vec::new() };
    infer_model(&model, &b.weights).map(|m| m.graph)
}

fn typed(g: &Graph, name: &str) -> Option<Typed> {
    let v = g.values.iter().find(|v| v.name == name).expect("a value");
    v.ty.as_ref().map(|t| (t.dtype, t.shape.as_ref().map(|s| s.dims().to_vec())))
}

fn fixed(d: &[usize]) -> Option<Vec<Dim>> {
    Some(d.iter().map(|&v| Dim::Value(v)).collect())
}

/// The reason of the failure of a built graph.
fn refusal(b: Builder) -> String {
    infer_built(b).expect_err("the inference refuses the graph").reason()
}

/// A branch whose outputs are `Identity` copies of values of the outer graph.
fn branch(name: &str, sources: &[&str]) -> Graph {
    let mut g = Builder::named(name);
    for (i, s) in sources.iter().enumerate() {
        let out = format!("{name}_{i}");
        g.node(&format!("{name}_id{i}"), "Identity", &[s], &[&out]);
        g.output(&out);
    }
    g.graph
}

/// An `If` of version `version` over two branches, with outer inputs `a` and `b` of the given types and as many
/// outputs as `outputs`.
fn if_graph(
    version: i64,
    a: crate::model::ValueType,
    bt: crate::model::ValueType,
    then_: &[&str],
    else_: &[&str],
    outputs: &[&str],
) -> Builder {
    let mut b = Builder::named("g");
    b.input("cond", ty(DataType::Bool, &[]));
    b.input("a", a);
    b.input("b", bt);
    let n = b.node_in("", version, "if", "If", &["cond"], outputs);
    b.attribute(n, "then_branch", AttrValue::Graph(branch("then", then_)));
    b.attribute(n, "else_branch", AttrValue::Graph(branch("else", else_)));
    for o in outputs {
        b.output(o);
    }
    b
}

fn no_shape(dtype: DataType) -> crate::model::ValueType {
    crate::model::ValueType { dtype, shape: None }
}

#[test]
fn if_refuses_branches_with_different_numbers_of_outputs() {
    for version in [7, 11, 13] {
        let b = if_graph(
            version,
            ty(DataType::F32, &[2]),
            ty(DataType::F32, &[2]),
            &["a", "b"],
            &["a"],
            &["y"],
        );
        assert_eq!(
            refusal(b),
            "[TypeInferenceError] then_branch and else_branch produce different number of outputs. 2 != 1"
        );
    }
}

#[test]
fn if_refuses_branches_with_more_outputs_than_the_node() {
    let b = if_graph(
        13,
        ty(DataType::F32, &[2]),
        ty(DataType::F32, &[2]),
        &["a", "b"],
        &["a", "b"],
        &["y"],
    );
    assert_eq!(refusal(b), "[TypeInferenceError] If node has 1 but subgraphs produce 2");
}

#[test]
fn if_refuses_branches_of_different_element_types_with_each_version_message() {
    let mismatch = |version| {
        refusal(if_graph(
            version,
            ty(DataType::F32, &[2]),
            ty(DataType::I64, &[2]),
            &["a"],
            &["b"],
            &["y"],
        ))
    };
    let codes = "[TypeInferenceError] Mismatched tensor element type for output 0 then=1 else=7";
    // Opsets 7 to 10 hold the first version.
    assert_eq!(mismatch(7), codes);
    assert_eq!(mismatch(11), codes);
    assert_eq!(
        mismatch(13),
        "[TypeInferenceError] Mismatched tensor element type: inferred=tensor(int64) declared=tensor(float)"
    );
}

#[test]
fn if_1_merges_the_shapes_of_its_branches() {
    // Same shapes: the output takes them.
    let g = infer_built(if_graph(
        7,
        ty(DataType::F32, &[2, 3]),
        ty(DataType::F32, &[2, 3]),
        &["a"],
        &["b"],
        &["y"],
    ))
    .expect("infers");
    assert_eq!(typed(&g, "y"), Some((DataType::F32, fixed(&[2, 3]))));
    // A then branch without a shape takes the else branch's.
    let g = infer_built(if_graph(
        7,
        no_shape(DataType::F32),
        ty(DataType::F32, &[4]),
        &["a"],
        &["b"],
        &["y"],
    ))
    .expect("infers");
    assert_eq!(typed(&g, "y"), Some((DataType::F32, fixed(&[4]))));
    // An else branch without a shape leaves the then branch's.
    let g = infer_built(if_graph(
        7,
        ty(DataType::F32, &[4]),
        no_shape(DataType::F32),
        &["a"],
        &["b"],
        &["y"],
    ))
    .expect("infers");
    assert_eq!(typed(&g, "y"), Some((DataType::F32, fixed(&[4]))));
    // Sizes that differ are refused by the merge.
    let b = if_graph(7, ty(DataType::F32, &[4]), ty(DataType::F32, &[5]), &["a"], &["b"], &["y"]);
    assert!(infer_built(b).is_err());
}

#[test]
fn if_11_and_13_take_the_union_of_the_shapes_of_their_branches() {
    for version in [11, 13] {
        let g = infer_built(if_graph(
            version,
            ty(DataType::F32, &[2, 3]),
            ty(DataType::F32, &[2, 5]),
            &["a"],
            &["b"],
            &["y"],
        ))
        .expect("infers");
        assert_eq!(
            typed(&g, "y"),
            Some((DataType::F32, Some(vec![Dim::Value(2), Dim::Unknown]))),
            "{version}"
        );
        // Ranks that differ leave no shape.
        let g = infer_built(if_graph(
            version,
            ty(DataType::F32, &[2, 3]),
            ty(DataType::F32, &[2]),
            &["a"],
            &["b"],
            &["y"],
        ))
        .expect("infers");
        assert_eq!(typed(&g, "y"), Some((DataType::F32, None)), "{version}");
        // A then branch without a shape leaves none.
        let g = infer_built(if_graph(
            version,
            no_shape(DataType::F32),
            ty(DataType::F32, &[2]),
            &["a"],
            &["b"],
            &["y"],
        ))
        .expect("infers");
        assert_eq!(typed(&g, "y"), Some((DataType::F32, None)), "{version}");
    }
    // An else branch without a shape: version 11 reads it as a scalar, version 13 as unknown.
    let g = infer_built(if_graph(
        11,
        ty(DataType::F32, &[2]),
        no_shape(DataType::F32),
        &["a"],
        &["b"],
        &["y"],
    ))
    .expect("infers");
    assert_eq!(typed(&g, "y"), Some((DataType::F32, None)));
    let g = infer_built(if_graph(
        13,
        ty(DataType::F32, &[2]),
        no_shape(DataType::F32),
        &["a"],
        &["b"],
        &["y"],
    ))
    .expect("infers");
    assert_eq!(typed(&g, "y"), Some((DataType::F32, None)));
}

#[test]
fn if_refuses_a_branch_attribute_that_is_not_a_graph() {
    let mut b =
        if_graph(13, ty(DataType::F32, &[2]), ty(DataType::F32, &[2]), &["a"], &["b"], &["y"]);
    b.graph.nodes[0].attributes[0].value = AttrValue::Int(1);
    let e = infer_built(b).expect_err("refused");
    assert!(e.to_string().contains("then_branch"), "{e}");
}

/// A `Loop` with one state variable and one scan output: the body carries the state on (cast to 64-bit integers with
/// `cast_state`) and emits the outer value `x` of 3 elements; `body_outputs` of its three outputs are kept.
fn loop_graph(cast_state: bool, body_outputs: usize) -> Builder {
    let mut body = Builder::named("body");
    for name in ["iter", "cond_in", "s_in"] {
        let id = body.value(name);
        body.graph.inputs.push(id);
    }
    body.node("cond_copy", "Identity", &["cond_in"], &["cond_out"]);
    if cast_state {
        let c = body.node("next", "Cast", &["s_in"], &["s_out"]);
        body.attribute(c, "to", AttrValue::Int(7));
    } else {
        body.node("next", "Identity", &["s_in"], &["s_out"]);
    }
    body.node("emit", "Identity", &["x"], &["scan_out"]);
    for o in ["cond_out", "s_out", "scan_out"].iter().take(body_outputs) {
        body.output(o);
    }
    let mut b = Builder::named("g");
    b.input("trip", ty(DataType::I64, &[]));
    b.input("cond", ty(DataType::Bool, &[]));
    b.input("s0", ty(DataType::F32, &[3]));
    b.input("x", ty(DataType::F32, &[3]));
    let n = b.node_in("", 16, "loop", "Loop", &["trip", "cond", "s0"], &["s_final", "scans"]);
    b.attribute(n, "body", AttrValue::Graph(body.graph));
    b.output("s_final");
    b.output("scans");
    b
}

#[test]
fn loop_stacks_its_scan_outputs_over_an_unknown_number_of_iterations() {
    let g = infer_built(loop_graph(false, 3)).expect("infers");
    assert_eq!(typed(&g, "s_final"), Some((DataType::F32, None)));
    assert_eq!(typed(&g, "scans"), Some((DataType::F32, Some(vec![Dim::Unknown, Dim::Value(3)]))));
}

#[test]
fn loop_refuses_a_body_with_a_number_of_outputs_the_node_does_not_have() {
    assert_eq!(
        refusal(loop_graph(false, 2)),
        "[TypeInferenceError] Graph attribute inferencing returned type information for 2 outputs. Expected 3"
    );
}

#[test]
fn loop_refuses_a_body_that_changes_the_type_of_its_state() {
    let e = refusal(loop_graph(true, 3));
    assert_eq!(
        e,
        "[TypeInferenceError] Input element type of 7 does not match existing output type of 1"
    );
}

/// A `Scan` of version `version` with one state variable and one scan input, whose body adds the scanned row to the
/// state and emits the row.
fn scan_graph(
    version: i64,
    state: crate::model::ValueType,
    scanned: crate::model::ValueType,
) -> Builder {
    let mut body = Builder::named("body");
    for name in ["s_in", "row"] {
        let id = body.value(name);
        body.graph.inputs.push(id);
    }
    body.node("next", "Identity", &["s_in"], &["s_out"]);
    body.node("emit", "Identity", &["row"], &["row_out"]);
    body.output("s_out");
    body.output("row_out");
    let mut b = Builder::named("g");
    let mut inputs = Vec::new();
    if version == 8 {
        b.input("lens", ty(DataType::I64, &[2]));
        inputs.push("lens");
    }
    b.input("s0", state);
    b.input("xs", scanned);
    inputs.extend(["s0", "xs"]);
    let n = b.node_in("", version, "scan", "Scan", &inputs, &["s_final", "ys"]);
    b.attribute(n, "body", AttrValue::Graph(body.graph));
    b.attribute(n, "num_scan_inputs", AttrValue::Int(1));
    b.output("s_final");
    b.output("ys");
    b
}

#[test]
fn scan_stacks_its_outputs_along_the_scanned_axis() {
    let g = infer_built(scan_graph(16, ty(DataType::F32, &[3]), ty(DataType::F32, &[5, 3])))
        .expect("infers");
    assert_eq!(typed(&g, "s_final"), Some((DataType::F32, fixed(&[3]))));
    assert_eq!(typed(&g, "ys"), Some((DataType::F32, fixed(&[5, 3]))));
}

#[test]
fn scan_reads_its_axes_from_the_attributes_and_counts_negative_ones_from_the_end() {
    let mut b = scan_graph(16, ty(DataType::F32, &[3]), ty(DataType::F32, &[3, 5]));
    b.attribute(0, "scan_input_axes", AttrValue::Ints(vec![-1]));
    b.attribute(0, "scan_output_axes", AttrValue::Ints(vec![1]));
    let g = infer_built(b).expect("infers");
    assert_eq!(typed(&g, "ys"), Some((DataType::F32, fixed(&[3, 5]))));
}

#[test]
fn scan_without_shapes_keeps_the_element_types() {
    let g = infer_built(scan_graph(16, no_shape(DataType::F32), no_shape(DataType::F32)))
        .expect("infers");
    assert_eq!(typed(&g, "s_final"), Some((DataType::F32, None)));
    assert_eq!(typed(&g, "ys"), Some((DataType::F32, None)));
}

#[test]
fn scan_refuses_axes_whose_count_or_value_does_not_fit() {
    let mut b = scan_graph(16, ty(DataType::F32, &[3]), ty(DataType::F32, &[5, 3]));
    b.attribute(0, "scan_input_axes", AttrValue::Ints(vec![0, 1]));
    assert_eq!(
        refusal(b),
        "[ShapeInferenceError] Number of scan input axes specified (2) is not equal to number of scan inputs (1)."
    );
    let mut b = scan_graph(16, ty(DataType::F32, &[3]), ty(DataType::F32, &[5, 3]));
    b.attribute(0, "scan_input_axes", AttrValue::Ints(vec![2]));
    assert_eq!(
        refusal(b),
        "[ShapeInferenceError] scan_input_axes axis value 2 is invalid for a tensor of rank 2"
    );
    let mut b = scan_graph(16, ty(DataType::F32, &[3]), ty(DataType::F32, &[5, 3]));
    b.attribute(0, "scan_output_axes", AttrValue::Ints(vec![-3]));
    assert_eq!(
        refusal(b),
        "[ShapeInferenceError] scan_output_axes axis value -3 is invalid for a tensor of rank 2"
    );
}

#[test]
fn scan_refuses_a_negative_number_of_scan_inputs() {
    let mut b = scan_graph(16, ty(DataType::F32, &[3]), ty(DataType::F32, &[5, 3]));
    b.graph.nodes[0].attributes[1].value = AttrValue::Int(-1);
    assert_eq!(
        refusal(b),
        "[ShapeInferenceError] narrow: value -1 cannot be represented in target type"
    );
}

/// The graph of the first attribute of the first node of a built graph (the body or the then branch).
fn body_mut(b: &mut Builder) -> &mut Graph {
    match &mut b.graph.nodes[0].attributes[0].value {
        AttrValue::Graph(g) => g,
        other => panic!("not a graph: {other:?}"),
    }
}

/// Output `k` of a subgraph becomes a value of the outer graph that nothing types.
fn untyped_output(g: &mut Graph, k: usize) {
    g.values.push(crate::model::Value { name: "u".into(), ty: None });
    g.outputs[k] = u32::try_from(g.values.len() - 1).expect("an index");
}

/// A value of the main graph loses its type, or takes another.
fn retype(b: &mut Builder, name: &str, t: Option<crate::model::ValueType>) {
    let id = b.value(name);
    b.graph.values[id as usize].ty = t;
}

/// A branch whose only output is a value of the outer graph, read as it is.
fn reading(name: &str, source: &str) -> Graph {
    let mut g = Builder::named(name);
    g.output(source);
    g.graph
}

#[test]
fn if_refuses_a_branch_output_that_has_a_type_against_one_that_has_none() {
    let build = |version, then_: &str, else_: &str| {
        let mut b =
            if_graph(version, ty(DataType::F32, &[2]), ty(DataType::F32, &[2]), &[], &[], &["y"]);
        b.value("u");
        b.graph.nodes[0].attributes[0].value = AttrValue::Graph(reading("then", then_));
        b.graph.nodes[0].attributes[1].value = AttrValue::Graph(reading("else", else_));
        b
    };
    let codes = "[TypeInferenceError] Mismatched type for output 0 then=1 else=0";
    assert_eq!(refusal(build(7, "a", "u")), codes);
    assert_eq!(refusal(build(11, "a", "u")), codes);
    assert_eq!(
        refusal(build(13, "a", "u")),
        "[TypeInferenceError] Mismatched type: inferred=0 declared=1"
    );
    // Two branches without a type leave the output without one.
    for version in [7, 11, 13] {
        let g = infer_built(build(version, "u", "u")).expect("infers");
        assert_eq!(typed(&g, "y"), None, "{version}");
    }
}

#[test]
fn loop_without_body_outputs_or_with_an_untyped_one() {
    let g = infer_built(loop_graph(false, 0)).expect("a body without outputs gives no types");
    assert_eq!(typed(&g, "scans"), None);
    let mut b = loop_graph(false, 3);
    untyped_output(body_mut(&mut b), 1);
    assert_eq!(
        refusal(b),
        "[TypeInferenceError] Loop 'body' subgraph outputs should all be tensors or sequences or optionals, but \
         output 0 was 0"
    );
    // A scan output without a shape leaves the stacked output without one.
    let mut b = loop_graph(false, 3);
    retype(&mut b, "x", Some(no_shape(DataType::F32)));
    let g = infer_built(b).expect("infers");
    assert_eq!(typed(&g, "scans"), Some((DataType::F32, None)));
}

#[test]
fn scan_refuses_an_untyped_input_and_a_body_that_does_not_fit() {
    for version in [8, 16] {
        let mut b = scan_graph(version, ty(DataType::F32, &[2, 3]), ty(DataType::F32, &[2, 5, 3]));
        retype(&mut b, "xs", None);
        let input = if version == 8 { 2 } else { 1 };
        assert_eq!(
            refusal(b),
            format!("[TypeInferenceError] Scan input {input} was not a tensor."),
            "{version}"
        );
        let mut b = scan_graph(version, ty(DataType::F32, &[2, 3]), ty(DataType::F32, &[2, 5, 3]));
        body_mut(&mut b).outputs.clear();
        let g = infer_built(b).expect("a body without outputs gives no types");
        assert_eq!(typed(&g, "ys"), None, "{version}");
        let mut b = scan_graph(version, ty(DataType::F32, &[2, 3]), ty(DataType::F32, &[2, 5, 3]));
        body_mut(&mut b).outputs.pop();
        assert_eq!(
            refusal(b),
            "[TypeInferenceError] Graph attribute inferencing returned type information for 1 outputs. Expected 2",
            "{version}"
        );
        let mut b = scan_graph(version, ty(DataType::F32, &[2, 3]), ty(DataType::F32, &[2, 5, 3]));
        untyped_output(body_mut(&mut b), 1);
        assert_eq!(
            refusal(b),
            "[TypeInferenceError] Scan 'body' subgraph outputs should all be tensors but output 1 was not",
            "{version}"
        );
    }
}

#[test]
fn a_body_refuses_a_number_of_inputs_the_node_does_not_give_and_an_input_that_is_a_weight() {
    let mut b = loop_graph(false, 3);
    body_mut(&mut b).inputs.pop();
    assert_eq!(refusal(b), "[ShapeInferenceError] Graph has 2 inputs but 3 were provided");
    let mut b = loop_graph(false, 3);
    let body = body_mut(&mut b);
    let s_in = body.inputs[2];
    body.initializers.push(crate::model::Initializer { value: s_in, tensor: 0 });
    assert_eq!(
        refusal(b),
        "[ShapeInferenceError] Cannot use the same name as both a subgraph initializer and subgraph input: s_in"
    );
}

#[test]
fn inference_with_symbols_names_the_unknown_sizes_of_a_body() {
    let mut b = loop_graph(false, 3);
    let n = crate::tensor::SymbolicShape::new(vec![Dim::Param("N".into())]).expect("a shape");
    retype(&mut b, "s0", Some(crate::model::ValueType { dtype: DataType::F32, shape: Some(n) }));
    let opsets = vec![Opset { domain: String::new(), version: 17 }];
    let model = Model { opsets, graph: b.graph, functions: Vec::new() };
    let model = super::infer_model_with_symbols(&model, &b.weights).expect("infers");
    let dims = typed(&model.graph, "scans").and_then(|(_, d)| d).expect("a shape");
    assert!(matches!(&dims[0], Dim::Param(p) if p.starts_with("unk__")), "{dims:?}");
    assert_eq!(dims[1], Dim::Value(3));
}

#[test]
fn scan_8_reads_no_batch_from_a_scanned_input_of_two_dimensions() {
    let g = infer_built(scan_graph(8, ty(DataType::F32, &[2, 3]), ty(DataType::F32, &[2, 5])))
        .expect("infers");
    assert_eq!(typed(&g, "ys"), Some((DataType::F32, Some(vec![Dim::Unknown, Dim::Unknown]))));
}

#[test]
fn scan_8_keeps_the_batch_and_the_sequence_of_its_inputs() {
    let g = infer_built(scan_graph(8, ty(DataType::F32, &[2, 3]), ty(DataType::F32, &[2, 5, 3])))
        .expect("infers");
    assert_eq!(typed(&g, "s_final"), Some((DataType::F32, fixed(&[2, 3]))));
    assert_eq!(typed(&g, "ys"), Some((DataType::F32, fixed(&[2, 5, 3]))));
    let g = infer_built(scan_graph(8, no_shape(DataType::F32), no_shape(DataType::F32)))
        .expect("infers");
    assert_eq!(typed(&g, "ys"), Some((DataType::F32, None)));
}
