// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of `GatherSliceToSplitFusion` and `GatherToSliceFusion` (026 T287, FR-126, FR-128), on the
//! graphs it builds. The value the Gather and Slice nodes read has the shape the original's builder declares for it.
//!
//! `GatherSliceToSplitFusion_AllSlice_GraphInput_gh_issue_24203` loads a model into a session and initializes it,
//! which is the optimization pipeline's (T296). The original's case of `GatherToSliceFusion` at opset 27 runs here at
//! the newest opset the executor knows.

use super::elimination_tests::{count, infer};
use super::fusion::{GatherSliceToSplitFusion, GatherToSliceFusion};
use crate::model::check::{GraphLimits, check_model};
use crate::model::{AttrValue, Attribute, Graph, Model, Weight};
use crate::optimize::graph_edit::weight_i64s;
use crate::optimize::rule::{GraphTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run(transformer: &dyn GraphTransformer, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(&[transformer], graph, weights, STEPS).expect("the fusion applies");
    let model = Model { opsets: Vec::new(), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
}

fn int64(b: &mut Builder, name: &str, dims: &[usize], values: &[i64]) {
    let data = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    b.weight(name, DataType::I64, dims, data);
}

fn transpose(b: &mut Builder, opset: i64, input: &str, output: &str, perm: &[i64]) {
    let t = b.node_in("", opset, &format!("transpose_{input}"), "Transpose", &[input], &[output]);
    b.attribute(t, "perm", AttrValue::Ints(perm.to_vec()));
    b.output(output);
}

fn gather(b: &mut Builder, opset: i64, data: &str, index: &str, output: &str, axis: i64) {
    let g = b.node_in("", opset, output, "Gather", &[data, index], &[output]);
    b.attribute(g, "axis", AttrValue::Int(axis));
}

/// A graph whose value `reshape_out` comes from a Reshape of a graph input, with the shape `declared`, as the
/// original's builder declares it.
fn reshaped(opset: i64, elements: usize, declared: &[usize]) -> Builder {
    let mut b = Builder::named("gather_slice");
    b.input("data", ty(DataType::F32, &[elements]));
    b.input("shape", ty(DataType::I64, &[declared.len()]));
    b.node_in("", opset, "reshape", "Reshape", &["data", "shape"], &["reshape_out"]);
    b
}

fn infer_declared(b: Builder, opset: i64, declared: &[usize]) -> (Graph, Vec<Weight<'static>>) {
    let (mut g, w) = infer(b, opset);
    let id = g.value_id("reshape_out").expect("the reshaped value");
    g.values[id as usize].ty = Some(ty(DataType::F32, declared));
    (g, w)
}

fn all_gather(opset: i64) -> (Graph, Vec<Weight<'static>>) {
    const SHAPE: [usize; 4] = [2, 3, 3, 3];
    let mut b = reshaped(opset, 54, &SHAPE);
    int64(&mut b, "index_1", &[], &[0]);
    int64(&mut b, "index_2", &[1], &[1]);
    int64(&mut b, "index_3", &[], &[2]);
    gather(&mut b, opset, "reshape_out", "index_1", "g1", 2);
    gather(&mut b, opset, "reshape_out", "index_2", "g2", -2);
    gather(&mut b, opset, "reshape_out", "index_3", "g3", 2);
    transpose(&mut b, opset, "g1", "t1", &[0, 2, 1]);
    transpose(&mut b, opset, "g2", "t2", &[0, 2, 1, 3]);
    transpose(&mut b, opset, "g3", "t3", &[0, 2, 1]);
    infer_declared(b, opset, &SHAPE)
}

fn split_ops(g: &Graph) -> [usize; 3] {
    [count(g, "Gather"), count(g, "Split"), count(g, "Squeeze")]
}

/// Checks the Split's axis and the axes each Squeeze reads.
fn split_axis_is(g: &Graph, w: &[Weight<'_>], axis: i64) {
    for node in &g.nodes {
        if node.op_type == "Split" {
            assert_eq!(node.attribute("axis").and_then(Attribute::as_int), Some(axis));
        } else if node.op_type == "Squeeze" {
            let value = node.inputs[1].expect("the axes");
            let init = g.initializers.iter().find(|i| i.value == value).expect("a weight");
            let weight = &w[init.tensor as usize];
            assert_eq!(weight.dtype, DataType::I64);
            assert_eq!(weight_i64s(weight).and_then(|v| v.first().copied()), Some(axis));
        }
    }
}

#[test]
fn gather_slice_to_split_fusion_all_gather() {
    // Opset 12: the fusion does not apply.
    let (mut g, mut w) = all_gather(12);
    assert_eq!(count(&g, "Gather"), 3);
    run(&GatherSliceToSplitFusion, &mut g, &mut w);
    assert_eq!(split_ops(&g), [3, 0, 0]);
    let (mut g, mut w) = all_gather(14);
    run(&GatherSliceToSplitFusion, &mut g, &mut w);
    assert_eq!(split_ops(&g), [0, 1, 2]);
    split_axis_is(&g, &w, 2);
}

fn slice(
    b: &mut Builder,
    opset: i64,
    output: &str,
    inputs: (&str, &[i64], &[i64], &[i64], Option<&[i64]>),
) {
    let (data, starts, ends, axes, steps) = inputs;
    let names = ["starts", "ends", "axes", "steps"].map(|n| format!("{output}_{n}"));
    int64(b, &names[0], &[1], starts);
    int64(b, &names[1], &[1], ends);
    int64(b, &names[2], &[1], axes);
    let mut slice_inputs = vec![data, names[0].as_str(), names[1].as_str(), names[2].as_str()];
    if let Some(steps) = steps {
        int64(b, &names[3], &[1], steps);
        slice_inputs.push(names[3].as_str());
    }
    b.node_in("", opset, output, "Slice", &slice_inputs, &[output]);
}

/// Three Slices of a graph input along axis 2 of size 8: [0, 2), [2, -2) and [-2, 16); `first_end` changes the end
/// of the first.
fn all_slice(first_end: i64) -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 18;
    let mut b = Builder::named("all_slice");
    b.input("data", ty(DataType::F32, &[2, 3, 8, 3]));
    slice(&mut b, OPSET, "s1", ("data", &[0], &[first_end], &[2], Some(&[1])));
    slice(&mut b, OPSET, "s2", ("data", &[2], &[-2], &[-2], Some(&[1])));
    slice(&mut b, OPSET, "s3", ("data", &[-2], &[16], &[2], None));
    for (s, t) in [("s1", "t1"), ("s2", "t2"), ("s3", "t3")] {
        transpose(&mut b, OPSET, s, t, &[0, 2, 1, 3]);
    }
    infer(b, OPSET)
}

#[test]
fn gather_slice_to_split_fusion_all_slice_graph_input() {
    let (mut g, mut w) = all_slice(2);
    assert_eq!(count(&g, "Slice"), 3);
    run(&GatherSliceToSplitFusion, &mut g, &mut w);
    assert_eq!(split_ops(&g), [0, 1, 0]);
    split_axis_is(&g, &w, 2);
}

#[test]
fn gather_slice_to_split_fusion_combined() {
    const OPSET: i64 = 14;
    const SHAPE: [usize; 4] = [2, 8, 3, 3];
    let mut b = reshaped(OPSET, 144, &SHAPE);
    int64(&mut b, "index_1", &[], &[5]);
    int64(&mut b, "index_3", &[1], &[4]);
    gather(&mut b, OPSET, "reshape_out", "index_1", "g1", 1);
    slice(&mut b, OPSET, "s2", ("reshape_out", &[6], &[8], &[-3], Some(&[1])));
    gather(&mut b, OPSET, "reshape_out", "index_3", "g3", -3);
    slice(&mut b, OPSET, "s4", ("reshape_out", &[-16], &[4], &[1], None));
    transpose(&mut b, OPSET, "g1", "t1", &[0, 2, 1]);
    transpose(&mut b, OPSET, "s2", "t2", &[0, 2, 1, 3]);
    transpose(&mut b, OPSET, "g3", "t3", &[0, 2, 1, 3]);
    transpose(&mut b, OPSET, "s4", "t4", &[0, 2, 1, 3]);
    let (mut g, mut w) = infer_declared(b, OPSET, &SHAPE);
    assert_eq!((count(&g, "Gather"), count(&g, "Slice")), (2, 2));
    run(&GatherSliceToSplitFusion, &mut g, &mut w);
    assert_eq!(split_ops(&g), [0, 1, 1]);
    split_axis_is(&g, &w, 1);
}

#[test]
fn gather_slice_to_split_fusion_consume_initializer() {
    const OPSET: i64 = 14;
    let mut b = Builder::named("consume_initializer");
    b.f32_weight("data", &[2, 3, 3, 3], &[0.0; 54]);
    for (i, index) in [0, 1, 2].into_iter().enumerate() {
        let name = format!("index_{i}");
        int64(&mut b, &name, &[], &[index]);
        let axis = if i == 1 { -2 } else { 2 };
        gather(&mut b, OPSET, "data", &name, &format!("g{i}"), axis);
        transpose(&mut b, OPSET, &format!("g{i}"), &format!("t{i}"), &[0, 2, 1]);
    }
    let (mut g, mut w) = infer(b, OPSET);
    assert_eq!(count(&g, "Gather"), 3);
    run(&GatherSliceToSplitFusion, &mut g, &mut w);
    assert_eq!(split_ops(&g), [0, 1, 3]);
    split_axis_is(&g, &w, 2);
}

fn does_not_split(mut g: Graph, mut w: Vec<Weight<'static>>) {
    run(&GatherSliceToSplitFusion, &mut g, &mut w);
    assert!(count(&g, "Gather") + count(&g, "Slice") > 0);
    assert_eq!((count(&g, "Split"), count(&g, "Squeeze")), (0, 0));
}

/// The Gathers take 3 of the 4 elements of the axis.
#[test]
fn gather_slice_to_split_fusion_invalid_not_all_covered() {
    const OPSET: i64 = 14;
    const SHAPE: [usize; 4] = [2, 3, 4, 3];
    let mut b = reshaped(OPSET, 72, &SHAPE);
    int64(&mut b, "index_1", &[], &[0]);
    int64(&mut b, "index_2", &[1], &[1]);
    int64(&mut b, "index_3", &[], &[2]);
    gather(&mut b, OPSET, "reshape_out", "index_1", "g1", 2);
    gather(&mut b, OPSET, "reshape_out", "index_2", "g2", -2);
    gather(&mut b, OPSET, "reshape_out", "index_3", "g3", 2);
    transpose(&mut b, OPSET, "g1", "t1", &[0, 2, 1]);
    transpose(&mut b, OPSET, "g2", "t2", &[0, 2, 1, 3]);
    transpose(&mut b, OPSET, "g3", "t3", &[0, 2, 1]);
    let (g, w) = infer_declared(b, OPSET, &SHAPE);
    does_not_split(g, w);
}

/// The first Slice takes [0, 3) and the second [2, 6).
#[test]
fn gather_slice_to_split_fusion_invalid_overlap() {
    let (g, w) = all_slice(3);
    does_not_split(g, w);
}

/// The Gathers read three different axes.
#[test]
fn gather_slice_to_split_fusion_invalid_axis() {
    const OPSET: i64 = 14;
    const SHAPE: [usize; 4] = [2, 3, 3, 3];
    let mut b = reshaped(OPSET, 54, &SHAPE);
    for (i, axis) in [1, 2, 3].into_iter().enumerate() {
        let name = format!("index_{i}");
        int64(&mut b, &name, &[], &[i64::try_from(i).expect("an index")]);
        gather(&mut b, OPSET, "reshape_out", &name, &format!("g{i}"), axis);
        transpose(&mut b, OPSET, &format!("g{i}"), &format!("t{i}"), &[0, 2, 1]);
    }
    let (g, w) = infer_declared(b, OPSET, &SHAPE);
    does_not_split(g, w);
}

/// The original's `GatherSliceToSplitFusion_OutOfRangeAxis`: the first Gather reads axis 100 of a value of rank 4,
/// with an index of no shape so that the inference of shapes cannot refuse it; the fusion leaves both Gathers.
#[test]
fn gather_slice_to_split_fusion_out_of_range_axis() {
    const OPSET: i64 = 14;
    const SHAPE: [usize; 4] = [2, 3, 3, 3];
    let mut b = reshaped(OPSET, 54, &SHAPE);
    b.input("index_1", crate::model::ValueType { dtype: DataType::I64, shape: None });
    int64(&mut b, "index_2", &[], &[1]);
    gather(&mut b, OPSET, "reshape_out", "index_1", "g1", 100);
    gather(&mut b, OPSET, "reshape_out", "index_2", "g2", 1);
    transpose(&mut b, OPSET, "g1", "t1", &[0, 2, 1]);
    transpose(&mut b, OPSET, "g2", "t2", &[0, 2, 1]);
    let (mut g, mut w) = infer_declared(b, OPSET, &SHAPE);
    assert_eq!(count(&g, "Gather"), 2);
    run(&GatherSliceToSplitFusion, &mut g, &mut w);
    assert_eq!((count(&g, "Gather"), count(&g, "Split")), (2, 0));
}

/// `Range(0, 8, 1) -> Gather(axis 2)` of `[8, 8, 8, 8]`, the Range of `dtype`.
fn range_gather(opset: i64, dtype: DataType) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("range_gather");
    b.input("data", ty(DataType::F32, &[8, 8, 8, 8]));
    for (name, v) in [("start", 0i64), ("limit", 8), ("delta", 1)] {
        let bytes = if dtype == DataType::I64 {
            v.to_le_bytes().to_vec()
        } else {
            i32::try_from(v).expect("a small value").to_le_bytes().to_vec()
        };
        b.weight(name, dtype, &[], bytes);
    }
    b.node_in("", opset, "range", "Range", &["start", "limit", "delta"], &["range_out"]);
    gather(&mut b, opset, "data", "range_out", "output", 2);
    b.output("output");
    infer(b, opset)
}

fn gather_to_slice(opset: i64, dtype: DataType) {
    let (mut g, mut w) = range_gather(opset, dtype);
    assert_eq!((count(&g, "Range"), count(&g, "Gather")), (1, 1));
    run(&GatherToSliceFusion, &mut g, &mut w);
    assert_eq!((count(&g, "Range"), count(&g, "Gather"), count(&g, "Slice")), (0, 0, 1));
    let slice = g.nodes.iter().find(|n| n.op_type == "Slice").expect("the Slice");
    let axes = slice.inputs[3].expect("the axes");
    let init = g.initializers.iter().find(|i| i.value == axes).expect("a weight");
    let weight = &w[init.tensor as usize];
    assert_eq!(weight.dtype, dtype);
    assert_eq!(weight_i64s(weight), Some(vec![2]));
    let unsqueezes = g.nodes.iter().filter(|n| n.op_type == "Unsqueeze");
    for u in unsqueezes {
        // Before opset 13 the axes are an attribute, after it an input.
        assert_eq!(u.inputs.len(), if opset < 13 { 1 } else { 2 }, "opset {opset}");
    }
}

#[test]
fn gather_to_slice_fusion() {
    gather_to_slice(12, DataType::I32);
    gather_to_slice(14, DataType::I64);
    gather_to_slice(crate::onnx::MAX_STANDARD_OPSET, DataType::I64);
}
