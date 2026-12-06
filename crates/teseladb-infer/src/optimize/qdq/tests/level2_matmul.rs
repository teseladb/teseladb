// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of level 2 for a MatMul and an ArgMax: `QLinearMatMul`, `MatMul_No_Fusion`,
//! `MatMul_1st_Input_Int8`, `MatMulIntegerToFloat` and `ArgMax`.

use super::{CONTRIB, Options, QdqBuilder, count, count_in, dq_count, level2, q_count};
use crate::model::{AttrValue, Graph};
use crate::tensor::DataType;

const U8: DataType = DataType::U8;
const I8: DataType = DataType::I8;
const F32: DataType = DataType::F32;

/// The shapes of the original's MatMul cases, and whether the case uses the Q and DQ of the contrib domain.
const MATMUL_CASES: [(&[usize], &[usize], bool); 4] = [
    (&[12, 37], &[37, 12], false),
    (&[12, 37], &[37, 12], true),
    (&[23, 13, 13], &[13, 13], false),
    (&[22, 11, 13, 15], &[15, 13], false),
];

fn at_level2(t: QdqBuilder) -> Graph {
    let (mut g, mut w) = t.build();
    level2(&mut g, &mut w, Options::default());
    g
}

/// A MatMul of `a` and `b` as `inputs` builds them, and a Q of `.0039` and 135 to the output, at opset 12.
fn matmul_case(
    shapes: (&[usize], &[usize]),
    contrib: bool,
    inputs: impl FnOnce(&mut QdqBuilder, &[usize], &[usize]) -> (String, String),
) -> Graph {
    let mut t = QdqBuilder::new(12, contrib);
    let output = t.output();
    let (a, b) = inputs(&mut t, shapes.0, shapes.1);
    let matmul_output = t.intermediate();
    t.node("MatMul", &[&a, &b], &[&matmul_output]);
    t.q(&matmul_output, 0.0039, Some((U8, 135.0)), &output);
    at_level2(t)
}

/// A float input of `shape` through a Q and DQ pair of `.004` and 129.
fn qdq_input(t: &mut QdqBuilder, shape: &[usize]) -> String {
    let input = t.input(F32, shape);
    t.qdq_pair(&input, 0.004, (U8, 129.0))
}

#[test]
fn qlinear_matmul() {
    for (s1, s2, contrib) in MATMUL_CASES {
        let g = matmul_case((s1, s2), contrib, |t, s1, s2| (qdq_input(t, s1), qdq_input(t, s2)));
        assert_eq!(count(&g, "QLinearMatMul"), 1, "{s1:?}");
        assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (2, 0), "{s1:?}");
    }
}

#[test]
fn matmul_no_fusion() {
    for (s1, s2, contrib) in MATMUL_CASES {
        let g = matmul_case((s1, s2), contrib, |t, s1, s2| (qdq_input(t, s1), t.input(F32, s2)));
        assert_eq!((count(&g, "MatMul"), count(&g, "QLinearMatMul")), (1, 0), "{s1:?}");
        assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (2, 1), "{s1:?}");
    }
}

#[test]
fn matmul_1st_input_int8() {
    for (s1, s2, contrib) in MATMUL_CASES {
        let g = matmul_case((s1, s2), contrib, |t, s1, s2| {
            let input = t.input(I8, s1);
            let dq = t.intermediate();
            t.dq(&input, 0.004, Some((I8, 1.0)), &dq);
            (dq, qdq_input(t, s2))
        });
        assert_eq!((count(&g, "MatMul"), count(&g, "QLinearMatMul")), (1, 0), "{s1:?}");
        assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (2, 2), "{s1:?}");
    }
}

#[test]
fn matmul_integer_to_float() {
    for (s1, s2, contrib) in MATMUL_CASES {
        for opset in [12, 19] {
            let mut t = QdqBuilder::new(opset, contrib);
            let input1 = t.input(U8, s1);
            let input2 = t.input(U8, s2);
            let output = t.output();
            let (dq1, dq2) = (t.intermediate(), t.intermediate());
            t.dq(&input1, 0.0035, Some((U8, 135.0)), &dq1);
            t.dq(&input2, 0.0035, Some((U8, 135.0)), &dq2);
            t.node("MatMul", &[&dq1, &dq2], &[&output]);
            let g = at_level2(t);
            let at = format!("{s1:?} opset {opset}");
            assert_eq!(count_in(&g, CONTRIB, "MatMulIntegerToFloat"), 1, "{at}");
            assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (0, 0), "{at}");
        }
    }
}

/// The original's `RunArgMaxDropDQTestCase`: a DQ of `.003` and 1 before an ArgMax.
fn argmax(dtype: DataType, attributes: (i64, i64, i64), contrib: bool, expect_drop_dq: bool) {
    let (axis, keepdims, select_last_index) = attributes;
    let sixteen = matches!(dtype, DataType::U16 | DataType::I16);
    let opsets: &[i64] = if sixteen && !contrib { &[21] } else { &[13, 19, 21] };
    for &opset in opsets {
        let mut t = QdqBuilder::new(opset, contrib);
        let input = t.input(dtype, &[2, 13, 12, 37]);
        let output = t.output();
        let dq_output = t.intermediate();
        t.dq(&input, 0.003, Some((dtype, 1.0)), &dq_output);
        let node = t.node("ArgMax", &[&dq_output], &[&output]);
        t.attribute(node, "axis", AttrValue::Int(axis));
        t.attribute(node, "keepdims", AttrValue::Int(keepdims));
        t.attribute(node, "select_last_index", AttrValue::Int(select_last_index));
        let g = at_level2(t);
        let at = format!("{dtype:?} contrib {contrib} opset {opset}");
        assert_eq!(count(&g, "ArgMax"), 1, "{at}");
        assert_eq!(dq_count(&g, contrib), usize::from(!expect_drop_dq), "{at}");
    }
}

#[test]
fn arg_max() {
    argmax(U8, (1, 0, 0), false, true);
    argmax(U8, (1, 0, 0), true, true);
    // ArgMax has no kernel of 16-bit integers: the DQ stays.
    for dtype in [DataType::U16, DataType::I16] {
        argmax(dtype, (1, 0, 0), true, false);
        argmax(dtype, (1, 0, 0), false, false);
    }
    argmax(U8, (0, 1, 0), false, true);
    argmax(U8, (0, 0, 1), false, true);
}
