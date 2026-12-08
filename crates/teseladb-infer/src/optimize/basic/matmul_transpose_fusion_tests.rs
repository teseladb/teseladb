// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of `MatmulTransposeFusion` (026 T287, FR-126, FR-128), with its graphs of
//! `test/testdata/transform`. The graphs of half precision are read in single precision, as the importer does before
//! it optimizes.
//!
//! `TransposeMatmulNoFusionForCpuFp16` builds a MatMul of half precision on the CPU; the executor has no tensors of
//! half precision once a model is imported, and the CPU rule it checks is the one of
//! [`transpose_matmul_no_fusion_on_invalid_input`] for integers.

use super::elimination_tests::{count, load_graph, load_single};
use super::fusion::MatmulTransposeFusion;
use crate::model::check::{GraphLimits, check_model};
use crate::model::{AttrValue, Attribute, Graph, Model, Node, ValueType, Weight};
use crate::optimize::rule::apply_transformers;
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run(graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(&[&MatmulTransposeFusion], graph, weights, STEPS)
        .expect("the fusion applies");
    let model = Model { opsets: Vec::new(), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
}

/// The counts of Transpose, MatMul and FusedMatMul nodes.
fn ops(g: &Graph) -> [usize; 3] {
    ["Transpose", "MatMul", "FusedMatMul"].map(|op| count(g, op))
}

fn fused_node(g: &Graph) -> &Node {
    g.nodes.iter().find(|n| n.op_type == "FusedMatMul").expect("the FusedMatMul")
}

fn int(node: &Node, name: &str) -> i64 {
    node.attribute(name).and_then(Attribute::as_int).unwrap_or(0)
}

fn fused(bytes: &'static [u8]) -> Graph {
    let (mut g, mut w) = load_graph(bytes);
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 1]);
    g
}

#[test]
fn transpose_matmul_fusion() {
    fused(graph_file!("transpose_matmul_4d_fusion"));
}

#[test]
fn transpose_cast_matmul_fusion() {
    let graphs: [&'static [u8]; 6] = [
        graph_file!("transpose_cast_matmul_4d_fusion0"),
        graph_file!("transpose_cast_matmul_4d_fusion1"),
        graph_file!("transpose_cast_matmul_4d_fusion2"),
        graph_file!("transpose_cast_matmul_4d_fusion3"),
        graph_file!("transpose_cast_matmul_4d_fusion4"),
        graph_file!("transpose_cast_matmul_4d_fusion5"),
    ];
    for (i, bytes) in graphs.into_iter().enumerate() {
        let (mut g, mut w) = load_single(bytes);
        let (casts, matmuls) = (count(&g, "Cast"), count(&g, "MatMul"));
        run(&mut g, &mut w);
        assert_eq!(ops(&g), [0, 0, matmuls], "graph {i}");
        assert_eq!(count(&g, "Cast"), casts, "graph {i}");
    }
}

#[test]
fn transpose_matmul_fusion_on_two_transpose() {
    let g = fused(graph_file!("transpose_matmul_4d_fusion_2_transpose"));
    let node = fused_node(&g);
    assert_eq!((int(node, "transA"), int(node, "transB")), (1, 1));
}

#[test]
fn transpose_matmul_fusion_on_three_transpose() {
    let g = fused(graph_file!("transpose_matmul_4d_fusion_3_transpose"));
    let node = fused_node(&g);
    assert_eq!((int(node, "transA"), int(node, "transB")), (0, 1));
}

#[test]
fn transpose_matmul_no_fusion_on_invalid_input() {
    let graphs: [&'static [u8]; 4] = [
        graph_file!("transpose_matmul_4d_fusion_invalid_perm"),
        graph_file!("transpose_matmul_4d_fusion_invalid_default_perm"),
        graph_file!("transpose_matmul_4d_fusion_invalid_datatype_int32"),
        graph_file!("transpose_matmul_4d_fusion_invalid_datatype_int64"),
    ];
    for (i, bytes) in graphs.into_iter().enumerate() {
        let (mut g, mut w) = load_graph(bytes);
        run(&mut g, &mut w);
        assert_eq!(ops(&g), [1, 1, 0], "graph {i}");
    }
}

/// A FusedMatMul with `transA` and `alpha` 3 after a Transpose: the flags cancel and `alpha` stays.
#[test]
fn transpose_matmul_fusion_from_transpose_matmul() {
    let (mut g, mut w) =
        load_graph(graph_file!("transpose_matmul_2d_fusion_from_transpose_scale_matmul"));
    let alpha = |g: &Graph| fused_node(g).attribute("alpha").and_then(Attribute::as_float);
    let expected = alpha(&g);
    assert!(expected.is_some());
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [0, 0, 1]);
    let node = fused_node(&g);
    assert_eq!((int(node, "transA"), int(node, "transB")), (0, 0));
    assert_eq!(alpha(&g), expected);
}

/// An Identity also reads the Transpose, which stays.
#[test]
fn transpose_matmul_fusion_with_preserved_transpose() {
    let (mut g, mut w) =
        load_graph(graph_file!("transpose_matmul_2d_fusion_with_preserved_transpose"));
    run(&mut g, &mut w);
    assert_eq!(ops(&g), [1, 0, 1]);
}

