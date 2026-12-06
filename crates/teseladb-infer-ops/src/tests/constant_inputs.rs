//! A prepared model gives each kernel the constants its node reads when it builds it (026 FR-121), as the original's
//! session state hands its kernels the constant initializers: Div checks a constant divisor at creation and a divisor
//! of 0 fails the preparation.

use std::borrow::Cow;

use teseladb_infer::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use teseladb_infer::plan::prepare::{PrepareError, prepare};
use teseladb_infer::tensor::DataType;

use crate::cpu::detected_cpu;

/// The standard opset of the test models.
const OPSET: i64 = 17;

fn value(name: &str, dtype: DataType) -> Value {
    Value { name: name.to_string(), ty: Some(ValueType { dtype, shape: None }) }
}

fn node(op_type: &str, inputs: &[u32], outputs: &[u32]) -> Node {
    Node {
        name: op_type.to_string(),
        domain: String::new(),
        op_type: op_type.to_string(),
        overload: String::new(),
        version: OPSET,
        inputs: inputs.iter().map(|&v| Some(v)).collect(),
        outputs: outputs.iter().map(|&v| Some(v)).collect(),
        attributes: Vec::new(),
    }
}

fn model_of(graph: Graph) -> Model {
    Model { opsets: vec![Opset { domain: String::new(), version: OPSET }], graph, functions: Vec::new() }
}

/// `q = a / d` of `i32`, `d` a weight of value `divisor`.
fn division(divisor: i32) -> (Model, Vec<Weight<'static>>) {
    let weights = vec![Weight {
        name: "d".into(),
        dtype: DataType::I32,
        dims: vec![1],
        data: Cow::Owned(divisor.to_le_bytes().to_vec()),
    }];
    let graph = Graph {
        name: "division".into(),
        values: vec![value("a", DataType::I32), value("d", DataType::I32), value("q", DataType::I32)],
        inputs: vec![0],
        outputs: vec![2],
        initializers: vec![Initializer { value: 1, tensor: 0 }],
        nodes: vec![node("Div", &[0, 1], &[2])],
    };
    (model_of(graph), weights)
}

#[test]
fn a_constant_integer_divisor_of_zero_fails_the_preparation() {
    let registry = crate::cpu_kernels().expect("the kernels");
    let (model, weights) = division(0);
    let e = prepare(model, &weights, &registry, detected_cpu(), usize::MAX)
        .expect_err("a constant divisor of 0");
    assert!(matches!(e, PrepareError::Create { .. }), "{e:?}");
    assert!(e.to_string().contains("Div"), "«{e}» names the node");
}

#[test]
fn a_constant_divisor_that_is_not_zero_is_prepared() {
    let registry = crate::cpu_kernels().expect("the kernels");
    let (model, weights) = division(3);
    prepare(model, &weights, &registry, detected_cpu(), usize::MAX).expect("prepared");
}
