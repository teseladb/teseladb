//! The selectors of the transformer of level 2, case by case: each takes its group and refuses one change of it (a
//! missing DQ or Q, another reader, a type that differs, a type its flags refuse, scales a fused operator cannot take).

use super::groups::{Group, In, Out, P, group, group21};
use crate::model::{AttrValue, Attribute};
use crate::optimize::qdq::{
    BinaryNodeGroupSelector, ConvNodeGroupSelector, DropDqNodeGroupSelector,
    DropQdqNodeGroupSelector, GemmNodeGroupSelector, MatMulNodeGroupSelector,
    SplitNodeGroupSelector, UnaryNodeGroupSelector, VariadicNodeGroupSelector,
    WhereNodeGroupSelector, is_clip_made_redundant_by_q,
};
use crate::tensor::DataType::{Bool, F32, I8, I32, I64, U8, U16};

#[track_caller]
fn managed(g: &Group, dq: usize, q: usize) {
    let found = g.managed().expect("the manager takes the group");
    assert_eq!((found.dq_nodes.len(), found.q_nodes.len()), (dq, q));
}

#[track_caller]
fn refused(g: &Group) {
    assert_eq!(g.managed(), None);
}

fn text(name: &'static str, value: &str) -> (&'static str, AttrValue) {
    (name, AttrValue::String(value.as_bytes().to_vec()))
}

