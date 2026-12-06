// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `QDQSelectorActionTransformer` that replace an operator of one input, two inputs or any
//! number of inputs by its QLinear operator of the contrib domain: `AveragePool_*`, `GlobalAveragePool_*`, `Add`,
//! `Mul`, their cases of different types, `LeakyRelu_*`, `Sigmoid_*`, `Softmax_*` and `Concat`.
//!
//! The original's `GlobalAveragePool_*` tests call its AveragePool cases and leave its GlobalAveragePool builder unused;
//! here they run that builder, which is what their name says.

use super::{CONTRIB, QdqBuilder, count, count_in, dq_count, q_count, with_selector_actions};
use crate::model::AttrValue;
use crate::tensor::DataType;

const U8: DataType = DataType::U8;
const I8: DataType = DataType::I8;
const F32: DataType = DataType::F32;
const SHAPES: [&[usize]; 3] = [&[1, 12, 37], &[1, 23, 13, 13], &[1, 22, 11, 13, 15]];

/// `max / 2` of a type, as the original's tests write zero points.
fn half_max(dtype: DataType) -> f64 {
    if dtype == I8 { f64::from(i8::MAX / 2) } else { f64::from(u8::MAX / 2) }
}

/// The original's QDQ, operator and QDQ case of one input: a Q and DQ pair of `.0035` and 7 of the input type, the
/// operator, and a Q of `.0038` and a DQ of `.0039` of the output type, both of zero point `max / 2`.
fn unary_case(
    op: &str,
    shape: &[usize],
    types: (DataType, DataType),
    opset: i64,
    contrib: bool,
) -> QdqBuilder {
    let (input_t, output_t) = types;
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(F32, shape);
    let output = t.output();
    let dq = t.qdq_pair(&input, 0.0035, (input_t, 7.0));
    let op_output = t.intermediate();
    let node = t.node(op, &[&dq], &[&op_output]);
    match op {
        "AveragePool" => {
            let spatial = shape.len() - 2;
            t.attribute(node, "pads", AttrValue::Ints(vec![1; spatial * 2]));
            t.attribute(node, "kernel_shape", AttrValue::Ints(vec![3; spatial]));
        }
        "LeakyRelu" => t.attribute(node, "alpha", AttrValue::Float(0.2)),
        _ => {}
    }
    let q = t.intermediate();
    t.q(&op_output, 0.0038, Some((output_t, half_max(output_t))), &q);
    t.dq(&q, 0.0039, Some((output_t, half_max(output_t))), &output);
    t
}

/// The cases of a unary operator: the three shapes, and the first with the Q and DQ of the contrib domain.
fn unary_tests(op: &str, types: (DataType, DataType), opsets: &[i64]) {
    let cases = SHAPES.iter().map(|s| (*s, false)).chain([(SHAPES[0], true)]);
    for (shape, contrib) in cases {
        for &opset in opsets {
            for int8 in [false, true] {
                let g = with_selector_actions(unary_case(op, shape, types, opset, contrib), int8);
                let at = format!("{op} {types:?} {shape:?} opset {opset} contrib {contrib}");
                let qlinear = format!("QLinear{op}");
                let qdq = (q_count(&g, contrib), dq_count(&g, contrib));
                if types.0 == types.1 {
                    assert_eq!((count_in(&g, CONTRIB, &qlinear), count(&g, op)), (1, 0), "{at}");
                    assert_eq!(qdq, (1, 1), "{at}");
                } else {
                    assert_eq!((count_in(&g, CONTRIB, &qlinear), count(&g, op)), (0, 1), "{at}");
                    assert_eq!(qdq, (2, 2), "{at}");
                }
            }
        }
    }
}

macro_rules! unary_test {
    ($name:ident, $op:literal, $input:expr, $output:expr, $opsets:expr) => {
        #[test]
        fn $name() {
            unary_tests($op, ($input, $output), $opsets);
        }
    };
}

