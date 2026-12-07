//! The inference of quantized operators of the original's own domain on inputs left out or without shape, axes out
//! of range and ranks that differ (026 T374).

use super::{Inferred, OneNode, fixed};
use crate::tensor::{DataType, Dim};

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

fn message(node: &OneNode) -> String {
    node.infer().expect_err("refused").message
}

fn inferred(node: &OneNode) -> Vec<Option<Inferred>> {
    node.infer().expect("infers")
}

fn q(op: &'static str) -> OneNode {
    OneNode::new(CONTRIB, op)
}

/// A scale and a zero point of `U8`, named apart.
fn params(node: OneNode, names: [&'static str; 2]) -> OneNode {
    node.input(names[0], DataType::F32, &[]).input(names[1], DataType::U8, &[])
}

#[test]
fn quantize_without_zero_point_gives_eight_bit_unsigned() {
    let quantize =
        q("QuantizeLinear").input("x", DataType::F32, &[2]).input("s", DataType::F32, &[]);
    assert_eq!(inferred(&quantize), vec![Some((DataType::U8, fixed(&[2])))]);
}

#[test]
fn quantized_add_of_an_operand_without_shape() {
    let add = |a: Option<Vec<Dim>>, b: Option<Vec<Dim>>| {
        let n = params(q("QLinearAdd").input_dims("a", DataType::U8, a), ["as", "az"]);
        let n = params(n.input_dims("b", DataType::U8, b), ["bs", "bz"]);
        params(n, ["ys", "yz"])
    };
    let unknown = vec![Some((DataType::U8, None))];
    assert_eq!(inferred(&add(None, fixed(&[2]))), unknown);
    assert_eq!(inferred(&add(fixed(&[2]), None)), unknown);
}

const TENSORS: [[&str; 3]; 3] = [["t0", "s0", "z0"], ["t1", "s1", "z1"], ["t2", "s2", "z2"]];

fn concat(inputs: &[Option<Vec<Dim>>], axis: Option<i64>) -> OneNode {
    let mut n = params(q("QLinearConcat"), ["ys", "yz"]);
    for (dims, [t, s, z]) in inputs.iter().zip(TENSORS) {
        n = params(n.input_dims(t, DataType::U8, dims.clone()), [s, z]);
    }
    match axis {
        Some(a) => n.int("axis", a),
        None => n,
    }
}

#[test]
fn quantized_concat_checks_its_axis_and_ranks() {
    assert_eq!(inferred(&concat(&[fixed(&[2]), None], Some(0))), vec![Some((DataType::U8, None))]);
    assert_eq!(message(&concat(&[fixed(&[2])], None)), "Required attribute axis is missing");
    assert_eq!(message(&concat(&[fixed(&[2])], Some(-5))), "axis must be in [-rank, rank)");
    assert_eq!(
        message(&concat(&[fixed(&[2]), fixed(&[2, 2])], Some(0))),
        "All inputs to Concat must have same rank"
    );
    let unknown = concat(&[fixed(&[2]), Some(vec![Dim::Unknown])], Some(0));
    assert_eq!(inferred(&unknown), vec![Some((DataType::U8, Some(vec![Dim::Unknown])))]);
    let none = params(q("QLinearConcat"), ["ys", "yz"]);
    assert!(message(&none).contains("has input size 2 not in range [min=3"));
}

#[test]
fn quantized_where_and_softmax() {
    let mut w = q("QLinearWhere").input_dims("c", DataType::Bool, None);
    w = params(w.input("x", DataType::U8, &[2]), ["xs", "xz"]);
    w = params(params(w.input("y", DataType::U8, &[2]), ["ys", "yz"]), ["zs", "zz"]);
    assert_eq!(inferred(&w), vec![Some((DataType::U8, fixed(&[2])))]);
    let softmax = params(
        params(q("QLinearSoftmax").input("x", DataType::U8, &[2]), ["xs", "xz"]),
        ["ys", "yz"],
    )
    .int("axis", -5)
    .int("opset", 13);
    assert_eq!(message(&softmax), "'axis' must be in [-1 , 0]. Its actual value is: -5");
}

#[test]
fn quantized_gemm_of_operands_without_shape_or_of_rank_three() {
    let gemm = |a: Option<Vec<Dim>>, b: Option<Vec<Dim>>| {
        let n = params(q("QGemm").input_dims("a", DataType::U8, a), ["as", "az"]);
        let n = params(n.input_dims("b", DataType::U8, b), ["bs", "bz"]);
        n.missing().input("ys", DataType::F32, &[]).missing()
    };
    let unknown = vec![Some((DataType::F32, None))];
    assert_eq!(inferred(&gemm(None, fixed(&[2, 2]))), unknown);
    assert_eq!(inferred(&gemm(fixed(&[2, 2]), None)), unknown);
    assert_eq!(
        message(&gemm(fixed(&[2, 2, 2]), fixed(&[2, 2]))),
        "First input does not have rank 2"
    );
    assert_eq!(
        message(&gemm(fixed(&[2, 2]), fixed(&[2, 2, 2]))),
        "Second input does not have rank 2"
    );
}

#[test]
fn scales_and_zero_points_of_a_quantized_add_are_checked_when_given() {
    let a = || q("QLinearAdd").input("a", DataType::U8, &[2]).input("as", DataType::F32, &[]);
    let rest = |n: OneNode| {
        params(n.input("b", DataType::U8, &[2]), ["bs", "bz"]).input("ys", DataType::F32, &[])
    };
    let no_output_zero_point = rest(a().input("az", DataType::U8, &[]));
    assert_eq!(inferred(&no_output_zero_point), vec![Some((DataType::U8, fixed(&[2])))]);
    assert_eq!(
        message(&rest(a().missing())),
        "Input data type does not match the expected data type"
    );
    assert!(
        message(&rest(a().input("az", DataType::I8, &[])))
            .starts_with("Input data type does not match the expected data type. Current")
    );
}

fn average_pool(x: Option<Vec<Dim>>) -> OneNode {
    let n = q("QLinearAveragePool").input_dims("x", DataType::U8, x);
    params(params(n, ["xs", "xz"]), ["ys", "yz"])
        .ints("kernel_shape", &[1, 1])
        .int("channels_last", 1)
}

#[test]
fn channels_last_pools_of_inputs_without_shape_or_of_low_rank() {
    assert_eq!(inferred(&average_pool(None)), vec![Some((DataType::U8, None))]);
    assert!(average_pool(fixed(&[2, 2])).infer().is_err());
    let global = |x: Option<Vec<Dim>>| {
        q("QLinearGlobalAveragePool").input_dims("x", DataType::U8, x).int("channels_last", 1)
    };
    let global = |x| params(params(global(x), ["xs", "xz"]), ["ys", "yz"]);
    assert_eq!(inferred(&global(None)), vec![Some((DataType::U8, None))]);
    assert_eq!(inferred(&global(fixed(&[3]))), vec![Some((DataType::U8, None))]);
}

#[test]
fn a_quantized_convolution_needs_zero_points_of_its_operands_types() {
    let conv = |xz: DataType, wz: DataType| {
        q("QLinearConv")
            .input("x", DataType::U8, &[1, 1, 2, 2])
            .input("xs", DataType::F32, &[])
            .input("xz", xz, &[])
            .input("w", DataType::U8, &[1, 1, 1, 1])
            .input("ws", DataType::F32, &[])
            .input("wz", wz, &[])
            .input("ys", DataType::F32, &[])
            .input("yz", DataType::U8, &[])
    };
    assert_eq!(
        message(&conv(DataType::I8, DataType::U8)),
        "input and zero_point pair is expected to have be same type."
    );
    assert_eq!(
        message(&conv(DataType::U8, DataType::I8)),
        "weight and zero_point pair is expected to have same type."
    );
}
