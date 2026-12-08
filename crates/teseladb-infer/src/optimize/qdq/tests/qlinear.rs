// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `QDQSelectorActionTransformer` that replace a Conv, a MatMul or a Gemm by its operator of
//! quantized values: `Conv_*`, `MatMul_*`, `Gemm_*` and `Gemm_NoQGemmFusionWithHighRankScaleZp`.
//!
//! The original checks the graph with the value of its build for `QDQIsInt8Allowed` (true on ARM, false elsewhere);
//! each case runs here with both values. Its test cases listed twice run once.

use super::{CONTRIB, QdqBuilder, count, count_in, dq_count, q_count, with_selector_actions};
use crate::model::AttrValue;
use crate::model::Graph;
use crate::optimize::node_unit::DQ_OP_NAME;
use crate::tensor::DataType;

const U8: DataType = DataType::U8;
const I8: DataType = DataType::I8;
const I32: DataType = DataType::I32;
const F32: DataType = DataType::F32;
const OPSETS: [i64; 3] = [12, 18, 19];

/// The lowest and highest value of a type of the tests.
fn limits(dtype: DataType) -> (i64, i64) {
    match dtype {
        DataType::I8 => (i64::from(i8::MIN), i64::from(i8::MAX)),
        DataType::U8 => (0, i64::from(u8::MAX)),
        DataType::I32 => (i64::from(i32::MIN), i64::from(i32::MAX)),
        _ => (0, 0),
    }
}

/// `(a + b) / 2 + 1` as the original's tests compute zero points, of integers truncated toward zero.
fn mid(a: i64, b: i64) -> f64 {
    ((a + b) / 2 + 1) as f64
}

/// The zero point the original's tests give a type: `(max + min) / 2 + 1`.
fn zp(dtype: DataType) -> (DataType, f64) {
    let (min, max) = limits(dtype);
    (dtype, mid(max, min))
}

/// How many inputs the node of an operator has.
fn input_count(g: &Graph, op: &str) -> usize {
    g.nodes.iter().find(|n| n.op_type == op).map_or(0, |n| n.inputs.len())
}

/// `n` values from `lo` to `hi`, in place of the original's random values of that range.
fn sweep(n: usize, lo: f64, hi: f64) -> Vec<f64> {
    let last = (n.max(2) - 1) as f64;
    (0..n).map(|i| lo + (hi - lo) * i as f64 / last).collect()
}

/// The original's `BuildQDQConvTestCase`.
fn conv_case(
    opset: i64,
    contrib: bool,
    shapes: (&[usize], &[usize]),
    types: [DataType; 4],
) -> QdqBuilder {
    let [input_t, weight_t, bias_t, output_t] = types;
    let (input_shape, weights_shape) = shapes;
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(F32, input_shape);
    let output = t.output();
    let (mut w_min, mut w_max) = limits(weight_t);
    if weight_t == I8 {
        w_min /= 2;
        w_max /= 2;
    }
    let dq_w = t.intermediate();
    let n: usize = weights_shape.iter().product();
    let weight = t.initializer(weight_t, weights_shape, &sweep(n, w_min as f64, w_max as f64));
    t.dq(&weight, 0.03, Some((weight_t, mid(w_min, w_max))), &dq_w);
    let dq_bias = t.intermediate();
    let bias = t.initializer(bias_t, &weights_shape[..1], &sweep(weights_shape[0], 0.0, 127.0));
    t.dq(&bias, 0.0012, Some((bias_t, 0.0)), &dq_bias);
    let conv_output = t.intermediate();
    let dq = t.qdq_pair(&input, 0.04, zp(input_t));
    t.node("Conv", &[&dq, &dq_w, &dq_bias], &[&conv_output]);
    let q = t.intermediate();
    t.q(&conv_output, 0.039, Some(zp(output_t)), &q);
    t.dq(&q, 0.039, Some(zp(output_t)), &output);
    t
}

/// The original's `QDQTransformerConvTests` of input, weight, bias and output types.
fn conv_tests(types: [DataType; 4]) {
    let [input_t, weight_t, bias_t, output_t] = types;
    let cases: [(&[usize], &[usize], bool); 4] = [
        (&[1, 12, 37], &[32, 12, 5], false),
        (&[1, 23, 13, 13], &[30, 23, 3, 3], false),
        (&[1, 22, 11, 13, 15], &[30, 22, 5, 3, 3], false),
        (&[1, 22, 11, 13, 15], &[30, 22, 5, 3, 3], true),
    ];
    for int8 in [false, true] {
        for (input_shape, weights_shape, contrib) in cases {
            for opset in OPSETS {
                let t = conv_case(opset, contrib, (input_shape, weights_shape), types);
                let g = with_selector_actions(t, int8);
                let fused = input_t == output_t
                    && bias_t == I32
                    && (input_t == U8 || (int8 && weight_t == I8));
                let at = format!("{types:?} {input_shape:?} opset {opset} int8 {int8}");
                if fused {
                    assert_eq!(count(&g, "QLinearConv"), 1, "{at}");
                    // x, its scale and zero point, w, its scale and zero point, those of y, and the bias.
                    assert_eq!(input_count(&g, "QLinearConv"), 9, "{at}");
                    assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 1), "{at}");
                } else {
                    assert_eq!((count(&g, "Conv"), count(&g, "QLinearConv")), (1, 0), "{at}");
                    assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (2, 4), "{at}");
                }
            }
        }
    }
}

