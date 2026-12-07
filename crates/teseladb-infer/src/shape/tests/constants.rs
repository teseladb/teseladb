//! The data of a Constant node as inference reads it: a list of floats, a tensor of the model's table, and the
//! attributes that are not its value (026 T374).

use super::{OneNode, fixed};
use crate::model::{AttrValue, TensorValue};
use crate::tensor::DataType;

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

#[test]
fn a_constant_of_floats_types_its_output() {
    let c = OneNode::new(STANDARD, "Constant")
        .attribute("value_floats", AttrValue::Floats(vec![1.0, 2.0]));
    assert_eq!(c.infer().expect("infers"), vec![Some((DataType::F32, fixed(&[2])))]);
}

#[test]
fn a_constant_of_a_tensor_of_the_table() {
    let data: Vec<u8> = [2_i64, 3].iter().flat_map(|v| v.to_le_bytes()).collect();
    let c = OneNode::new(STANDARD, "Constant")
        .table(DataType::I64, &[2], data)
        .attribute("value", AttrValue::Tensor(TensorValue::Table(0)));
    // As in the original, the output takes the type and the shape of the tensor, here kept in the table.
    assert_eq!(c.infer().expect("infers"), vec![Some((DataType::I64, fixed(&[2])))]);
    let missing = OneNode::new(STANDARD, "Constant")
        .attribute("value", AttrValue::Tensor(TensorValue::Table(5)));
    let e = missing.infer().expect_err("refused");
    assert_eq!(e.message, "tensor 5 is not in the table of tensors");
}

/// The type a Constant takes from a tensor of the table reaches the nodes that read it: `Relu` keeps it, and `Shape`
/// propagates its sizes to `Reshape`.
#[test]
fn a_constant_of_the_table_types_the_nodes_after_it() {
    use std::borrow::Cow;

    use crate::model::{Model, Opset, Weight};
    use crate::optimize::tests::{Builder, ty};
    use crate::shape::infer_model;
    let mut b = Builder::named("g");
    b.input("x", ty(DataType::F32, &[6]));
    b.weights.push(Weight {
        name: "table0".into(),
        dtype: DataType::F32,
        dims: vec![2, 3],
        data: Cow::Owned(vec![0; 24]),
    });
    let c = b.node("c", "Constant", &[], &["k"]);
    b.attribute(c, "value", AttrValue::Tensor(TensorValue::Table(0)));
    b.node("relu", "Relu", &["k"], &["r"]);
    b.node("shape", "Shape", &["k"], &["s"]);
    b.node("reshape", "Reshape", &["x", "s"], &["y"]);
    b.output("r");
    b.output("y");
    let opsets = vec![Opset { domain: String::new(), version: 17 }];
    let model = Model { opsets, graph: b.graph, functions: Vec::new() };
    let model = infer_model(&model, &b.weights).expect("infers");
    let of = |name: &str| {
        let v = model.graph.values.iter().find(|v| v.name == name).expect("a value");
        v.ty.as_ref().map(|t| (t.dtype, t.shape.as_ref().map(|s| s.dims().to_vec())))
    };
    assert_eq!(of("k"), Some((DataType::F32, fixed(&[2, 3]))));
    assert_eq!(of("r"), Some((DataType::F32, fixed(&[2, 3]))));
    assert_eq!(of("s"), Some((DataType::I64, fixed(&[2]))));
    assert_eq!(of("y"), Some((DataType::F32, fixed(&[2, 3]))));
}

#[test]
fn a_sparse_value_is_not_read_as_data() {
    let inline = TensorValue::Inline { dtype: DataType::F32, dims: vec![1], data: vec![0; 4] };
    let c = OneNode::new(STANDARD, "Constant").attribute("sparse_value", AttrValue::Tensor(inline));
    assert!(c.infer().is_ok());
    let table = OneNode::new(STANDARD, "Constant")
        .table(DataType::F32, &[1], vec![0; 4])
        .attribute("sparse_value", AttrValue::Tensor(TensorValue::Table(0)));
    assert!(table.infer().is_ok());
}