#[test]
fn drop_qdq_takes_equal_parameters_and_values_kept_as_they_are() {
    let x = In::Dq(U8, &[2, 3]);
    let tr = |x, out| group21("Transpose", &[x], &[out]);
    managed(&tr(x, Out::Q(U8)), 1, 1);
    refused(&tr(x, Out::ReluQ(U8)));
    refused(&tr(x, Out::Q(I8)));
    refused(&tr(x, Out::QScaled(U8, 0.25)));
    let no_16bit = DropQdqNodeGroupSelector { allow_16bit: false, allow_nonpositive_scale: true };
    assert!(tr(x, Out::Q(U8)).takes(&no_16bit));
    assert!(!tr(In::Dq(U16, &[2, 3]), Out::Q(U16)).takes(&no_16bit));
    let positive = DropQdqNodeGroupSelector { allow_16bit: true, allow_nonpositive_scale: false };
    assert!(tr(x, Out::Q(U8)).takes(&positive));

    // A Resize: the executor takes none (it is out of the port), so the Transpose of a group becomes one by hand.
    let resize = |attrs: &[(&'static str, AttrValue)]| {
        let mut g = tr(x, Out::Q(U8));
        let node = g.e.node_mut(g.node).expect("the Transpose");
        node.op_type = "Resize".to_string();
        node.attributes = attrs
            .iter()
            .map(|(name, value)| Attribute { name: (*name).to_string(), value: value.clone() })
            .collect();
        g
    };
    managed(&resize(&[]), 1, 1);
    managed(&resize(&[text("mode", "nearest")]), 1, 1);
    refused(&resize(&[text("mode", "linear")]));
    refused(&resize(&[text("coordinate_transformation_mode", "tf_crop_and_resize")]));
}

#[test]
fn drop_dq_takes_one_dq_alone() {
    let arg = |x| group21("ArgMax", &[x], &[Out::Graph]);
    managed(&arg(In::Dq(U8, &[4])), 1, 0);
    refused(&arg(In::Float(&[4])));
    let no_16bit = DropDqNodeGroupSelector { allow_16bit: false };
    assert!(arg(In::Dq(U8, &[4])).takes(&no_16bit));
    assert!(!arg(In::Dq(U16, &[4])).takes(&no_16bit));
}

#[test]
fn unary_and_binary_take_one_type() {
    let x = In::Dq(U8, &[4]);
    managed(&group21("Sigmoid", &[x], &[Out::Q(U8)]), 1, 1);
    refused(&group21("Sigmoid", &[x], &[Out::Q(I8)]));
    // A Q that does not read the node alone, or a node that writes a graph output too.
    refused(&group21("Sigmoid", &[x], &[Out::QAndRelu(U8)]));
    refused(&group21("Sigmoid", &[x], &[Out::QAndGraph(U8)]));
    let unary = UnaryNodeGroupSelector { allow_16bit: false };
    assert!(group21("Sigmoid", &[x], &[Out::Q(U8)]).takes(&unary));
    assert!(!group21("Sigmoid", &[In::Dq(U16, &[4])], &[Out::Q(U16)]).takes(&unary));

    let add = |a, b, out| group21("Add", &[a, b], &[out]);
    managed(&add(x, x, Out::Q(U8)), 2, 1);
    refused(&add(x, In::Dq(I8, &[4]), Out::Q(U8)));
    refused(&add(x, x, Out::Q(I8)));
    let binary = BinaryNodeGroupSelector { allow_16bit: false };
    assert!(add(x, x, Out::Q(U8)).takes(&binary));
    let wide = In::Dq(U16, &[4]);
    assert!(!add(wide, wide, Out::Q(U16)).takes(&binary));
    assert!(add(wide, wide, Out::Q(U16)).takes(&BinaryNodeGroupSelector::default()));
}

#[test]
fn variadic_takes_one_type_everywhere() {
    let axis = [("axis", AttrValue::Int(0))];
    let concat = |a, b, out| group(21, "Concat", &[a, b], &[out], &axis);
    let x = In::Dq(U8, &[2]);
    managed(&concat(x, x, Out::Q(U8)), 2, 1);
    refused(&concat(x, In::Dq(I8, &[2]), Out::Q(U8)));
    refused(&concat(x, x, Out::Q(I8)));
    refused(&concat(x, In::Float(&[2]), Out::Q(U8)));
    let variadic = VariadicNodeGroupSelector { allow_16bit: false };
    assert!(concat(x, x, Out::Q(U8)).takes(&variadic));
    let wide = In::Dq(U16, &[2]);
    assert!(!concat(wide, wide, Out::Q(U16)).takes(&variadic));
    assert!(concat(wide, wide, Out::Q(U16)).takes(&VariadicNodeGroupSelector::default()));
}

#[test]
fn split_takes_a_q_per_output() {
    let attrs = [("axis", AttrValue::Int(0)), ("num_outputs", AttrValue::Int(2))];
    let split = |a, b| group(21, "Split", &[In::Dq(U8, &[4])], &[a, b], &attrs);
    managed(&split(Out::Q(U8), Out::Q(U8)), 1, 2);
    refused(&split(Out::Q(U8), Out::Graph));
    refused(&split(Out::Q(U8), Out::Q(I8)));
    let equal = SplitNodeGroupSelector { req_equal_quant_params: true };
    assert!(split(Out::Q(U8), Out::Q(U8)).takes(&equal));
    assert!(!split(Out::Q(U8), Out::QScaled(U8, 0.25)).takes(&equal));
    assert!(split(Out::Q(U8), Out::QScaled(U8, 0.25)).takes(&SplitNodeGroupSelector::default()));
    // A Split of one output read by a Relu the Q makes redundant.
    let one = In::Const(I64, &[1], &[4.0]);
    let relu = group(
        21,
        "Split",
        &[In::Dq(U8, &[4]), one],
        &[Out::ReluQ(U8)],
        &[("axis", AttrValue::Int(0))],
    );
    refused(&relu);
}

#[test]
fn matmul_takes_two_dqs_and_a_q_of_the_input_type() {
    let mm = |a: In<'static>, b: In<'static>, out| group21("MatMul", &[a, b], &[out]);
    let (a, b) = (In::Dq(U8, &[2, 3]), In::Dq(U8, &[3, 2]));
    managed(&mm(a, b, Out::Q(U8)), 2, 1);
    refused(&mm(a, b, Out::Graph));
    refused(&mm(a, b, Out::Q(I8)));
    refused(&mm(a, b, Out::QAndRelu(U8)));
    refused(&mm(a, In::Float(&[3, 2]), Out::Q(U8)));
    let (a8, b8) = (In::Dq(I8, &[2, 3]), In::Dq(I8, &[3, 2]));
    managed(&mm(a8, b8, Out::Q(I8)), 2, 1);
    refused(&mm(a8, b, Out::Q(I8)));
    let no_int8 =
        MatMulNodeGroupSelector { int8_allowed: false, ..MatMulNodeGroupSelector::default() };
    assert!(!mm(a8, b8, Out::Q(I8)).takes(&no_int8));
    let no_16bit =
        MatMulNodeGroupSelector { allow_16bit: false, ..MatMulNodeGroupSelector::default() };
    let (a16, b16) = (In::Dq(U16, &[2, 3]), In::Dq(U16, &[3, 2]));
    assert!(!mm(a16, b16, Out::Q(U16)).takes(&no_16bit));
    assert!(!mm(a, b16, Out::Q(U8)).takes(&no_16bit));
    assert!(mm(a, b, Out::Q(U8)).takes(&no_16bit));
    let to_float = MatMulNodeGroupSelector {
        matmulintegertofloat_allowed: true,
        ..MatMulNodeGroupSelector::default()
    };
    assert!(mm(a, b, Out::Graph).takes(&to_float));
}

#[test]
fn where_takes_two_dqs_of_the_values() {
    let cond = In::Const(Bool, &[2], &[1.0, 0.0]);
    let w = |a, b, out| group21("Where", &[cond, a, b], &[out]);
    let x = In::Dq(U8, &[2]);
    managed(&w(x, x, Out::Q(U8)), 2, 1);
    refused(&w(x, x, Out::Graph));
    refused(&w(x, In::Dq(I8, &[2]), Out::Q(U8)));
    refused(&w(x, x, Out::Q(I8)));
    let no_16bit = WhereNodeGroupSelector { allow_16bit: false };
    assert!(w(x, x, Out::Q(U8)).takes(&no_16bit));
    let wide = In::Dq(U16, &[2]);
    assert!(!w(wide, wide, Out::Q(U16)).takes(&no_16bit));
}

/// A DQ of a graph input of `dtype` and `dims` with a constant scale of `scales` (per channel of `axis` when more than
/// one) and a zero point of zeros, or none.
fn dq_scales<'a>(
    dtype: crate::tensor::DataType,
    dims: &'a [usize],
    scales: &'a [f64],
    zp: P<'a>,
) -> In<'a> {
    let scale_dims: &'static [usize] = match scales.len() {
        1 => &[],
        2 => &[2],
        _ => &[3],
    };
    let scale = P::Const(scale_dims, scales);
    let axis = (scales.len() > 1).then_some(0);
    In::DqWith(dtype, dims, scale, zp, axis)
}

