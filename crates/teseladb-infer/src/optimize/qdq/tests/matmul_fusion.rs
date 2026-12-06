// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of `MatMulIntegerToFloatFusion` and `DynamicQuantizeMatMulFusion`, on its graphs of
//! `test/testdata/transform/fusion`. Its cases of a bias of 8 bits read graphs the pinned copy does not have, and its
//! cases of half precision and of large tensors run only on another execution provider.

use super::{CONTRIB, count, count_in, run};
use crate::model::load;
use crate::model::{Graph, Weight};
use crate::onnx::{Limits, NoExternalFiles};
use crate::optimize::qdq::{DynamicQuantizeMatMulFusion, MatMulIntegerToFloatFusion};
use crate::shape::infer_model;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("../testdata/", $name, ".onnx"))
    };
}

fn load_graph(bytes: &'static [u8]) -> (Graph, Vec<Weight<'static>>) {
    let loaded = load(bytes, &Limits::default(), &NoExternalFiles).expect("the model loads");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
    (model.graph, loaded.weights)
}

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
