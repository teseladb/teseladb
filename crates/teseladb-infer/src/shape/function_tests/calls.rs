//! The inference of calls of a model's functions through their bodies, in the cases the other tests do not reach
//! (026 T374): calls nested past the limit, outputs the call leaves out or the body does not type, and the sizes the
//! inference with a symbol table names.

use super::super::{infer_model, infer_model_with_symbols};
use super::{MAX_FUNCTION_DEPTH, chain, local_model};
use crate::model::{Model, ValueType};
use crate::tensor::{DataType, Dim, SymbolicShape};

#[test]
fn calls_nested_past_the_limit_are_refused_by_the_inference() {
    let main = r#"<opset_import: [ "" : 22, "test" : 1 ]> agraph (x) => (y) {
        y = test.F0 (x)
    }"#;
    let functions = chain(MAX_FUNCTION_DEPTH + 1);
    let texts: Vec<&str> = functions.iter().map(String::as_str).collect();
    let e = infer_model(&local_model(main, &texts), &[]).expect_err("refused");
    assert!(
        e.to_string().contains(&format!("functions nested deeper than {MAX_FUNCTION_DEPTH}")),
        "{e}"
    );
}

const TWO_OUTPUTS: &str = r#"<opset_import: [ "" : 16 ], domain: "local"> two (a) => (b, c) {
    b = Identity (a)
}"#;

/// The model of `main` and the function `two`, its input `x` of type float and dimensions `dims`.
fn model_of(main: &str, dims: Vec<Dim>) -> Model {
    model_with(main, &[TWO_OUTPUTS], dims)
}

/// The model of `main` and `functions`, its input `x` of type float and dimensions `dims`.
fn model_with(main: &str, functions: &[&str], dims: Vec<Dim>) -> Model {
    let mut m = local_model(main, functions);
    let x = m.graph.value_id("x").expect("x") as usize;
    let shape = SymbolicShape::new(dims).expect("a shape");
    m.graph.values[x].ty = Some(ValueType { dtype: DataType::F32, shape: Some(shape) });
    m
}

/// The element type and dimensions of a value of the inferred main graph.
fn typed(model: &Model, name: &str) -> Option<(DataType, Option<Vec<Dim>>)> {
    let v = model.graph.values.iter().find(|v| v.name == name).expect("a value");
    v.ty.as_ref().map(|t| (t.dtype, t.shape.as_ref().map(|s| s.dims().to_vec())))
}

fn n_by_2() -> Vec<Dim> {
    vec![Dim::Param("N".into()), Dim::Value(2)]
}

#[test]
fn a_call_types_the_outputs_it_writes_and_its_body_types() {
    // The body does not write `c`: the call's second output stays without a type.
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y, z) {
        y, z = local.two (x)
    }"#;
    let model = infer_model(&model_of(main, n_by_2()), &[]).expect("infers");
    assert_eq!(typed(&model, "y"), Some((DataType::F32, Some(n_by_2()))));
    assert_eq!(typed(&model, "z"), None);
    // A call that leaves its second output out.
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {
        y, = local.two (x)
    }"#;
    let model = infer_model(&model_of(main, n_by_2()), &[]).expect("infers");
    assert_eq!(typed(&model, "y"), Some((DataType::F32, Some(n_by_2()))));
}

const BOTH_OUTPUTS: &str = r#"<opset_import: [ "" : 16 ], domain: "local"> both (a) => (b, c) {
    b = Identity (a)
    c = Identity (a)
}"#;

/// A call that leaves its first output out types the second; a call whose output the graph declares of another
/// element type than the body gives it is refused, naming the call.
#[test]
fn a_call_types_the_outputs_it_names_and_refuses_a_declared_type_its_body_contradicts() {
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (z) {
        , z = local.both (x)
    }"#;
    let model = infer_model(&model_with(main, &[BOTH_OUTPUTS], n_by_2()), &[]).expect("infers");
    assert_eq!(typed(&model, "z"), Some((DataType::F32, Some(n_by_2()))));

    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y, z) {
        y, z = local.both (x)
    }"#;
    let mut model = model_with(main, &[BOTH_OUTPUTS], n_by_2());
    let z = model.graph.value_id("z").expect("z") as usize;
    model.graph.values[z].ty = Some(ValueType { dtype: DataType::I64, shape: None });
    let e = infer_model(&model, &[]).expect_err("refused");
    let text = e.to_string();
    assert!(text.contains("Inferred elem type differs") && text.contains("both"), "{text}");
}

