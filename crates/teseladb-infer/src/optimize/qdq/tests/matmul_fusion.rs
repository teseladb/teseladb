// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of `MatMulIntegerToFloatFusion` and `DynamicQuantizeMatMulFusion`, on its graphs of
//! `test/testdata/transform/fusion` and `test/testdata`. Its cases of half precision and of large tensors run only on
//! another execution provider.

use super::{CONTRIB, count, count_in, graph_file, load_graph, run};
use crate::model::Graph;
use crate::optimize::qdq::{DynamicQuantizeMatMulFusion, MatMulIntegerToFloatFusion};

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

#[test]
fn matmul_integer_to_float_fusion_int8_bias_input0() {
    assert_int8_bias_fused(graph_file!("matmul_integer_to_float_int8_bias_initializer_index1"), 1);
}

#[test]
fn matmul_integer_to_float_fusion_int8_bias_input1() {
    assert_int8_bias_fused(graph_file!("matmul_integer_to_float_int8_bias_initializer_index0"), 0);
}
