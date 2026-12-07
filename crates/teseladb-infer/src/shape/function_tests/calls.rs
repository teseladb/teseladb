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
    let mut m = local_model(main, &[TWO_OUTPUTS]);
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
