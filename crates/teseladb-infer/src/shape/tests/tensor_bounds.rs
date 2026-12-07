//! The bounds of the inference of tensor operators of the standard domain: axes under the negative rank, inputs
//! left out or without a shape, and the arities the schema's check refuses before inference (026 T374).

use super::{Inferred, OneNode, fixed};
use crate::tensor::{DataType, Dim};

const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

fn i64s(v: &[i64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn message(node: &OneNode) -> String {
    node.infer().expect_err("refused").message
}

fn inferred(node: &OneNode) -> Vec<Option<Inferred>> {
    node.infer().expect("infers")
}

fn f32_of(dims: Option<Vec<Dim>>) -> Vec<Option<Inferred>> {
    vec![Some((DataType::F32, dims))]
}

/// An old operator of the standard domain, at its own opset.
fn old(op: &'static str, opset: i64) -> OneNode {
    OneNode::new(STANDARD, op).version(opset).opset(opset)
}

#[test]
fn the_schema_refuses_the_arities_inference_never_sees() {
    let one_hot = OneNode::new(STANDARD, "OneHot")
        .version(11)
        .input("i", DataType::I64, &[3])
        .input("depth", DataType::I64, &[]);
    assert!(message(&one_hot).contains("has input size 2 not in range [min=3, max=3]"));
    let slice = OneNode::new(STANDARD, "Slice").input("x", DataType::F32, &[4]).weight(
        "s",
        DataType::I64,
        &[1],
        i64s(&[0]),
    );
    assert!(message(&slice).contains("has input size 2 not in range [min=3, max=5]"));
    let split = OneNode::new(STANDARD, "Split").input("x", DataType::F32, &[4, 2]).outputs(&[]);
    assert!(message(&split).contains("has output size 0 not in range"));
}

#[test]
fn axes_under_the_negative_rank_are_refused() {
    let one_hot = OneNode::new(STANDARD, "OneHot")
        .version(11)
        .input("i", DataType::I64, &[3])
        .input("depth", DataType::I64, &[])
        .input("values", DataType::F32, &[2])
        .int("axis", -3);
    assert_eq!(message(&one_hot), "'axis' must be in [-rank(indices), rank(indices)-1]");
    let slice = OneNode::new(STANDARD, "Slice")
        .input("x", DataType::F32, &[4, 2])
        .weight("s", DataType::I64, &[1], i64s(&[0]))
        .weight("e", DataType::I64, &[1], i64s(&[2]))
        .weight("a", DataType::I64, &[1], i64s(&[-5]));
    assert_eq!(message(&slice), "Unexpected axis value: -5. Expected range [-2, 2)");
    let squeeze = OneNode::new(STANDARD, "Squeeze").input("x", DataType::F32, &[1, 2]).weight(
        "a",
        DataType::I64,
        &[1],
        i64s(&[-5]),
    );
    assert_eq!(message(&squeeze), "Unexpected axis value: -5. Expected range [-2, 2)");
    let split = OneNode::new(STANDARD, "Split").input("x", DataType::F32, &[4, 2]).int("axis", -5);
    assert_eq!(message(&split), "Invalid value of attribute 'axis'. Rank=2 Value=-5");
}

#[test]
fn compress_along_a_positive_axis_leaves_that_size_unknown() {
    let compress = OneNode::new(STANDARD, "Compress")
        .version(11)
        .input("x", DataType::F32, &[2, 3])
        .input("c", DataType::Bool, &[3])
        .int("axis", 1);
    assert_eq!(inferred(&compress), f32_of(Some(vec![Dim::Value(2), Dim::Unknown])));
}

#[test]
fn tile_refuses_repeats_of_another_type() {
    let tile =
        OneNode::new(STANDARD, "Tile").version(13).input("x", DataType::F32, &[2, 3]).weight(
            "r",
            DataType::I32,
            &[2],
            [1_i32, 2].iter().flat_map(|v| v.to_le_bytes()).collect(),
        );
    assert_eq!(message(&tile), "'Repeats' input must be 1D tensor of type int64");
}

#[test]
fn bit_cast_to_an_unknown_type_is_refused() {
    let cast = old("BitCast", 26).input("a", DataType::F32, &[2]).int("to", 999);
    assert_eq!(message(&cast), "element type unknown (999) is not supported");
}

#[test]
fn slices_of_the_first_version() {
    let no_starts = old("Slice", 9).input("x", DataType::F32, &[4]).ints("ends", &[2]);
    assert_eq!(message(&no_starts), "Incorrect or missing attribute value for starts and ends");
    let before_the_start =
        old("Slice", 9).input("x", DataType::F32, &[4]).ints("starts", &[0]).ints("ends", &[-10]);
    assert_eq!(inferred(&before_the_start), f32_of(Some(vec![Dim::Unknown])));
}

#[test]
fn slices_with_steps_without_data_or_going_nowhere() {
    let slice = |steps: OneNode| {
        steps
            .weight("s", DataType::I64, &[1], i64s(&[3]))
            .weight("e", DataType::I64, &[1], i64s(&[0]))
            .weight("a", DataType::I64, &[1], i64s(&[0]))
    };
    let x = || OneNode::new(STANDARD, "Slice").input("x", DataType::F32, &[4]);
    let unknown_steps = slice(x()).input("st", DataType::I64, &[1]);
    assert_eq!(inferred(&unknown_steps), f32_of(Some(vec![Dim::Unknown])));
    let backwards = slice(x()).weight("st", DataType::I64, &[1], i64s(&[2]));
    assert_eq!(inferred(&backwards), f32_of(fixed(&[0])));
}

#[test]
fn optional_inputs_and_attributes_left_out() {
    let squeeze = OneNode::new(STANDARD, "Squeeze").input("x", DataType::F32, &[1, 2]).missing();
    assert_eq!(inferred(&squeeze), f32_of(fixed(&[2])));
    let split = OneNode::new(STANDARD, "Split")
        .input("x", DataType::F32, &[4, 2])
        .missing()
        .outputs(&["a", "b"]);
    assert_eq!(inferred(&split), vec![Some((DataType::F32, fixed(&[2, 2]))); 2]);
    let unshaped = OneNode::new(STANDARD, "Split").input_dims("x", DataType::F32, None);
    assert_eq!(inferred(&unshaped), f32_of(None));
    for opset in [9, 11] {
        let unsqueeze = old("Unsqueeze", opset).input("x", DataType::F32, &[2]);
        assert_eq!(inferred(&unsqueeze), f32_of(None), "opset {opset}");
    }
}

#[test]
fn an_input_without_shape_leaves_the_shape_unknown() {
    let cast_like = OneNode::new(STANDARD, "CastLike").input_dims("x", DataType::F32, None).input(
        "t",
        DataType::I64,
        &[],
    );
    assert_eq!(inferred(&cast_like), vec![Some((DataType::I64, None))]);
    for opset in [9, 11] {
        let concat = old("Concat", opset)
            .input("a", DataType::F32, &[2])
            .input_dims("b", DataType::F32, None)
            .int("axis", 0);
        assert_eq!(inferred(&concat), f32_of(None), "opset {opset}");
    }
    let scatter = old("TensorScatter", 24).input("cache", DataType::F32, &[2, 4, 3]).input_dims(
        "update",
        DataType::F32,
        None,
    );
    assert_eq!(inferred(&scatter), f32_of(fixed(&[2, 4, 3])));
}
