// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of level 2 for a Conv, a pool and a Reshape in a row, each between DQ and Q nodes:
//! `ConvMaxPoolReshape_UInt8`, `ConvMaxPoolReshape_Int8`, `ConvAveragePoolReshape_UInt8`,
//! `ConvAveragePoolReshape_Int8` and `ConvAveragePoolReshape_Int8_Fail`. The cases of `i8` run with both values of
//! the original's `QDQIsInt8Allowed`, which picks the type of their last Q.

use super::{
    CONTRIB, Options, QdqBuilder, count, count_in, dq_count, level2, op_types_in_order, q_count,
};
use crate::model::{AttrValue, Graph};
use crate::optimize::node_unit::Q_OP_NAME;
use crate::tensor::DataType;

const U8: DataType = DataType::U8;
const I8: DataType = DataType::I8;
const F32: DataType = DataType::F32;
const I64: DataType = DataType::I64;

/// The shapes of the input and the weight of the cases, and whether the Q and DQ are of the contrib domain.
type Shapes<'a> = (&'a [usize], &'a [usize]);

/// `n` values from `lo` to `hi`, in place of the original's random values of that range.
fn sweep(n: usize, lo: f64, hi: f64) -> Vec<f64> {
    let last = (n.max(2) - 1) as f64;
    (0..n).map(|i| lo + (hi - lo) * i as f64 / last).collect()
}

/// What the cases take: the type and zero point of the Q and DQ pairs, the weight's type, range and zero point, the
/// scale of the pool and the pool.
#[derive(Clone, Copy)]
struct Case {
    pair: (DataType, f64),
    weight: (DataType, f64, f64, f64),
    pool_scale: f32,
    pool: &'static str,
    /// The type and zero point of the last Q.
    last: (DataType, f64),
    /// Whether the last Q has a DQ after it.
    last_dq: bool,
    /// The input is quantized already, of `i8`, and the Conv reads it through a DQ alone.
    quantized_input: bool,
}

/// The graph of a case at `opset` after level 2.
fn conv_pool_reshape(c: Case, shapes: Shapes<'_>, opset: i64, contrib: bool, int8: bool) -> Graph {
    let (input_shape, weights_shape) = shapes;
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(if c.quantized_input { I8 } else { F32 }, input_shape);
    let output = t.output();
    let (w_type, w_lo, w_hi, w_zp) = c.weight;
    let n: usize = weights_shape.iter().product();
    let weight = t.initializer(w_type, weights_shape, &sweep(n, w_lo, w_hi));
    let (dq_w, conv_output) = (t.intermediate(), t.intermediate());
    let dq_conv = if c.quantized_input {
        let dq = t.intermediate();
        t.dq(&input, 0.004, Some((I8, 1.0)), &dq);
        dq
    } else {
        t.qdq_pair(&input, 0.004, (c.pair.0, if c.pair.0 == U8 { 129.0 } else { 1.0 }))
    };
    t.dq(&weight, 0.003, Some((w_type, w_zp)), &dq_w);
    t.node("Conv", &[&dq_conv, &dq_w], &[&conv_output]);
    let dq_pool = t.qdq_pair(&conv_output, c.pool_scale, c.pair);
    let pool_output = t.intermediate();
    let pool = t.node(c.pool, &[&dq_pool], &[&pool_output]);
    let spatial = weights_shape.len() - 2;
    t.attribute(pool, "pads", AttrValue::Ints(vec![1; spatial * 2]));
    t.attribute(pool, "kernel_shape", AttrValue::Ints(vec![3; spatial]));
    let dq_reshape = t.qdq_pair(&pool_output, c.pool_scale, c.pair);
    let shape = t.initializer(I64, &[1], &[-1.0]);
    let reshape_output = t.intermediate();
    t.node("Reshape", &[&dq_reshape, &shape], &[&reshape_output]);
    if c.last_dq {
        let q = t.intermediate();
        t.q(&reshape_output, c.pool_scale, Some(c.last), &q);
        t.dq(&q, c.pool_scale, Some(c.last), &output);
    } else {
        t.q(&reshape_output, c.pool_scale, Some(c.last), &output);
    }
    let (mut g, mut w) = t.build();
    let options = Options { int8_allowed: int8, ..Options::default() };
    level2(&mut g, &mut w, options);
    g
}

const SHAPES: [Shapes<'static>; 3] = [
    (&[1, 12, 37], &[32, 12, 5]),
    (&[1, 23, 13, 13], &[30, 23, 3, 3]),
    (&[1, 22, 11, 13, 15], &[30, 22, 5, 3, 3]),
];

fn max_pool_case(
    pair: (DataType, f64),
    weight: (DataType, f64, f64, f64),
    last: (DataType, f64),
) -> Case {
    Case {
        pair,
        weight,
        pool_scale: 0.0039,
        pool: "MaxPool",
        last,
        last_dq: false,
        quantized_input: false,
    }
}