unary_test!(average_pool_s8s8, "AveragePool", I8, I8, &[12, 18]);
unary_test!(average_pool_u8u8, "AveragePool", U8, U8, &[12, 18]);
unary_test!(average_pool_s8u8, "AveragePool", I8, U8, &[12, 18]);
unary_test!(average_pool_u8s8, "AveragePool", U8, I8, &[12, 18]);
unary_test!(global_average_pool_s8s8, "GlobalAveragePool", I8, I8, &[12, 18]);
unary_test!(global_average_pool_u8u8, "GlobalAveragePool", U8, U8, &[12, 18]);
unary_test!(global_average_pool_s8u8, "GlobalAveragePool", I8, U8, &[12, 18]);
unary_test!(global_average_pool_u8s8, "GlobalAveragePool", U8, I8, &[12, 18]);
unary_test!(leaky_relu_s8s8, "LeakyRelu", I8, I8, &[12, 18, 19]);
unary_test!(leaky_relu_u8u8, "LeakyRelu", U8, U8, &[12, 18, 19]);
unary_test!(leaky_relu_s8u8, "LeakyRelu", I8, U8, &[12, 18, 19]);
unary_test!(leaky_relu_u8s8, "LeakyRelu", U8, I8, &[12, 18, 19]);
unary_test!(sigmoid_s8s8, "Sigmoid", I8, I8, &[12, 18, 19]);
unary_test!(sigmoid_u8u8, "Sigmoid", U8, U8, &[12, 18, 19]);
unary_test!(sigmoid_s8u8, "Sigmoid", I8, U8, &[12, 18, 19]);
unary_test!(sigmoid_u8s8, "Sigmoid", U8, I8, &[12, 18, 19]);

/// The original's `BuildBinaryOpTestCase`.
fn binary_case(
    op: &str,
    shape: &[usize],
    types: [DataType; 3],
    opset: i64,
    contrib: bool,
) -> QdqBuilder {
    let [t1, t2, out] = types;
    let mut t = QdqBuilder::new(opset, contrib);
    let input1 = t.input(F32, shape);
    let input2 = t.input(F32, shape);
    let output = t.output();
    let mut dqs = Vec::new();
    for (input, dtype) in [(&input1, t1), (&input2, t2)] {
        let (q, dq) = (t.intermediate(), t.intermediate());
        t.q(input, 0.008, Some((dtype, half_max(dtype))), &q);
        t.dq(&q, 0.0079, Some((dtype, half_max(dtype))), &dq);
        dqs.push(dq);
    }
    let op_output = t.intermediate();
    t.node(op, &[&dqs[0], &dqs[1]], &[&op_output]);
    let q3 = t.intermediate();
    t.q(&op_output, 0.0076, Some((out, half_max(out))), &q3);
    t.dq(&q3, 0.0078, Some((out, half_max(out))), &output);
    t
}

fn binary_tests(op: &str, types: [DataType; 3]) {
    let cases = SHAPES.iter().map(|s| (*s, false)).chain([(SHAPES[0], true)]);
    for (shape, contrib) in cases {
        for opset in [12, 18, 19] {
            for int8 in [false, true] {
                let g = with_selector_actions(binary_case(op, shape, types, opset, contrib), int8);
                let at = format!("{op} {types:?} {shape:?} opset {opset} contrib {contrib}");
                let qlinear = format!("QLinear{op}");
                let qdq = (q_count(&g, contrib), dq_count(&g, contrib));
                if types[0] == types[1] && types[0] == types[2] {
                    assert_eq!((count_in(&g, CONTRIB, &qlinear), count(&g, op)), (1, 0), "{at}");
                    assert_eq!(qdq, (2, 1), "{at}");
                } else {
                    assert_eq!((count_in(&g, CONTRIB, &qlinear), count(&g, op)), (0, 1), "{at}");
                    assert_eq!(qdq, (3, 3), "{at}");
                }
            }
        }
    }
}

const DIFFERENT_TYPES: [[DataType; 3]; 6] =
    [[U8, I8, I8], [U8, U8, I8], [U8, I8, U8], [I8, I8, I8], [I8, U8, I8], [I8, I8, U8]];

#[test]
fn add() {
    binary_tests("Add", [U8, U8, U8]);
    binary_tests("Add", [I8, I8, I8]);
}

#[test]
fn add_have_different_types() {
    for types in DIFFERENT_TYPES {
        binary_tests("Add", types);
    }
}

#[test]
fn mul() {
    binary_tests("Mul", [U8, U8, U8]);
    binary_tests("Mul", [I8, I8, I8]);
}

#[test]
fn mul_have_different_types() {
    for types in DIFFERENT_TYPES {
        binary_tests("Mul", types);
    }
}