#[test]
fn conv_u8x8u8() {
    conv_tests([U8, U8, I32, U8]);
    conv_tests([U8, I8, I32, U8]);
}

#[test]
fn conv_u8x8u8_bias_not_i32() {
    conv_tests([U8, U8, I8, U8]);
    conv_tests([U8, I8, U8, U8]);
}

#[test]
fn conv_u8x8s8() {
    conv_tests([U8, U8, I32, I8]);
    conv_tests([U8, I8, I32, I8]);
}

#[test]
fn conv_s8x8u8() {
    conv_tests([I8, U8, I32, U8]);
    conv_tests([I8, I8, I32, U8]);
}

#[test]
fn conv_s8x8s8() {
    conv_tests([I8, U8, I32, I8]);
    conv_tests([I8, I8, I32, I8]);
}

/// The Q and DQ of input A of the original's MatMul and Gemm cases: the DQ takes the zero point
/// `(max of B + min of A) / 2 + 1`, as the original writes it.
fn qdq_a(t: &mut QdqBuilder, input: &str, a: DataType, b: DataType) -> String {
    let (q1, dq1) = (t.intermediate(), t.intermediate());
    t.q(input, 0.039, Some(zp(a)), &q1);
    t.dq(&q1, 0.039, Some((a, mid(limits(b).1, limits(a).0))), &dq1);
    dq1
}

fn qdq_b(t: &mut QdqBuilder, input: &str, b: DataType) -> String {
    let (q2, dq2) = (t.intermediate(), t.intermediate());
    t.q(input, 0.04, Some(zp(b)), &q2);
    t.dq(&q2, 0.04, Some(zp(b)), &dq2);
    dq2
}

/// The original's `QDQTransformerMatMulTests` of types A, B and output.
fn matmul_tests(types: [DataType; 3], has_output_q: bool) {
    let [a, b, out] = types;
    let cases: [(&[usize], &[usize], bool); 4] = [
        (&[1, 2, 2], &[1, 2, 4], false),
        (&[1, 23, 13, 13], &[13, 13], false),
        (&[1, 22, 11, 13, 15], &[1, 22, 11, 15, 15], false),
        (&[1, 2, 2], &[1, 2, 4], true),
    ];
    for int8 in [false, true] {
        for (shape1, shape2, contrib) in cases {
            for opset in OPSETS {
                let mut t = QdqBuilder::new(opset, contrib);
                let input1 = t.input(F32, shape1);
                let input2 = t.input(F32, shape2);
                let output = t.output();
                let dq1 = qdq_a(&mut t, &input1, a, b);
                let dq2 = qdq_b(&mut t, &input2, b);
                if has_output_q {
                    let (matmul, q3) = (t.intermediate(), t.intermediate());
                    t.node("MatMul", &[&dq1, &dq2], &[&matmul]);
                    t.q(&matmul, 0.039, Some(zp(out)), &q3);
                    t.dq(&q3, 0.039, Some(zp(out)), &output);
                } else {
                    t.node("MatMul", &[&dq1, &dq2], &[&output]);
                }
                let g = with_selector_actions(t, int8);
                let at = format!("{types:?} {has_output_q} {shape1:?} opset {opset} int8 {int8}");
                let qdq = (q_count(&g, contrib), dq_count(&g, contrib));
                let to_float = count_in(&g, CONTRIB, "MatMulIntegerToFloat");
                if has_output_q {
                    if a == out && (a == U8 || (int8 && b == I8)) {
                        assert_eq!(
                            (count(&g, "QLinearMatMul"), count(&g, "MatMul")),
                            (1, 0),
                            "{at}"
                        );
                        assert_eq!(qdq, (2, 1), "{at}");
                    } else {
                        assert_eq!(
                            (count(&g, "QLinearMatMul"), count(&g, "MatMul")),
                            (0, 1),
                            "{at}"
                        );
                        assert_eq!(qdq, (3, 3), "{at}");
                    }
                } else if a == U8 || (int8 && b == I8) {
                    assert_eq!((to_float, count(&g, "MatMul")), (1, 0), "{at}");
                    assert_eq!(input_count(&g, "MatMulIntegerToFloat"), 6, "{at}");
                    assert_eq!(qdq, (2, 0), "{at}");
                } else {
                    assert_eq!((to_float, count(&g, "MatMul")), (0, 1), "{at}");
                    assert_eq!(qdq, (2, 2), "{at}");
                }
            }
        }
    }
}

