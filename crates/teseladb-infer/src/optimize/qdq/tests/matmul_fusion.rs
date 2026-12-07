// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
// Origin: 3b98918ecc0bb2d5b7bd3590a08e5fb1298c72dcc6075f85db0b3e22bf69423d
// Origin: ea1e2eec0b376c857faa87d1ea9e2b44c57fe14a6cc678e7b7a17750842b2b01
//! The original's tests of `MatMulIntegerToFloatFusion` and `DynamicQuantizeMatMulFusion`, on its graphs of
//! `test/testdata/transform/fusion` and `test/testdata`, and the two cases of its contrib operator tests that check
//! those fusions at level 2. Its cases of half precision and of large tensors run only on another execution provider.

use super::{CONTRIB, Options, QdqBuilder, count, count_in, graph_file, level2, load_graph, run};
use crate::model::{AttrValue, Graph};
use crate::optimize::qdq::{DynamicQuantizeMatMulFusion, MatMulIntegerToFloatFusion};
use crate::tensor::DataType;

/// Both fusions, as the original registers them at level 2.
fn fuse(bytes: &'static [u8]) -> Graph {
    let (mut g, mut w) = load_graph(bytes);
    run(&[&MatMulIntegerToFloatFusion, &DynamicQuantizeMatMulFusion], &mut g, &mut w);
    g
}

fn assert_dynamic_quantize_matmul(g: &Graph) {
    assert_eq!(count(g, "DynamicQuantizeLinear"), 0);
    assert_eq!(count(g, "MatMulInteger"), 0);
    assert_eq!(count(g, "Cast"), 0);
    assert_eq!(count(g, "Mul"), 0);
    assert_eq!(count_in(g, CONTRIB, "DynamicQuantizeMatMul"), 1);
}

#[test]
fn dynamic_quantize_matmul_test() {
    assert_dynamic_quantize_matmul(&fuse(graph_file!("dynamic_quantize_matmul")));
}

#[test]
fn dynamic_quantize_matmul_test_with_bias() {
    assert_dynamic_quantize_matmul(&fuse(graph_file!("dynamic_quantize_matmul_bias")));
}

#[test]
fn dynamic_quantize_matmul_test_with_nd_bias() {
    let g = fuse(graph_file!("dynamic_quantize_matmul_bias_ND"));
    assert_dynamic_quantize_matmul(&g);
    // A bias of more than one dimension other than 1 stays an Add.
    assert_eq!(count(&g, "Add"), 1);
}

#[test]
fn dynamic_quantize_matmul_test_with_bias_no_b_zp() {
    assert_dynamic_quantize_matmul(&fuse(graph_file!("dynamic_quantize_matmul_bias_b_no_zp")));
}

