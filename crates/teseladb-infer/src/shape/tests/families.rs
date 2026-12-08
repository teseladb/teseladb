//! The inference of operators of several families of the standard domain on inputs without shape, axes out of
//! range and attributes the translated cases leave out (026 T374).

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

fn one(dtype: DataType, dims: Option<Vec<Dim>>) -> Vec<Option<Inferred>> {
    vec![Some((dtype, dims))]
}

/// An operator of the standard domain at an opset.
fn op(name: &'static str, opset: i64) -> OneNode {
    OneNode::new(STANDARD, name).version(opset).opset(opset)
}

#[test]
fn operators_that_keep_their_first_input() {
    let x = |name, opset| op(name, opset).input("x", DataType::I32, &[2, 3]);
    for (name, opset) in [("BitwiseNot", 18), ("Affine", 9), ("ScaledTanh", 9)] {
        assert_eq!(inferred(&x(name, opset)), one(DataType::I32, fixed(&[2, 3])), "{name}");
    }
}

#[test]
fn inputs_without_shape_leave_the_output_shape_unknown() {
    let not = op("Not", 17).input_dims("x", DataType::Bool, None);
    assert_eq!(inferred(&not), one(DataType::Bool, None));
    let expand =
        op("Expand", 17).input("x", DataType::F32, &[2]).input_dims("s", DataType::I64, None);
    assert_eq!(inferred(&expand), one(DataType::F32, None));
    let transpose = op("ConvTranspose", 17).input("x", DataType::F32, &[1, 1, 4, 4]).input_dims(
        "w",
        DataType::F32,
        None,
    );
    assert_eq!(inferred(&transpose), one(DataType::F32, None));
    let flatten = op("Flatten", 17).input_dims("x", DataType::F32, None);
    assert_eq!(inferred(&flatten), one(DataType::F32, None));
    let dropout = op("Dropout", 17)
        .input("x", DataType::F32, &[2])
        .input_dims("r", DataType::F32, None)
        .input_dims("t", DataType::Bool, None);
    assert_eq!(inferred(&dropout), one(DataType::F32, fixed(&[2])));
    let reduce = op("ReduceSum", 17).input_dims("x", DataType::F32, None);
    assert_eq!(inferred(&reduce), one(DataType::F32, None));
    let arg_max = op("ArgMax", 17).input_dims("x", DataType::F32, None);
    assert_eq!(inferred(&arg_max), one(DataType::I64, None));
}

#[test]
fn a_recurrent_network_reads_its_sizes_from_a_sequence_of_rank_three() {
    let rnn = |x: Option<Vec<Dim>>| {
        op("RNN", 17).input_dims("x", DataType::F32, x).input("w", DataType::F32, &[1, 4, 3]).input(
            "r",
            DataType::F32,
            &[1, 4, 4],
        )
    };
    let unknown = Some(vec![Dim::Unknown, Dim::Value(1), Dim::Unknown, Dim::Unknown]);
    assert_eq!(inferred(&rnn(None)), one(DataType::F32, unknown));
    assert_eq!(message(&rnn(fixed(&[2, 3]))), "First input tensor must have rank 3");
}

#[test]
fn reductions_check_their_axes() {
    let x = |name| op(name, 17).input("x", DataType::F32, &[2, 3]);
    let axes = || x("ReduceSum").weight("a", DataType::I64, &[1], i64s(&[0]));
    assert_eq!(
        message(&axes().ints("axes", &[0])),
        "axes as an input and attribute cannot be specified at the same time."
    );
    let noop = axes().int("noop_with_empty_axes", 1);
    assert_eq!(inferred(&noop), one(DataType::F32, fixed(&[1, 3])));
    for a in [-5, 5] {
        let mean = x("ReduceMean").ints("axes", &[a]);
        assert_eq!(message(&mean), "axis must be in [-rank, rank-1]. input rank was 2");
        let arg_max = x("ArgMax").int("axis", a);
        assert_eq!(message(&arg_max), "'axis' must be in [-rank(indices), rank(indices)-1]");
    }
}

#[test]
fn attributes_the_translated_cases_leave_out() {
    let conv = op("Conv", 17)
        .input("x", DataType::F32, &[1, 1, 4, 4])
        .input("w", DataType::F32, &[1, 1, 2, 2])
        .ints("strides", &[1]);
    assert_eq!(message(&conv), "Attribute strides has incorrect size");
    let dequantize = op("DequantizeLinear", 23)
        .input("x", DataType::U8, &[2])
        .input("s", DataType::F32, &[])
        .int("output_dtype", 1);
    assert_eq!(inferred(&dequantize), one(DataType::F32, fixed(&[2])));
    let pad = op("Pad", 10).input("x", DataType::F32, &[2]);
    assert_eq!(message(&pad), "Attribute value for pads is required");
}