const ZEROS2: &[f64] = &[0.0, 0.0];

/// A Conv of an input of scale `x`, a weight of scales `w` and a bias of scales `b` and zero point `b_zp`, then a Q.
fn conv(x: In<'_>, w: &[f64], b: &[f64], b_zp: P<'_>) -> Group {
    let w_zp = if w.len() == 1 { P::Const(&[], &[0.0]) } else { P::Const(&[2], ZEROS2) };
    let weight = dq_scales(U8, &[2, 1, 1, 1], w, w_zp);
    let bias = dq_scales(I32, &[2], b, b_zp);
    group21("Conv", &[x, weight, bias], &[Out::Q(U8)])
}

fn x_of(scale: &[f64]) -> In<'_> {
    In::DqWith(U8, &[1, 1, 3, 3], P::Const(&[], scale), P::Const(&[], &[0.0]), None)
}

#[test]
fn conv_takes_a_bias_of_the_scale_of_input_times_weight() {
    let zp = P::Const(&[], &[0.0]);
    let x = x_of(&[0.5]);
    managed(&conv(x, &[0.25], &[0.125], zp), 3, 1);
    refused(&conv(x, &[0.25], &[0.2], zp));
    // Per channel scales of the weight, the bias or both.
    let zp2 = P::Const(&[2], ZEROS2);
    managed(&conv(x, &[0.25, 0.5], &[0.125, 0.25], zp2), 3, 1);
    managed(&conv(x, &[0.25], &[0.125, 0.125], zp2), 3, 1);
    managed(&conv(x, &[0.25, 0.25], &[0.125], zp), 3, 1);
    refused(&conv(x, &[0.25, 0.5], &[0.125], zp));
    refused(&conv(x, &[0.25, 0.5], &[0.125, 0.125, 0.125], P::Const(&[3], &[0.0, 0.0, 0.0])));
    // Scales that are not finite.
    refused(&conv(x_of(&[f64::INFINITY]), &[0.25], &[0.125], zp));
    refused(&conv(x, &[f64::INFINITY], &[0.125], zp));
    refused(&conv(x, &[0.25], &[f64::INFINITY], zp));
    // The zero point of the bias: none, not constant, not zero.
    managed(&conv(x, &[0.25], &[0.125], P::Absent), 3, 1);
    refused(&conv(x, &[0.25], &[0.125], P::Input(&[])));
    refused(&conv(x, &[0.25], &[0.125], P::Const(&[], &[1.0])));
    refused(&conv(x, &[0.25], &[0.125], P::Const(&[0], &[])));
    // Scales of no value.
    refused(&conv(x_of(&[]), &[0.25], &[0.125], zp));
    refused(&conv(x, &[], &[0.125], zp));
    refused(&conv(x, &[0.25], &[], zp));
    // A scale of the input that is no constant, or not one value.
    let x_input = In::DqWith(U8, &[1, 1, 3, 3], P::Input(&[]), P::Const(&[], &[0.0]), None);
    refused(&conv(x_input, &[0.25], &[0.125], zp));
    let x_wide =
        In::DqWith(U8, &[1, 2, 3, 3], P::Const(&[2], &[0.5, 0.5]), P::Const(&[2], ZEROS2), Some(1));
    let weight = dq_scales(U8, &[2, 2, 1, 1], &[0.25], P::Const(&[], &[0.0]));
    let bias = dq_scales(I32, &[2], &[0.125], zp);
    refused(&group21("Conv", &[x_wide, weight, bias], &[Out::Q(U8)]));
}

