//! The inference of tensor operators of the standard domain where the translated cases leave a shape unknown or a
//! check unmet (026 T374).

use super::{OneNode, fixed};
use crate::tensor::{DataType, Dim};

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

fn message(node: &OneNode) -> String {
    node.infer().expect_err("refused").message
}

#[test]
fn gather_nd_without_shapes_or_of_scalars() {
    let out = OneNode::new(STANDARD, "GatherND")
        .input_dims("d", DataType::F32, None)
        .input("i", DataType::I64, &[2, 1])
        .infer()
        .expect("infers");
    assert_eq!(out, vec![Some((DataType::F32, None))]);
    let scalar = OneNode::new(STANDARD, "GatherND").input("d", DataType::F32, &[2, 3]).input(
        "i",
        DataType::I64,
        &[],
    );
    assert_eq!(
        message(&scalar),
        "Both `data` and `indices` input tensors in GatherND op need to have rank larger than 0."
    );
}

fn one_hot(depth: Option<Vec<Dim>>, values: Option<Vec<Dim>>, axis: i64) -> OneNode {
    OneNode::new(STANDARD, "OneHot")
        .version(11)
        .input("i", DataType::I64, &[3])
        .input_dims("depth", DataType::I64, depth)
        .input_dims("values", DataType::F32, values)
        .int("axis", axis)
}

#[test]
fn one_hot_with_unknown_depth_or_values_and_its_axis() {
    let expected = vec![Some((DataType::F32, Some(vec![Dim::Value(3), Dim::Unknown])))];
    assert_eq!(one_hot(None, fixed(&[2]), -1).infer().expect("infers"), expected);
    assert_eq!(one_hot(fixed(&[]), None, -1).infer().expect("infers"), expected);
    let e = message(&one_hot(fixed(&[]), fixed(&[2]), 2));
    assert_eq!(e, "'axis' must be in [-rank(indices), rank(indices)-1]");
}

/// ArgMax of the schema of version 1 (opsets up to 10), without `select_last_index`, reduces its axis to 1 by
/// default.
#[test]
fn arg_max_of_the_first_version_keeps_the_reduced_axis() {
    let out = OneNode::new(STANDARD, "ArgMax")
        .version(10)
        .input("x", DataType::F32, &[2, 3])
        .int("axis", 1)
        .infer()
        .expect("infers");
    assert_eq!(out, vec![Some((DataType::I64, fixed(&[2, 1])))]);
}

#[test]
fn pad_with_pads_of_another_type_is_refused() {
    let pad = OneNode::new(STANDARD, "Pad").version(13).input("x", DataType::F32, &[2, 3]).weight(
        "pads",
        DataType::I32,
        &[4],
        [0_i32; 4].iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    assert_eq!(
        message(&pad),
        "'pads' input must be a 1D (shape: [2 * input_rank]) tensor of type int64"
    );
}

#[test]
fn a_named_dimension_padded_by_zero_keeps_its_name() {
    let pads = [0_i64, 1, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
    let out = OneNode::new(STANDARD, "Pad")
        .version(13)
        .input_dims("x", DataType::F32, Some(vec![Dim::Param("n".into()), Dim::Value(3)]))
        .weight("pads", DataType::I64, &[4], pads)
        .infer()
        .expect("infers");
    assert_eq!(out, vec![Some((DataType::F32, Some(vec![Dim::Param("n".into()), Dim::Value(5)])))]);
}