#[test]
fn transpose_matmul_trans_batch_fusion() {
    let graphs: [(&'static [u8], (i64, i64)); 3] = [
        (graph_file!("transpose_matmul_trans_batch_fusion1"), (1, 0)),
        (graph_file!("transpose_matmul_trans_batch_fusion2"), (1, 1)),
        (graph_file!("transpose_matmul_trans_batch_fusion3"), (1, 1)),
    ];
    for (i, (bytes, expected)) in graphs.into_iter().enumerate() {
        let g = fused(bytes);
        let node = fused_node(&g);
        assert_eq!((int(node, "transBatchA"), int(node, "transBatchB")), expected, "graph {i}");
    }
}

#[test]
fn transpose_matmul_trans_batch_no_fusion() {
    let graphs: [&'static [u8]; 3] = [
        graph_file!("transpose_matmul_trans_batch_fusion_invalid_case1"),
        graph_file!("transpose_matmul_trans_batch_fusion_invalid_case2"),
        graph_file!("transpose_matmul_trans_batch_fusion_invalid_case3"),
    ];
    for (i, bytes) in graphs.into_iter().enumerate() {
        let (mut g, mut w) = load_graph(bytes);
        let before = ops(&g);
        run(&mut g, &mut w);
        assert_eq!(ops(&g), before, "graph {i}");
    }
}

/// Both inputs of the MatMul are the same value: the fusion leaves it.
#[test]
fn transpose_matmul_fusion_same_input_gh_issue_24341() {
    let (mut g, mut w) = load_graph(graph_file!("gh_issue_24341"));
    let before = (ops(&g), count(&g, "Cast"));
    run(&mut g, &mut w);
    assert_eq!((ops(&g), count(&g, "Cast")), before);
}

/// A float value of `dims`, or of unknown shape.
fn float(dims: Option<&[usize]>) -> ValueType {
    match dims {
        Some(dims) => ty(DataType::F32, dims),
        None => ValueType { dtype: DataType::F32, shape: None },
    }
}

/// A side of a built MatMul: a graph input of `ty` (or of no type), transposed by `perm` when given (the Transpose's
/// output of type `out`).
struct Side<'a> {
    ty: Option<ValueType>,
    perm: Option<&'a [i64]>,
    out: Option<ValueType>,
}

fn side<'a>(input: Option<&[usize]>, perm: Option<&'a [i64]>, out: Option<&[usize]>) -> Side<'a> {
    Side { ty: Some(float(input)), perm, out: Some(float(out)) }
}

fn add_side(b: &mut Builder, name: &str, s: &Side<'_>) -> String {
    match &s.ty {
        Some(t) => b.input(name, t.clone()),
        None => {
            let id = b.value(name);
            b.graph.inputs.push(id);
            id
        }
    };
    let Some(perm) = s.perm else { return name.to_string() };
    let out = format!("{name}_t");
    match &s.out {
        Some(t) => b.typed(&out, t.clone()),
        None => b.value(&out),
    };
    let node = b.node_in("", 13, &format!("{name}_transpose"), "Transpose", &[name], &[&out]);
    b.attribute(node, "perm", AttrValue::Ints(perm.to_vec()));
    out
}

/// `op` of the two sides, fused; the counts of Transpose, MatMul and FusedMatMul nodes, and the graph.
fn matmul_of(op: &str, a: &Side<'_>, b_side: &Side<'_>) -> ([usize; 3], Graph) {
    let mut b = Builder::named("matmul_transpose");
    let left = add_side(&mut b, "a", a);
    let right = add_side(&mut b, "b", b_side);
    let (domain, version) = if op == "MatMul" { ("", 13) } else { (CONTRIB, 1) };
    b.node_in(domain, version, "matmul", op, &[&left, &right], &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run(&mut g, &mut w);
    (ops(&g), g)
}

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// Transposes the fusion does not take: of one dimension, of the batch dimensions out of order, and a right side
/// of no type.
#[test]
fn transpose_matmul_no_fusion_of_a_transpose_it_cannot_fold() {
    let plain = side(Some(&[3, 2]), None, None);
    let one = side(Some(&[3]), Some(&[0]), Some(&[3]));
    assert_eq!(matmul_of("MatMul", &one, &plain).0, [1, 1, 0]);
    let shuffled = side(Some(&[2, 3, 4, 5]), Some(&[2, 0, 1, 3]), Some(&[4, 2, 3, 5]));
    let four = side(Some(&[4, 2, 5, 6]), None, None);
    assert_eq!(matmul_of("MatMul", &shuffled, &four).0, [1, 1, 0]);
    let left = side(Some(&[2, 3]), Some(&[1, 0]), Some(&[3, 2]));
    let untyped = Side { ty: None, perm: None, out: None };
    assert_eq!(matmul_of("MatMul", &left, &untyped).0, [1, 1, 0]);
    assert_eq!(matmul_of("MatMul", &left, &plain).0, [0, 0, 1]);
}

/// A Transpose of the batch dimensions folds only when both inputs have a known rank.
#[test]
fn transpose_matmul_no_batch_fusion_of_an_unknown_rank() {
    let batch = side(Some(&[2, 3, 4]), Some(&[1, 0, 2]), Some(&[3, 2, 4]));
    let unranked = side(None, None, None);
    assert_eq!(matmul_of("MatMul", &unranked, &batch).0, [1, 1, 0]);
    assert_eq!(matmul_of("MatMul", &batch, &unranked).0, [1, 1, 0]);
    let ranked = side(Some(&[3, 4, 2]), None, None);
    assert_eq!(matmul_of("MatMul", &batch, &ranked).0, [0, 0, 1]);
}

/// A FusedMatMul of no alpha keeps the default one once a Transpose folds into it.
#[test]
fn transpose_fused_matmul_of_no_alpha() {
    let left = side(Some(&[2, 3]), Some(&[1, 0]), Some(&[3, 2]));
    let (counts, g) = matmul_of("FusedMatMul", &left, &side(Some(&[2, 4]), None, None));
    assert_eq!(counts, [0, 0, 1]);
    let alpha = fused_node(&g).attribute("alpha").and_then(Attribute::as_float);
    assert_eq!(alpha, Some(1.0));
    assert_eq!(int(fused_node(&g), "transA"), 1);
}