/// The original's `QDQTransformerSoftmaxTests` of one type.
fn softmax_tests(dtype: DataType) {
    let max = if dtype == I8 { i64::from(i8::MAX) } else { i64::from(u8::MAX) };
    let cases: [(&[usize], i64, bool); 3] =
        [(&[1, 12, 37], -1, false), (&[1, 12, 37], -1, true), (&[1, 23, 13, 13], -2, false)];
    for (shape, axis, contrib) in cases {
        for opset in [12, 18, 19] {
            let mut t = QdqBuilder::new(opset, contrib);
            let input = t.input(F32, shape);
            let output = t.output();
            let dq = t.qdq_pair(&input, 0.105, (dtype, ((max / 255 * 255) / 2) as f64));
            let softmax_output = t.intermediate();
            let softmax = t.node("Softmax", &[&dq], &[&softmax_output]);
            t.attribute(softmax, "axis", AttrValue::Int(axis));
            let q = t.intermediate();
            let scale = 1.0 / (max + 1) as f32;
            t.q(&softmax_output, scale, Some((dtype, 0.0)), &q);
            t.dq(&q, scale, Some((dtype, 0.0)), &output);
            let g = with_selector_actions(t, false);
            let at = format!("{dtype:?} {shape:?} opset {opset} contrib {contrib}");
            assert_eq!(
                (count_in(&g, CONTRIB, "QLinearSoftmax"), count(&g, "Softmax")),
                (1, 0),
                "{at}"
            );
            assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 1), "{at}");
            // The QLinearSoftmax keeps the opset of the Softmax it replaces.
            let node = g.nodes.iter().find(|n| n.op_type == "QLinearSoftmax").expect("the node");
            let since = if opset >= 13 { 13 } else { 11 };
            assert_eq!(node.attribute("opset").and_then(|a| a.as_int()), Some(since), "{at}");
        }
    }
}

#[test]
fn softmax_s8s8() {
    softmax_tests(I8);
}

#[test]
fn softmax_u8u8() {
    softmax_tests(U8);
}

/// The original's `BuildQDQConcatTestCase`: a QDQ pair of `u8` per input, of `i8` or none on the first one.
fn concat_case(
    shapes: &[&[usize]],
    axis: i64,
    flags: (bool, bool, bool),
    opset: i64,
    contrib: bool,
) -> QdqBuilder {
    let (has_input_float, has_input_int8, has_output_int8) = flags;
    let mut t = QdqBuilder::new(opset, contrib);
    let mut inputs = Vec::new();
    for (i, shape) in shapes.iter().enumerate() {
        let input = t.input(F32, shape);
        inputs.push(if i == 0 && has_input_float {
            input
        } else if i == 0 && has_input_int8 {
            t.qdq_pair(&input, 0.05, (I8, 1.0))
        } else {
            t.qdq_pair(&input, 0.05, (U8, 128.0))
        });
    }
    let concat_output = t.intermediate();
    let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
    let concat = t.node("Concat", &refs, &[&concat_output]);
    t.attribute(concat, "axis", AttrValue::Int(axis));
    let q = t.intermediate();
    let zp = if has_output_int8 { (I8, 1.0) } else { (U8, 128.0) };
    t.q(&concat_output, 0.05, Some(zp), &q);
    let output = t.output();
    t.dq(&q, 0.05, Some(zp), &output);
    t
}

/// The shapes of the inputs, the axis, and whether the first input is float, the first is `i8` and the output is
/// `i8`.
type ConcatCase<'a> = (&'a [&'a [usize]], i64, (bool, bool, bool));

#[test]
fn concat() {
    let two: [&[usize]; 2] = [&[1, 6, 36], &[1, 3, 36]];
    let three: [&[usize]; 3] = [&[1, 6, 36], &[1, 6, 8], &[1, 6, 2]];
    let cases: [ConcatCase<'_>; 5] = [
        (&two, 1, (false, false, false)),
        (&three, 2, (false, false, false)),
        (&three, 2, (true, false, false)),
        (&three, 2, (false, true, false)),
        (&three, 2, (false, false, true)),
    ];
    for (shapes, axis, flags) in cases {
        for contrib in [false, true] {
            for opset in [12, 18, 19] {
                let g =
                    with_selector_actions(concat_case(shapes, axis, flags, opset, contrib), false);
                let at = format!("{shapes:?} {flags:?} opset {opset} contrib {contrib}");
                if flags.0 || flags.1 || flags.2 {
                    assert_eq!(count_in(&g, CONTRIB, "QLinearConcat"), 0, "{at}");
                } else {
                    assert_eq!(count_in(&g, CONTRIB, "QLinearConcat"), 1, "{at}");
                    assert_eq!(
                        (q_count(&g, contrib), dq_count(&g, contrib)),
                        (shapes.len(), 1),
                        "{at}"
                    );
                }
            }
        }
    }
}
