//! The inference of convolutions of integers and of `Attention` in the cases the translated tests do not reach: inputs
//! without a type or a shape, a list attribute of the wrong size, and the past keys and values that are left out
//! (026 T374).

use super::{OneNode, fixed};
use crate::model::AttrValue;
use crate::tensor::DataType;

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

fn refusal(node: &OneNode) -> String {
    node.infer().expect_err("refused").message
}

#[test]
fn convolutions_of_integers_refuse_an_input_without_a_type() {
    let message = "inputs are expected to have tensor type and output type should not be null.";
    let x_untyped = OneNode::new(STANDARD, "ConvInteger").version(10).opset(10).untyped("x").input(
        "w",
        DataType::U8,
        &[1, 1, 1, 1],
    );
    assert_eq!(refusal(&x_untyped), message);
    let w_untyped = OneNode::new(STANDARD, "ConvInteger")
        .version(10)
        .opset(10)
        .input("x", DataType::U8, &[1, 1, 2, 2])
        .untyped("w");
    assert_eq!(refusal(&w_untyped), message);
    let q = OneNode::new(STANDARD, "QLinearConv")
        .version(10)
        .opset(10)
        .untyped("x")
        .input("x_scale", DataType::F32, &[])
        .input("x_zero_point", DataType::U8, &[])
        .input("w", DataType::U8, &[1, 1, 1, 1])
        .input("w_scale", DataType::F32, &[])
        .input("w_zero_point", DataType::U8, &[])
        .input("y_scale", DataType::F32, &[])
        .input("y_zero_point", DataType::U8, &[]);
    assert!(
        refusal(&q).starts_with("inputs are expected to have tensor type in"),
        "{}",
        refusal(&q)
    );
}

#[test]
fn a_transposed_convolution_refuses_dilations_of_the_wrong_size() {
    let node = OneNode::new(STANDARD, "ConvTranspose")
        .input("x", DataType::F32, &[1, 1, 4, 4])
        .input("w", DataType::F32, &[1, 1, 3, 3])
        .ints("dilations", &[1]);
    assert_eq!(refusal(&node), "Attribute dilations has incorrect size");
}

/// An `Attention` of opset 23 with the shapes of its query, key and value (`None`: a type with no shape).
fn attention(q: Option<&[usize]>, k: Option<&[usize]>, v: Option<&[usize]>) -> OneNode {
    let shape = |d: Option<&[usize]>| d.and_then(fixed);
    OneNode::new(STANDARD, "Attention")
        .version(23)
        .opset(23)
        .input_dims("q", DataType::F32, shape(q))
        .input_dims("k", DataType::F32, shape(k))
        .input_dims("v", DataType::F32, shape(v))
}

fn with_heads(node: OneNode) -> OneNode {
    node.attribute("q_num_heads", AttrValue::Int(3)).attribute("kv_num_heads", AttrValue::Int(3))
}

const Q4: &[usize] = &[2, 3, 4, 8];
const KV4: &[usize] = &[2, 3, 5, 8];

#[test]
fn attention_takes_its_output_from_the_query_and_the_value_it_has_shapes_of() {
    let no_key_shape = attention(Some(Q4), None, Some(KV4)).infer().expect("infers");
    assert_eq!(no_key_shape, vec![Some((DataType::F32, fixed(&[2, 3, 4, 8])))]);
    let no_value_shape = attention(Some(Q4), Some(KV4), None).infer().expect("infers");
    assert_eq!(no_value_shape, vec![Some((DataType::F32, None))]);
    let mixed = with_heads(attention(Some(&[2, 4, 24]), Some(KV4), Some(KV4)));
    assert_eq!(mixed.infer().expect("infers"), vec![Some((DataType::F32, None))]);
    let mixed = attention(Some(Q4), Some(&[2, 5, 24]), Some(&[2, 5, 24]));
    assert_eq!(mixed.infer().expect("infers"), vec![Some((DataType::F32, None))]);
}

#[test]
fn attention_shapes_the_present_values_only_with_both_past_ones() {
    // The present values take the element type of the query from the schema in every case.
    let outputs = ["y", "present_key", "present_value"];
    let no_past = attention(Some(Q4), Some(KV4), Some(KV4)).missing().outputs(&outputs);
    let typed = no_past.infer().expect("infers");
    assert_eq!(typed[1], Some((DataType::F32, None)));
    let past = attention(Some(Q4), Some(KV4), Some(KV4))
        .missing()
        .input("past_key", DataType::F32, &[2, 3, 6, 8])
        .outputs(&outputs);
    assert_eq!(past.infer().expect("infers")[1], Some((DataType::F32, None)));
    let shapeless = attention(Some(Q4), Some(KV4), Some(KV4))
        .missing()
        .input_dims("past_key", DataType::F32, None)
        .input_dims("past_value", DataType::F32, None)
        .outputs(&outputs);
    let typed = shapeless.infer().expect("infers");
    assert_eq!(typed[1], Some((DataType::F32, None)));
    // Without the output of the products of the query and the key, the present values still take the whole length.
    let past = attention(Some(Q4), Some(KV4), Some(KV4))
        .missing()
        .input("past_key", DataType::F32, &[2, 3, 6, 8])
        .input("past_value", DataType::F32, &[2, 3, 6, 8])
        .outputs(&outputs);
    let typed = past.infer().expect("infers");
    assert_eq!(typed[1], Some((DataType::F32, fixed(&[2, 3, 11, 8]))));
    assert_eq!(typed[2], Some((DataType::F32, fixed(&[2, 3, 11, 8]))));
}