macro_rules! matmul_test {
    ($name:ident, $a:expr, $b:expr, $out:expr) => {
        #[test]
        fn $name() {
            matmul_tests([$a, $b, $out], false);
            matmul_tests([$a, $b, $out], true);
        }
    };
}

matmul_test!(matmul_u8u8u8, U8, U8, U8);
matmul_test!(matmul_u8s8s8, U8, I8, I8);
matmul_test!(matmul_u8u8s8, U8, U8, I8);
matmul_test!(matmul_u8s8u8, U8, I8, U8);
matmul_test!(matmul_s8s8s8, I8, I8, I8);
matmul_test!(matmul_s8u8u8, I8, U8, U8);
matmul_test!(matmul_s8u8s8, I8, U8, I8);
matmul_test!(matmul_s8s8u8, I8, I8, U8);

/// The options of one Gemm case of the original's `QDQTransformerGemmTests`.
#[derive(Clone, Copy)]
struct GemmCase {
    has_output_q: bool,
    has_bias: bool,
    beta_not_one: bool,
    alpha_not_one: bool,
}

/// The original's Gemm case of types A, B, output and bias at `opset`.
fn gemm_graph(
    types: [DataType; 4],
    c: GemmCase,
    shapes: (&[usize], &[usize], bool),
    opset: i64,
) -> Graph {
    let [a, b, out, bias_t] = types;
    let (shape1, shape2, contrib) = shapes;
    let mut t = QdqBuilder::new(opset, contrib);
    let input1 = t.input(F32, shape1);
    let input2 = t.input(F32, shape2);
    let output = t.output();
    let mut inputs = vec![qdq_a(&mut t, &input1, a, b), qdq_b(&mut t, &input2, b)];
    if c.has_bias {
        let dq_bias = t.intermediate();
        let bias = t.initializer(bias_t, &shape2[1..2], &sweep(shape2[1], 0.0, 127.0));
        t.dq(&bias, 0.00156, Some((bias_t, 0.0)), &dq_bias);
        inputs.push(dq_bias);
    }
    let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
    let gemm = if c.has_output_q {
        let (gemm_out, q3) = (t.intermediate(), t.intermediate());
        let gemm = t.node("Gemm", &refs, &[&gemm_out]);
        t.q(&gemm_out, 0.039, Some(zp(out)), &q3);
        t.dq(&q3, 0.039, Some(zp(out)), &output);
        gemm
    } else {
        t.node("Gemm", &refs, &[&output])
    };
    if c.beta_not_one {
        t.attribute(gemm, "beta", AttrValue::Float(2.0));
    }
    if c.alpha_not_one {
        t.attribute(gemm, "alpha", AttrValue::Float(2.0));
    }
    // The selector of Gemm does not look at `QDQIsInt8Allowed`, and the original's checks do not either.
    with_selector_actions(t, false)
}

fn gemm_tests(types: [DataType; 4], c: GemmCase, opsets: &[i64]) {
    let [a, b, out, bias_t] = types;
    let mut cases: Vec<(&[usize], &[usize], bool)> = vec![(&[2, 2], &[2, 4], false)];
    if !c.alpha_not_one {
        cases.push((&[13, 15], &[15, 15], false));
        cases.push((&[2, 2], &[2, 4], true));
    }
    for (shape1, shape2, contrib) in cases {
        for &opset in opsets {
            let g = gemm_graph(types, c, (shape1, shape2, contrib), opset);
            let at = format!("{types:?} {shape1:?} opset {opset}");
            let qdq = (q_count(&g, contrib), dq_count(&g, contrib));
            let fused = (!c.has_output_q || a == out)
                && (!c.has_bias || (bias_t == I32 && !c.beta_not_one && !c.alpha_not_one))
                && (a == U8 || b == I8);
            if fused {
                assert_eq!((count_in(&g, CONTRIB, "QGemm"), count(&g, "Gemm")), (1, 0), "{at}");
                assert_eq!(qdq, (2, usize::from(c.has_output_q)), "{at}");
                // A, B and their scales and zero points, the bias (empty without one), and those of Y.
                let inputs = 7 + 2 * usize::from(c.has_output_q);
                assert_eq!(input_count(&g, "QGemm"), inputs, "{at}");
            } else {
                let q = 2 + usize::from(c.has_output_q);
                let dq = 2 + usize::from(c.has_bias) + usize::from(c.has_output_q);
                assert_eq!((count_in(&g, CONTRIB, "QGemm"), count(&g, "Gemm")), (0, 1), "{at}");
                assert_eq!(qdq, (q, dq), "{at}");
            }
        }
    }
}