/// A node of two DQ inputs that loses its second input: no selector reads a second DQ that is not there.
#[test]
fn a_node_of_fewer_inputs_than_its_operator_is_no_group() {
    for (op, b) in [("Add", In::Dq(U8, &[4])), ("Equal", In::Dq(U8, &[4]))] {
        let out = if op == "Equal" { Out::Graph } else { Out::Q(U8) };
        let mut g = group21(op, &[In::Dq(U8, &[4]), b], &[out]);
        g.e.node_mut(g.node).expect("the node").inputs.pop();
        refused(&g);
    }
    let conv = [In::Dq(U8, &[1, 1, 3, 3]), In::Dq(U8, &[2, 1, 1, 1])];
    let gemm = [In::Dq(U8, &[2, 3]), In::Dq(U8, &[3, 4])];
    for (op, ins) in [("Conv", conv), ("Gemm", gemm)] {
        let mut g = group21(op, &ins, &[Out::Q(U8)]);
        g.e.node_mut(g.node).expect("the node").inputs.pop();
        refused(&g);
    }
}

#[test]
fn conv_types_and_flags() {
    let conv2 =
        |x, w, out| group21("Conv", &[In::Dq(x, &[1, 1, 3, 3]), In::Dq(w, &[2, 1, 1, 1])], &[out]);
    managed(&conv2(U8, U8, Out::Q(U8)), 2, 1);
    refused(&conv2(U8, U8, Out::Q(I8)));
    refused(&conv2(U8, U8, Out::Graph));
    managed(&conv2(I8, I8, Out::Q(I8)), 2, 1);
    refused(&conv2(I8, U8, Out::Q(I8)));
    let no_int8 = ConvNodeGroupSelector { int8_allowed: false, allow_16bit: true };
    assert!(!conv2(I8, I8, Out::Q(I8)).takes(&no_int8));
    let no_16bit = ConvNodeGroupSelector { int8_allowed: true, allow_16bit: false };
    assert!(conv2(U8, U8, Out::Q(U8)).takes(&no_16bit));
    assert!(!conv2(U16, U16, Out::Q(U16)).takes(&no_16bit));
    assert!(!conv2(U8, U16, Out::Q(U8)).takes(&no_16bit));
    // A bias of a type that is not i32.
    let bias = In::Dq(U8, &[2]);
    let g = group21(
        "Conv",
        &[In::Dq(U8, &[1, 1, 3, 3]), In::Dq(U8, &[2, 1, 1, 1]), bias],
        &[Out::Q(U8)],
    );
    refused(&g);
}

