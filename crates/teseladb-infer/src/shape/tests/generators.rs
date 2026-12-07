//! The inference of the generator operators (Constant, ConstantOfShape, EyeLike and Range of both domains) on the
//! inputs and attributes the translated cases leave out (026 T374).

use super::{Inferred, OneNode, fixed};
use crate::model::{AttrValue, TensorValue};
use crate::tensor::{DataType, Dim};

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

fn message(node: &OneNode) -> String {
    node.infer().expect_err("refused").message
}

fn inferred(node: &OneNode) -> Vec<Option<Inferred>> {
    node.infer().expect("infers")
}

fn scalar(node: OneNode, name: &'static str, dtype: DataType, bytes: Vec<u8>) -> OneNode {
    node.weight(name, dtype, &[], bytes)
}

fn f64s(v: f64) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

#[test]
fn standard_range_of_doubles_and_its_refusals() {
    let range = |limit_type: DataType, limit: Vec<u8>, dims: &[usize]| {
        scalar(OneNode::new(STANDARD, "Range"), "s", DataType::F64, f64s(0.0))
            .weight("l", limit_type, dims, limit)
            .weight("d", DataType::F64, &[], f64s(0.5))
    };
    assert_eq!(
        inferred(&range(DataType::F64, f64s(2.0), &[])),
        vec![Some((DataType::F64, fixed(&[4])))]
    );
    assert_eq!(
        message(&range(DataType::F32, 2.0_f32.to_le_bytes().to_vec(), &[])),
        "All inputs to 'Range' op must be of the same type"
    );
    assert!(message(&range(DataType::F64, f64s(2.0), &[1])).starts_with("Input to 'Range' op"));
}

#[test]
fn contrib_range_reads_short_integers_and_doubles() {
    let short = |v: i16| v.to_le_bytes().to_vec();
    let range = scalar(OneNode::new(CONTRIB, "Range"), "s", DataType::I16, short(1))
        .weight("l", DataType::I16, &[], short(7))
        .weight("d", DataType::I16, &[], short(2));
    assert_eq!(inferred(&range), vec![Some((DataType::I16, fixed(&[3])))]);
    let range = scalar(OneNode::new(CONTRIB, "Range"), "s", DataType::F64, f64s(0.0)).weight(
        "l",
        DataType::F64,
        &[],
        f64s(1.5),
    );
    assert_eq!(inferred(&range), vec![Some((DataType::F64, fixed(&[2])))]);
}

#[test]
fn constant_takes_one_value_attribute() {
    let two = OneNode::new(STANDARD, "Constant").int("value_int", 1).ints("value_ints", &[1, 2]);
    assert!(message(&two).starts_with("One and only one of the attributes"));
}

fn constant_of_shape(value: Option<Vec<usize>>) -> OneNode {
    let node = OneNode::new(STANDARD, "ConstantOfShape");
    match value {
        None => node,
        Some(dims) => node.attribute(
            "value",
            AttrValue::Tensor(TensorValue::Inline { dtype: DataType::F32, dims, data: vec![0; 4] }),
        ),
    }
}

#[test]
fn constant_of_shape_refuses_a_value_of_two_dimensions_and_negative_sizes() {
    let wide = constant_of_shape(Some(vec![1, 1])).input("s", DataType::I64, &[2]);
    assert!(message(&wide).starts_with("Attribute expected to have a one-dim tensor"));
    let negative = constant_of_shape(None).weight(
        "s",
        DataType::I64,
        &[2],
        [2_i64, -1].iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    assert_eq!(message(&negative), "shape input tensor must have non-negative elements");
    let unknown = constant_of_shape(None).input_dims("s", DataType::I64, Some(vec![Dim::Unknown]));
    assert_eq!(inferred(&unknown), vec![Some((DataType::F32, None))]);
}

#[test]
fn eye_like_keeps_a_matrix_and_takes_its_type_from_the_input_or_the_attribute() {
    let eye = |dims: &[usize]| OneNode::new(STANDARD, "EyeLike").input("x", DataType::F32, dims);
    assert_eq!(inferred(&eye(&[2, 3])), vec![Some((DataType::F32, fixed(&[2, 3])))]);
    let typed = eye(&[2, 2]).int("dtype", 7);
    assert_eq!(inferred(&typed), vec![Some((DataType::I64, fixed(&[2, 2])))]);
    assert_eq!(message(&eye(&[2, 2, 2])), "Input tensor must be 2-dimensional");
    let unshaped = OneNode::new(STANDARD, "EyeLike").input_dims("x", DataType::F32, None);
    assert_eq!(inferred(&unshaped), vec![Some((DataType::F32, None))]);
}