/// Inference through bodies: a call that leaves an attribute to its default, a body of a tensor constant, and a
/// function and a node of the long name of the standard domain.
#[test]
fn inference_through_bodies_reads_defaults_tensors_and_the_long_name_of_the_standard_domain() {
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {
        y0 = local.myfun (x)
        y = Twice (y0)
    }"#;
    let myfun = r#"<opset_import: [ "" : 16 ], domain: "local"> myfun <a: float=1.0> (x) => (y) {
        x2 = Constant <value_float: float=@a>()
        x3 = CastLike (x2, x)
        y = Add (x, x3)
    }"#;
    let twice = r#"<opset_import: [ "" : 16, "ai.onnx" : 16 ], domain: "ai.onnx"> Twice (a) => (b) {
        two = Constant <value = float[1] {2.0}> ()
        b = ai.onnx.Mul (a, two)
    }"#;
    let model = model_with(main, &[myfun, twice], vec![Dim::Value(2)]);
    let model = infer_model(&model, &[]).expect("infers");
    assert_eq!(typed(&model, "y0"), Some((DataType::F32, Some(vec![Dim::Value(2)]))));
    assert_eq!(typed(&model, "y"), Some((DataType::F32, Some(vec![Dim::Value(2)]))));
}

/// The expansion of a call names the body's named nodes with its prefix, keeps an input left out and a name the body
/// reads without defining it, and refuses a call of more outputs than the function.
#[test]
fn an_expanded_call_names_its_nodes_and_keeps_the_names_it_does_not_bind() {
    let text = r#"<domain: "test", opset_import: [ "" : 18 ]> G (a, b) => (c) {
        c = Pad (a, , undefined)
    }"#;
    let mut f = super::function(text);
    f.nodes[0].name = Some("pad".into());
    let source = super::Source([(f.name.clone(), f)].into_iter().collect());
    let out = super::expand(&super::main_graph("y = test.G (x)"), &source).expect("expands");
    let pad = &out.nodes[0];
    assert!(pad.name.ends_with("_pad") && pad.name != "_pad", "{:?}", out.nodes);
    assert_eq!(super::names(&out, &pad.inputs), ["x", "", "undefined"]);
    let e = super::expand(&super::main_graph("y, z = test.G (x)"), &source).expect_err("refused");
    assert_eq!(e, super::FunctionError::TooManyParameters { op: "G".into() });
}

/// A body's attributes as the node keeps them: a list of strings passes; a tensor of strings, a subgraph with weights
/// and a type attribute are refused.
#[test]
fn a_body_keeps_lists_of_strings_and_refuses_what_a_node_cannot_hold() {
    let body = |nodes: &str| {
        let f =
            super::function(&format!("<opset_import: [\"\" : 18]> main (x) => (y) {{ {nodes} }}"));
        let call = super::call_of_nothing();
        super::body_graph(&f, &call)
    };
    let g = body(r#"y = Identity <names: strings = ["p", "q"]> (x)"#).expect("a graph");
    assert_eq!(
        g.nodes[0].attribute("names").map(|a| a.value.clone()),
        Some(crate::model::AttrValue::Strings(vec![b"p".to_vec(), b"q".to_vec()]))
    );
    for nodes in [
        r#"y = Constant <value: tensor = string[1] {"s"}> ()"#,
        "y = If (x) <then_branch: graph = t () => (r) <float[1] w = {1.0}> { r = Identity (w) }, \
         else_branch: graph = e () => (s) { s = Identity (x) }>",
        "y = Identity <t: type_proto = float[2]> (x)",
    ] {
        let e = body(nodes).expect_err("refused");
        assert!(matches!(e, super::FunctionError::Unsupported(_)), "{nodes}: {e:?}");
    }
}

#[test]
fn inference_with_symbols_names_the_unknown_sizes_of_a_call() {
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {
        y, = local.two (x)
    }"#;
    let dims = vec![Dim::Param("N".into()), Dim::Unknown];
    let model = infer_model_with_symbols(&model_of(main, dims), &[]).expect("infers");
    let (_, dims) = typed(&model, "y").expect("a type");
    let dims = dims.expect("a shape");
    assert_eq!(dims[0], Dim::Param("N".into()));
    assert!(matches!(&dims[1], Dim::Param(p) if p.starts_with("unk__")), "{dims:?}");
}