#[test]
fn matmul_integer_to_float_test() {
    let g = fuse(graph_file!("matmul_integer_to_float"));
    assert_eq!(count(&g, "DynamicQuantizeLinear"), 1);
    assert_eq!(count(&g, "MatMulInteger"), 0);
    assert_eq!(count(&g, "Cast"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count_in(&g, CONTRIB, "MatMulIntegerToFloat"), 3);
    assert_eq!(count(&g, "Add"), 1);
}

/// The original's `MatMulIntegerToFloatFusionRejectsOverlappingPatterns`: the output of a first fused pattern is the
/// scale of a second; only one of them is fused.
#[test]
fn matmul_integer_to_float_fusion_rejects_overlapping_patterns() {
    let mut t = QdqBuilder::new(13, false);
    let cast_to_float = |t: &mut QdqBuilder, input: &str, output: &str| {
        let node = t.node("Cast", &[input], &[output]);
        t.attribute(node, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
    };
    let [lhs_1, rhs_1, lhs_2, rhs_2] = [(); 4].map(|()| t.input(DataType::U8, &[2, 2]));
    let scale_1 = t.input(DataType::F32, &[1]);
    let scale_2 = t.input(DataType::F32, &[1]);
    let [matmul_1_out, cast_1_out, scale_product_out, shared_mul_out, matmul_2_out, cast_2_out] =
        [(); 6].map(|()| t.intermediate());
    let output = t.output();
    t.node("MatMulInteger", &[&lhs_1, &rhs_1], &[&matmul_1_out]);
    cast_to_float(&mut t, &matmul_1_out, &cast_1_out);
    t.node("Mul", &[&scale_1, &scale_2], &[&scale_product_out]);
    t.node("Mul", &[&cast_1_out, &scale_product_out], &[&shared_mul_out]);
    t.node("MatMulInteger", &[&lhs_2, &rhs_2], &[&matmul_2_out]);
    cast_to_float(&mut t, &matmul_2_out, &cast_2_out);
    t.node("Mul", &[&cast_2_out, &shared_mul_out], &[&output]);
    let (mut g, mut w) = t.build();
    run(&[&MatMulIntegerToFloatFusion], &mut g, &mut w);
    assert_eq!(count_in(&g, CONTRIB, "MatMulIntegerToFloat"), 1);
    assert_eq!((count(&g, "MatMulInteger"), count(&g, "Cast"), count(&g, "Mul")), (1, 1, 1));
}

/// The bias of 8 bits folded into the fusion whichever input of the Add it takes: `position` is the input the graph
/// gives it before the optimizer runs.
fn assert_int8_bias_fused(bytes: &'static [u8], position: usize) {
    let (mut g, mut w) = load_graph(bytes);
    let add = g.nodes.iter().find(|n| n.op_type == "Add").expect("Expected Add node not found.");
    assert_eq!(add.inputs.len(), 2);
    assert_eq!(add.inputs[position], g.value_id("bias"), "Expected bias in input {position}.");
    run(&[&MatMulIntegerToFloatFusion], &mut g, &mut w);
    assert_eq!(count(&g, "MatMulInteger"), 0);
    assert_eq!(count(&g, "Cast"), 0);
    assert_eq!(count(&g, "Mul"), 0);
    assert_eq!(count_in(&g, CONTRIB, "MatMulIntegerToFloat"), 1);
    assert_eq!(count(&g, "Add"), 0);
}

/// The shapes of the input, the weight and the scale and zero point of the weight of the two contrib cases below:
/// scalar, per column of a 2D weight, and per column of an ND weight.
const PER_COLUMN_CASES: [(&[usize], &[usize], &[usize]); 4] = [
    (&[5, 4, 3], &[3, 4], &[1]),
    (&[5, 4, 3], &[3, 4], &[4]),
    (&[5, 4, 3], &[3, 4], &[1, 4]),
    (&[15, 14, 13], &[15, 13, 27], &[15, 1, 27]),
];

/// An `i8` weight of `dims` with values of half the range of the type, in place of the original's random ones.
fn half_range_i8(t: &mut QdqBuilder, dims: &[usize]) -> String {
    let n: usize = dims.iter().product();
    let values: Vec<f64> = (0..n).map(|i| f64::from(i8::MIN / 2) + (i % 128) as f64).collect();
    t.initializer(DataType::I8, dims, &values)
}

/// `Cast(MatMulInteger) * (a_scale * b_scale)` as the two contrib cases build it, at level 2 of opset 12.
fn integer_matmul_then_scales(
    t: &mut QdqBuilder,
    a: &str,
    a_zp: &str,
    a_scale: &str,
    weight: &str,
    b: &[usize],
) {
    let output = t.output();
    let b_zp = t.input(DataType::I8, b);
    let product = t.intermediate();
    t.node("MatMulInteger", &[a, weight, a_zp, &b_zp], &[&product]);
    let cast = t.intermediate();
    let node = t.node("Cast", &[&product], &[&cast]);
    t.attribute(node, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
    let b_scale = t.input(DataType::F32, b);
    let scales = t.intermediate();
    t.node("Mul", &[a_scale, &b_scale], &[&scales]);
    t.node("Mul", &[&scales, &cast], &[&output]);
}

/// The original's `MatMulIntegerToFloat.MatMulInteger_With_ZeroPoint` (`contrib_ops/matmul_integer_to_float_test.cc`).
#[test]
fn matmul_integer_with_zero_point() {
    for (input, weight, b) in PER_COLUMN_CASES {
        let mut t = QdqBuilder::new(12, false);
        let a = t.input(DataType::U8, input);
        let weight = half_range_i8(&mut t, weight);
        let a_zp = t.input(DataType::U8, &[1]);
        let a_scale = t.input(DataType::F32, &[1]);
        integer_matmul_then_scales(&mut t, &a, &a_zp, &a_scale, &weight, b);
        let (mut g, mut w) = t.build();
        level2(&mut g, &mut w, Options::default());
        assert_eq!(count_in(&g, CONTRIB, "MatMulIntegerToFloat"), 1, "{input:?} {b:?}");
    }
}

/// The original's `DynamicQuantizeMatMul.B_PerColumn_ND` (`contrib_ops/dynamic_quantize_matmul_test.cc`).
#[test]
fn dynamic_quantize_matmul_b_per_column_nd() {
    for (input, weight, b) in PER_COLUMN_CASES {
        let mut t = QdqBuilder::new(12, false);
        let x = t.input(DataType::F32, input);
        let weight = half_range_i8(&mut t, weight);
        let (quantized, scale, zp) = (t.intermediate(), t.intermediate(), t.intermediate());
        t.node("DynamicQuantizeLinear", &[&x], &[&quantized, &scale, &zp]);
        integer_matmul_then_scales(&mut t, &quantized, &zp, &scale, &weight, b);
        let (mut g, mut w) = t.build();
        level2(&mut g, &mut w, Options::default());
        assert_eq!(count_in(&g, CONTRIB, "DynamicQuantizeMatMul"), 1, "{input:?} {b:?}");
    }
}

/// `DynamicQuantizeLinear -> MatMulInteger -> Cast -> Mul(a_scale * b_scale) -> Add(bias)` of an input `[2, 3]` and a
/// weight `[3, 4]`; the MatMulInteger reads the zero point and the Mul the scale of `other_zp` and `other_scale` when
/// given (the quantizer's then go to an Identity each), and the bias is of `bias` dimensions. Both fusions; the
/// fused nodes and the Add nodes left.
fn dynamic_chain(bias: &[usize], other_scale: bool, other_zp: bool) -> (usize, usize, usize) {
    let mut t = QdqBuilder::new(12, false);
    let x = t.input(DataType::F32, &[2, 3]);
    let weight = half_range_i8(&mut t, &[3, 4]);
    let (quantized, scale, zp) = (t.intermediate(), t.intermediate(), t.intermediate());
    t.node("DynamicQuantizeLinear", &[&x], &[&quantized, &scale, &zp]);
    let read = |t: &mut QdqBuilder, own: String, other: bool, dtype: DataType| {
        if !other {
            return own;
        }
        let kept = t.output();
        t.node("Identity", &[&own], &[&kept]);
        t.input(dtype, &[])
    };
    let a_scale = read(&mut t, scale, other_scale, DataType::F32);
    let a_zp = read(&mut t, zp, other_zp, DataType::U8);
    let (product, cast, scales, mul) =
        (t.intermediate(), t.intermediate(), t.intermediate(), t.intermediate());
    t.node("MatMulInteger", &[&quantized, &weight, &a_zp], &[&product]);
    let node = t.node("Cast", &[&product], &[&cast]);
    t.attribute(node, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
    let b_scale = t.scalar(DataType::F32, 0.5);
    t.node("Mul", &[&a_scale, &b_scale], &[&scales]);
    t.node("Mul", &[&scales, &cast], &[&mul]);
    let n: usize = bias.iter().product();
    let bias = t.initializer(DataType::F32, bias, &vec![0.25; n]);
    let output = t.output();
    t.node("Add", &[&mul, &bias], &[&output]);
    let (mut g, mut w) = t.build();
    run(&[&MatMulIntegerToFloatFusion, &DynamicQuantizeMatMulFusion], &mut g, &mut w);
    (
        count_in(&g, CONTRIB, "MatMulIntegerToFloat"),
        count_in(&g, CONTRIB, "DynamicQuantizeMatMul"),
        count(&g, "Add"),
    )
}

#[test]
fn matmul_integer_to_float_fusion_takes_a_bias_of_one_row_only() {
    assert_eq!(dynamic_chain(&[4], false, false), (0, 1, 0));
    assert_eq!(dynamic_chain(&[1, 4], false, false), (0, 1, 0));
    // A scalar bias and a bias of one column stay an Add.
    assert_eq!(dynamic_chain(&[], false, false), (0, 1, 1));
    assert_eq!(dynamic_chain(&[1], false, false), (0, 1, 1));
}

#[test]
fn dynamic_quantize_matmul_fusion_needs_the_quantizer_scale_and_zero_point() {
    assert_eq!(dynamic_chain(&[4], true, false), (1, 0, 0));
    assert_eq!(dynamic_chain(&[4], false, true), (1, 0, 0));
}

#[test]
fn matmul_integer_to_float_fusion_int8_bias_input0() {
    assert_int8_bias_fused(graph_file!("matmul_integer_to_float_int8_bias_initializer_index1"), 1);
}

#[test]
fn matmul_integer_to_float_fusion_int8_bias_input1() {
    assert_int8_bias_fused(graph_file!("matmul_integer_to_float_int8_bias_initializer_index0"), 0);
}

/// A `MatMulIntegerToFloat` of four inputs, no zero point of A, is not fused with its quantizer; one of five, no zero
/// point of B, is.
#[test]
fn dynamic_quantize_matmul_fusion_of_four_or_five_inputs() {
    use crate::optimize::tests::{Builder, ty};
    for (inputs, fused) in [(4, 0), (5, 1)] {
        let mut b = Builder::named("dynamic");
        b.input("x", ty(DataType::F32, &[2, 3]));
        b.input("w", ty(DataType::U8, &[3, 4]));
        b.input("ws", ty(DataType::F32, &[]));
        b.node_in("", 11, "dql", "DynamicQuantizeLinear", &["x"], &["q", "s", "zp"]);
        let all = ["q", "w", "s", "ws", "zp"];
        b.node_in(CONTRIB, 1, "mtf", "MatMulIntegerToFloat", &all[..inputs], &["y"]);
        b.output("y");
        let (mut g, mut w) = (b.graph, b.weights);
        run(&[&DynamicQuantizeMatMulFusion], &mut g, &mut w);
        assert_eq!(count_in(&g, CONTRIB, "DynamicQuantizeMatMul"), fused, "{inputs} inputs");
        assert_eq!(count(&g, "DynamicQuantizeLinear"), 1 - fused, "{inputs} inputs");
    }
}