/// The eight cases of the original's `QDQTransformerGemmTests` of four types.
fn gemm_all(types: [DataType; 4]) {
    for beta_not_one in [false, true] {
        for (has_output_q, has_bias) in [(false, false), (false, true), (true, false), (true, true)]
        {
            let c = GemmCase { has_output_q, has_bias, beta_not_one, alpha_not_one: false };
            gemm_tests(types, c, &OPSETS);
        }
    }
}

#[test]
fn gemm_alpha_not_one_u8u8u8() {
    for (has_output_q, has_bias) in [(false, false), (false, true), (true, false), (true, true)] {
        let c = GemmCase { has_output_q, has_bias, beta_not_one: false, alpha_not_one: true };
        gemm_tests([U8, U8, U8, I32], c, &[19]);
    }
}

macro_rules! gemm_test {
    ($name:ident, $a:expr, $b:expr, $out:expr) => {
        #[test]
        fn $name() {
            gemm_all([$a, $b, $out, I32]);
            gemm_all([$a, $b, $out, U8]);
        }
    };
}

gemm_test!(gemm_u8u8u8, U8, U8, U8);
gemm_test!(gemm_u8s8s8, U8, I8, I8);
gemm_test!(gemm_u8u8s8, U8, U8, I8);
gemm_test!(gemm_u8s8u8, U8, I8, U8);
gemm_test!(gemm_s8s8s8, I8, I8, I8);
gemm_test!(gemm_s8u8u8, I8, U8, U8);
gemm_test!(gemm_s8u8s8, I8, U8, I8);
gemm_test!(gemm_s8s8u8, I8, I8, U8);

#[test]
fn gemm_no_qgemm_fusion_with_high_rank_scale_zp() {
    for int8 in [false, true] {
        let g = with_selector_actions(high_rank_gemm(), int8);
        assert_eq!((count_in(&g, CONTRIB, "QGemm"), count(&g, "Gemm")), (0, 1));
    }
}

/// A DQ whose zero point is an input of no name: the QLinear node that replaces the group reads the zero point of
/// zero the action adds in its place.
#[test]
fn a_dq_of_a_zero_point_of_no_name_gets_one_of_zero() {
    let mut t = QdqBuilder::new(21, false);
    let x = t.input(U8, &[4]);
    let scale = t.scalar(F32, 0.5);
    let (dq, sigmoid, y) = (t.intermediate(), t.intermediate(), t.output());
    t.node(DQ_OP_NAME, &[&x, &scale, ""], &[&dq]);
    t.node("Sigmoid", &[&dq], &[&sigmoid]);
    t.q(&sigmoid, 0.5, Some((U8, 0.0)), &y);
    let g = with_selector_actions(t, false);
    let qlinear = g.nodes.iter().find(|n| n.op_type == "QLinearSigmoid").expect("a QLinearSigmoid");
    let zp = qlinear.inputs[2].expect("a zero point of x");
    assert!(g.values[zp as usize].name.starts_with("init_optional_zero_point_uint8"));
}

/// A Gemm whose B is quantized by blocks: a scale and zero point of rank 2, which QGemm does not take.
fn high_rank_gemm() -> QdqBuilder {
    let mut t = QdqBuilder::new(21, false);
    let input_a = t.input(F32, &[2, 4]);
    let output = t.output();
    let (q1, dq1) = (t.intermediate(), t.intermediate());
    t.q(&input_a, 0.039, Some((U8, 128.0)), &q1);
    t.dq(&q1, 0.039, Some((U8, 128.0)), &dq1);
    let weight = t.initializer(U8, &[4, 6], &sweep(24, 0.0, 255.0));
    let scales = t.initializer(F32, &[2, 6], &[f64::from(0.04f32); 12]);
    let zps = t.initializer(U8, &[2, 6], &[128.0; 12]);
    let dq2 = t.intermediate();
    let dq = t.node(DQ_OP_NAME, &[&weight, &scales, &zps], &[&dq2]);
    t.attribute(dq, "axis", AttrValue::Int(0));
    t.attribute(dq, "block_size", AttrValue::Int(2));
    let gemm_output = t.intermediate();
    t.node("Gemm", &[&dq1, &dq2], &[&gemm_output]);
    let q_out = t.intermediate();
    t.q(&gemm_output, 0.039, Some((U8, 128.0)), &q_out);
    t.dq(&q_out, 0.039, Some((U8, 128.0)), &output);
    t
}
