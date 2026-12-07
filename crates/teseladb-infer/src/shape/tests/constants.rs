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
    // The type of a value of the table is not in the context of the type function, which leaves it unset; the
    // data is read for propagation.
    assert_eq!(c.infer().expect("infers"), vec![None]);
    let missing = OneNode::new(STANDARD, "Constant")
        .attribute("value", AttrValue::Tensor(TensorValue::Table(5)));
    let e = missing.infer().expect_err("refused");
    assert_eq!(e.message, "tensor 5 is not in the table of tensors");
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