#[test]
fn conv_max_pool_reshape_uint8() {
    let c = max_pool_case((U8, 135.0), (U8, 0.0, 255.0, 118.0), (U8, 135.0));
    let mut cases: Vec<(Shapes<'_>, i64, bool)> = Vec::new();
    for shapes in SHAPES {
        cases.extend([11, 12, 18, 19].map(|opset| (shapes, opset, false)));
    }
    cases.extend([
        (SHAPES[0], 11, true),
        (SHAPES[1], 12, true),
        (SHAPES[2], 18, true),
        (SHAPES[2], 19, true),
    ]);
    for (shapes, opset, contrib) in cases {
        let g = conv_pool_reshape(c, shapes, opset, contrib, false);
        let at = format!("{:?} opset {opset} contrib {contrib}", shapes.0);
        assert_eq!(count(&g, "QLinearConv"), 1, "{at}");
        assert_eq!((count(&g, "MaxPool"), count(&g, "Reshape")), (1, 1), "{at}");
        // MaxPool-11 has no rule: its DQ and Q stay.
        let expected = if opset < 12 { (2, 1) } else { (1, 0) };
        assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), expected, "{at}");
    }
}

/// The name of an operator of the Q or DQ in the order of the operators.
fn qdq_name(contrib: bool, op: &str) -> String {
    if contrib { format!("{CONTRIB}.{op}") } else { op.to_string() }
}

#[test]
fn conv_max_pool_reshape_int8() {
    for int8 in [false, true] {
        let last = if int8 { (I8, 7.0) } else { (U8, 135.0) };
        let c = max_pool_case((I8, 7.0), (I8, -64.0, 64.0, -10.0), last);
        let cases = SHAPES.iter().map(|s| (*s, false)).chain([(SHAPES[2], true)]);
        for (shapes, contrib) in cases {
            let g = conv_pool_reshape(c, shapes, 12, contrib, int8);
            let expected = [
                qdq_name(contrib, Q_OP_NAME),
                "QLinearConv".into(),
                "MaxPool".into(),
                "Reshape".into(),
            ];
            assert_eq!(
                op_types_in_order(&g),
                expected,
                "{:?} contrib {contrib} int8 {int8}",
                shapes.0
            );
        }
    }
}

fn average_pool_case(
    pair: (DataType, f64),
    weight: (DataType, f64, f64, f64),
    last: (DataType, f64),
) -> Case {
    Case {
        pair,
        weight,
        pool_scale: 0.0035,
        pool: "AveragePool",
        last,
        last_dq: true,
        quantized_input: false,
    }
}

/// The counts of the original's ConvAveragePoolReshape cases: Conv, QLinearConv, Q and DQ.
fn average_pool_tests(c: Case, int8: bool, expected: (usize, usize, usize, usize)) {
    let cases = SHAPES.iter().map(|s| (*s, false)).chain([(SHAPES[0], true)]);
    for (shapes, contrib) in cases {
        for opset in [12, 18] {
            let g = conv_pool_reshape(c, shapes, opset, contrib, int8);
            let at = format!("{:?} opset {opset} contrib {contrib} int8 {int8}", shapes.0);
            assert_eq!(
                (count(&g, "Conv"), count(&g, "QLinearConv")),
                (expected.0, expected.1),
                "{at}"
            );
            assert_eq!(count_in(&g, CONTRIB, "QLinearAveragePool"), 1, "{at}");
            assert_eq!(count(&g, "Reshape"), 1, "{at}");
            assert_eq!(
                (q_count(&g, contrib), dq_count(&g, contrib)),
                (expected.2, expected.3),
                "{at}"
            );
        }
    }
}

#[test]
fn conv_average_pool_reshape_uint8() {
    let c = average_pool_case((U8, 135.0), (U8, 0.0, 255.0, 118.0), (U8, 135.0));
    average_pool_tests(c, false, (0, 1, 1, 1));
}

#[test]
fn conv_average_pool_reshape_int8() {
    for int8 in [false, true] {
        let last = if int8 { (I8, 7.0) } else { (U8, 135.0) };
        let c = average_pool_case((I8, 7.0), (I8, -64.0, 64.0, -10.0), last);
        average_pool_tests(c, int8, (0, 1, 1, 1));
    }
}

#[test]
fn conv_average_pool_reshape_int8_fail() {
    for int8 in [false, true] {
        let last = if int8 { (I8, 7.0) } else { (U8, 135.0) };
        let mut c = average_pool_case((I8, 7.0), (U8, 0.0, 255.0, 118.0), last);
        c.quantized_input = true;
        // An `i8` input with a `u8` weight: the Conv stays.
        average_pool_tests(c, int8, (1, 0, 1, 3));
    }
}