/// A Gemm of A and B (of shape [3, 4], or [4, 3] when transposed) between DQ nodes, and a reader of its output.
fn gemm_with(
    a: In<'_>,
    b: In<'_>,
    extra: &[In<'_>],
    out: Out<'_>,
    attrs: &[(&str, AttrValue)],
) -> Group {
    let mut ins = vec![a, b];
    ins.extend_from_slice(extra);
    group(21, "Gemm", &ins, &[out], attrs)
}

fn gemm(a: In<'_>, b: In<'_>, extra: &[In<'_>], out: Out<'_>) -> Group {
    gemm_with(a, b, extra, out, &[])
}

const A: In<'static> = In::Dq(U8, &[2, 3]);
const B: In<'static> = In::Dq(U8, &[3, 4]);

fn b_with<'a>(scale: P<'a>, zp: P<'a>) -> In<'a> {
    In::DqWith(U8, &[3, 4], scale, zp, Some(1))
}

#[test]
fn gemm_takes_scalar_or_per_column_parameters() {
    managed(&gemm(A, B, &[], Out::Q(U8)), 2, 1);
    managed(&gemm(A, B, &[], Out::Graph), 2, 0);
    refused(&gemm(A, B, &[], Out::Q(I8)));
    refused(&gemm(In::Dq(I8, &[2, 3]), B, &[], Out::Q(I8)));
    let no_16bit = GemmNodeGroupSelector { allow_16bit: false };
    assert!(gemm(A, B, &[], Out::Q(U8)).takes(&no_16bit));
    assert!(!gemm(In::Dq(U16, &[2, 3]), In::Dq(U16, &[3, 4]), &[], Out::Q(U16)).takes(&no_16bit));
    assert!(!gemm(A, In::Dq(U16, &[3, 4]), &[], Out::Q(U8)).takes(&no_16bit));
    // Zero points of A and B are needed.
    let half = P::Const(&[], &[0.5]);
    let a_no_zp = In::DqWith(U8, &[2, 3], half, P::Absent, None);
    refused(&gemm(a_no_zp, B, &[], Out::Q(U8)));
    refused(&gemm(A, b_with(half, P::Absent), &[], Out::Q(U8)));
    // A of per-column parameters.
    let a_per_column =
        In::DqWith(U8, &[2, 3], P::Const(&[3], &[0.5; 3]), P::Const(&[3], &[0.0; 3]), Some(1));
    refused(&gemm(a_per_column, B, &[], Out::Q(U8)));
    // B per column: four values (or three when transposed), with a zero point of its shape.
    let four = P::Const(&[4], &[0.5; 4]);
    let zeros4 = P::Const(&[4], &[0.0; 4]);
    managed(&gemm(A, b_with(four, zeros4), &[], Out::Q(U8)), 2, 1);
    refused(&gemm(A, b_with(four, P::Const(&[], &[0.0])), &[], Out::Q(U8)));
    refused(&gemm(A, b_with(P::Const(&[1], &[0.5]), P::Const(&[], &[0.0])), &[], Out::Q(U8)));
    let three = P::Const(&[3], &[0.5; 3]);
    let zeros3 = P::Const(&[3], &[0.0; 3]);
    refused(&gemm(A, b_with(three, zeros3), &[], Out::Q(U8)));
    let b_t = In::DqWith(U8, &[4, 3], P::Const(&[4], &[0.5; 4]), zeros4, Some(0));
    let trans_b = [("transB", AttrValue::Int(1))];
    managed(&gemm_with(A, b_t, &[], Out::Q(U8), &trans_b), 2, 1);
}

#[test]
fn gemm_takes_a_q_of_scalar_parameters_and_an_i32_bias_of_unit_factors() {
    let half = P::Const(&[], &[0.5]);
    let zero = P::Const(&[], &[0.0]);
    managed(&gemm(A, B, &[], Out::QWith(U8, half, P::Absent)), 2, 1);
    refused(&gemm(A, B, &[], Out::QWith(U8, P::Const(&[4], &[0.5; 4]), P::Const(&[4], &[0.0; 4]))));
    refused(&gemm(A, B, &[], Out::QWith(U8, half, P::Const(&[4], &[0.0; 4]))));
    managed(&gemm(A, B, &[], Out::QWith(U8, half, zero)), 2, 1);

    let bias = In::Dq(I32, &[4]);
    managed(&gemm(A, B, &[bias], Out::Q(U8)), 3, 1);
    refused(&gemm(A, B, &[In::Dq(U8, &[4])], Out::Q(U8)));
    refused(&gemm_with(A, B, &[bias], Out::Q(U8), &[("alpha", AttrValue::Float(2.0))]));
    refused(&gemm_with(A, B, &[bias], Out::Q(U8), &[("beta", AttrValue::Float(2.0))]));
}

#[test]
fn a_clip_is_redundant_only_with_constant_parameters_and_bounds() {
    // A Clip of bounds that are graph inputs.
    let mut t = super::QdqBuilder::new(21, false);
    let x = super::groups::dq_of_input(&mut t, U8, &[4]);
    let (lo, hi) = (t.input(F32, &[]), t.input(F32, &[]));
    let clip = t.intermediate();
    let clip_node = t.node("Clip", &[&x, &lo, &hi], &[&clip]);
    let y = t.output();
    let q = t.q(&clip, 0.5, Some((U8, 0.0)), &y);
    let (g, w) = t.build();
    let e = crate::optimize::graph_edit::Editor::new(g);
    assert!(!is_clip_made_redundant_by_q(&e, &w, clip_node, q));
    // A node index out of the graph.
    assert!(!is_clip_made_redundant_by_q(&e, &w, e.node_count() + 7, q));
    // A node that is neither a Clip nor a Relu.
    assert!(!is_clip_made_redundant_by_q(&e, &w, q - 1, q));
}

#[test]
fn a_relu_is_redundant_only_after_a_q_of_scalar_constant_parameters() {
    let half = P::Const(&[], &[0.5]);
    let int8 = Some(3);
    for (scale, zp, output_dtype, redundant) in [
        (half, P::Const(&[], &[0.0]), None, true),
        (half, P::Absent, None, true),
        (half, P::Empty, None, true),
        (half, P::Absent, int8, false),
        (half, P::Const(&[], &[3.0]), None, false),
        (half, P::Const(&[1], &[0.0]), None, false),
        (P::Const(&[1], &[0.5]), P::Const(&[], &[0.0]), None, false),
        (P::Input(&[]), P::Const(&[], &[0.0]), None, false),
    ] {
        let mut t = super::QdqBuilder::new(21, false);
        let x = t.input(F32, &[4]);
        let relu = t.intermediate();
        let relu_node = t.node("Relu", &[&x], &[&relu]);
        let y = t.output();
        let scale_name = match scale {
            P::Const(dims, v) => t.initializer(F32, dims, v),
            _ => t.input(F32, &[]),
        };
        let mut inputs = vec![relu.clone(), scale_name];
        match zp {
            P::Const(dims, v) => inputs.push(t.initializer(U8, dims, v)),
            P::Empty => inputs.push(String::new()),
            _ => {}
        }
        let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
        let q = t.node("QuantizeLinear", &refs, &[&y]);
        if let Some(code) = output_dtype {
            t.attribute(q, "output_dtype", AttrValue::Int(code));
        }
        let (g, w) = t.build();
        let e = crate::optimize::graph_edit::Editor::new(g);
        assert_eq!(
            is_clip_made_redundant_by_q(&e, &w, relu_node, q),
            redundant,
            "{scale:?} {zp:?}"
        );
    }
}
