// Origin: f6d7f028bd436fbf85bc538c14d0352f48a7550659099647b0f93b473d00b905
//! The original's cases of the embedding layer normalization fusion (026 T289, FR-126, FR-128), with the graphs of
//! [`graphs`]. Its cases at the newest opset take formats 1 to 3 to the newest standard opset of this executor as its
//! `LoadModelAtCurrentOpset` does: every standard node takes that opset, and the axes of `Squeeze`, `Unsqueeze` and
//! the reductions go from their attribute to a constant input.

use super::*;
use crate::model::TensorValue;
use crate::optimize::extended::EmbedLayerNormFusion;

mod graphs;

/// The operators whose `axes` attribute the original's `LoadModelAtCurrentOpset` turns into an input.
const AXES_INPUT_OPS: [&str; 7] =
    ["Squeeze", "Unsqueeze", "ReduceSum", "ReduceMean", "ReduceMax", "ReduceMin", "ReduceProd"];

/// A graph of [`graphs`] at the standard opset of its file.
fn load((b, opset): (Builder, i64)) -> (Graph, Vec<Weight<'static>>) {
    infer(b, opset)
}

/// The original's `LoadModelAtCurrentOpset`: the graph at the newest standard opset, with the `axes` attributes of
/// [`AXES_INPUT_OPS`] as constant inputs.
fn at_current_opset((mut b, _): (Builder, i64)) -> (Graph, Vec<Weight<'static>>) {
    let mut next_init_id = 0;
    for i in 0..b.graph.nodes.len() {
        if !b.graph.nodes[i].domain.is_empty() {
            continue;
        }
        b.graph.nodes[i].version = MAX_STANDARD_OPSET;
        if !AXES_INPUT_OPS.contains(&b.graph.nodes[i].op_type.as_str()) {
            continue;
        }
        let attributes = &mut b.graph.nodes[i].attributes;
        let Some(at) = attributes.iter().position(|a| a.name == "axes") else { continue };
        let AttrValue::Ints(axes) = attributes.remove(at).value else { panic!("integer axes") };
        let name = format!("__axes_init_{next_init_id}");
        next_init_id += 1;
        let value = b.weight(&name, DataType::I64, &[axes.len()], i64s(&axes));
        b.graph.nodes[i].inputs.push(Some(value));
    }
    infer(b, MAX_STANDARD_OPSET)
}

fn run_embed_layer_norm_fusion(g: &mut Graph, w: &mut Vec<Weight<'static>>) {
    run_levels(g, w, &[&[&EmbedLayerNormFusion]]);
}

/// Checks the count of each operator; a name with a dot is one of the original's own domain.
fn check_counts(g: &Graph, expected: &[(&str, usize)]) {
    for (op, n) in expected {
        let key = op.strip_prefix("contrib.").map_or_else(|| (*op).to_string(), contrib);
        assert_eq!(count(g, &key), *n, "{op}");
    }
}

fn fused((mut g, mut w): (Graph, Vec<Weight<'static>>), expected: &[(&str, usize)]) {
    run_embed_layer_norm_fusion(&mut g, &mut w);
    check_counts(&g, expected);
}

#[test]
fn embed_layer_norm_fusion_format1() {
    fused(
        load(graphs::embed_layer_norm_format1()),
        &[
            ("Gather", 0),
            ("Add", 0),
            ("ReduceSum", 1),
            ("contrib.Attention", 1),
            ("contrib.SkipLayerNormalization", 0),
            ("contrib.EmbedLayerNormalization", 1),
        ],
    );
}

/// The counts of the original's format 2 case.
const FORMAT2: [(&str, usize); 13] = [
    ("Shape", 0),
    ("Expand", 0),
    ("Gather", 0),
    ("Unsqueeze", 0),
    ("ConstantOfShape", 0),
    ("NonZero", 0),
    ("Transpose", 0),
    ("Squeeze", 0),
    ("Add", 0),
    ("ReduceSum", 1),
    ("contrib.Attention", 1),
    ("contrib.SkipLayerNormalization", 0),
    ("contrib.EmbedLayerNormalization", 1),
];

#[test]
fn embed_layer_norm_fusion_format2() {
    fused(load(graphs::embed_layer_norm_format2()), &FORMAT2);
}

#[test]
fn embed_layer_norm_fusion_format1_current_opset() {
    fused(
        at_current_opset(graphs::embed_layer_norm_format1()),
        &[("contrib.EmbedLayerNormalization", 1), ("Gather", 0), ("Add", 0)],
    );
}

#[test]
fn embed_layer_norm_fusion_format2_current_opset() {
    fused(
        at_current_opset(graphs::embed_layer_norm_format2()),
        &[
            ("contrib.EmbedLayerNormalization", 1),
            ("Shape", 0),
            ("Expand", 0),
            ("Gather", 0),
            ("Unsqueeze", 0),
        ],
    );
}

#[test]
fn embed_layer_norm_fusion_format3_current_opset() {
    fused(
        at_current_opset(graphs::embed_layer_norm_format3()),
        &[("contrib.EmbedLayerNormalization", 1), ("Shape", 0), ("Gather", 0), ("Unsqueeze", 0)],
    );
}

/// The counts of the original's format 3 cases, with and without casts.
const FORMAT3: [(&str, usize); 12] = [
    ("Shape", 0),
    ("Expand", 0),
    ("Gather", 0),
    ("Unsqueeze", 0),
    ("LayerNormalization", 0),
    ("contrib.SkipLayerNormalization", 0),
    ("ReduceSum", 1),
    ("MatMul", 1),
    ("Add", 2),
    ("Cast", 3),
    ("contrib.Attention", 1),
    ("contrib.EmbedLayerNormalization", 1),
];

#[test]
fn embed_layer_norm_fusion_format3() {
    fused(load(graphs::embed_layer_norm_format3()), &FORMAT3);
}

#[test]
fn embed_layer_norm_fusion_format3_op_set13() {
    fused(load(graphs::embed_layer_norm_format3_opset13()), &FORMAT3);
}

#[test]
fn embed_layer_norm_fusion_format3_no_cast() {
    fused(load(graphs::embed_layer_norm_format3_no_cast()), &FORMAT3);
}

#[test]
fn embed_layer_norm_fusion_format3_no_cast_op_set13() {
    fused(load(graphs::embed_layer_norm_format3_no_cast_opset13()), &FORMAT3);
}

#[test]
fn embed_layer_norm_fusion_format4() {
    let mut expected = FORMAT2.to_vec();
    expected.push(("Concat", 0));
    fused(load(graphs::embed_layer_norm_format4()), &expected);
}

/// The position embedding the original's format 5 case expects.
const FORMAT5_POSITION_EMBEDDING: [f32; 12] =
    [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0];

fn check_format5(graph: (Graph, Vec<Weight<'static>>)) {
    let (mut g, mut w) = graph;
    run_embed_layer_norm_fusion(&mut g, &mut w);
    check_counts(
        &g,
        &[
            ("Gather", 0),
            ("LayerNormalization", 0),
            ("contrib.SkipLayerNormalization", 0),
            ("ReduceSum", 1),
            ("MatMul", 1),
            ("Add", 2),
            ("Cast", 3),
            ("contrib.Attention", 1),
            ("contrib.EmbedLayerNormalization", 1),
        ],
    );
    for node in g.nodes.iter().filter(|n| n.op_type == "EmbedLayerNormalization") {
        let value = node.inputs[3].expect("a position embedding");
        let init = g.initializers.iter().find(|i| i.value == value).expect("a constant");
        let weight = &w[init.tensor as usize];
        assert_eq!(weight.dtype, DataType::F32);
        let data: Vec<f32> =
            weight.data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        assert_eq!(data, FORMAT5_POSITION_EMBEDDING);
    }
}

#[test]
fn embed_layer_norm_fusion_format5() {
    check_format5(load(graphs::embed_layer_norm_format5()));
}

#[test]
fn embed_layer_norm_fusion_format5_op_set13() {
    check_format5(load(graphs::embed_layer_norm_format5_opset13()));
}

/// The counts of the original's format 6 cases.
const FORMAT6: [(&str, usize); 15] = [
    ("Shape", 0),
    ("Expand", 0),
    ("Gather", 0),
    ("Unsqueeze", 0),
    ("Reshape", 0),
    ("Equal", 0),
    ("Where", 0),
    ("LayerNormalization", 0),
    ("contrib.SkipLayerNormalization", 0),
    ("ReduceSum", 1),
    ("MatMul", 1),
    ("Add", 2),
    ("Cast", 3),
    ("contrib.Attention", 1),
    ("contrib.EmbedLayerNormalization", 1),
];

#[test]
fn embed_layer_norm_fusion_format6() {
    fused(load(graphs::embed_layer_norm_format6()), &FORMAT6);
}

#[test]
fn embed_layer_norm_fusion_format6_op_set13() {
    fused(load(graphs::embed_layer_norm_format6_opset13()), &FORMAT6);
}

/// The counts of the original's distilled cases 7 and 8.
const DISTIL_BERT: [(&str, usize); 7] = [
    ("contrib.EmbedLayerNormalization", 1),
    ("contrib.Attention", 1),
    ("Cast", 2),
    ("Shape", 0),
    ("Gather", 0),
    ("Unsqueeze", 0),
    ("ReduceSum", 1),
];

#[test]
fn embed_layer_norm_fusion_format7() {
    fused(load(graphs::embed_layer_norm_format7()), &DISTIL_BERT);
}

#[test]
fn embed_layer_norm_fusion_format7_op_set13() {
    fused(load(graphs::embed_layer_norm_format7_opset13()), &DISTIL_BERT);
}

#[test]
fn embed_layer_norm_fusion_format8() {
    fused(load(graphs::embed_layer_norm_format8()), &DISTIL_BERT);
}

#[test]
fn embed_layer_norm_fusion_format8_op_set13() {
    fused(load(graphs::embed_layer_norm_format8_opset13()), &DISTIL_BERT);
}

/// The counts of the original's distilled case 9, whose shape nodes stay for the mask.
const FORMAT9: [(&str, usize); 7] = [
    ("contrib.EmbedLayerNormalization", 1),
    ("contrib.Attention", 1),
    ("Cast", 2),
    ("Shape", 1),
    ("Gather", 2),
    ("Unsqueeze", 2),
    ("ReduceSum", 1),
];

#[test]
fn embed_layer_norm_fusion_format9() {
    fused(load(graphs::embed_layer_norm_format9()), &FORMAT9);
}

#[test]
fn embed_layer_norm_fusion_format9_op_set13() {
    fused(load(graphs::embed_layer_norm_format9_opset13()), &FORMAT9);
}

/// The counts of the original's case of two embeddings.
const MULTIPLE: [(&str, usize); 12] = [
    ("Shape", 0),
    ("Expand", 0),
    ("Gather", 0),
    ("Unsqueeze", 0),
    ("LayerNormalization", 0),
    ("contrib.SkipLayerNormalization", 0),
    ("ReduceSum", 2),
    ("MatMul", 2),
    ("Add", 5),
    ("Cast", 6),
    ("contrib.Attention", 2),
    ("contrib.EmbedLayerNormalization", 2),
];

#[test]
fn embed_layer_norm_fusion_multiple() {
    fused(load(graphs::embed_layer_norm_multiple()), &MULTIPLE);
}

#[test]
fn embed_layer_norm_fusion_multiple_op_set13() {
    fused(load(graphs::embed_layer_norm_multiple_opset13()), &MULTIPLE);
}

/// Constant positions of another count than the ids, or not counting `0, 1, …` in each batch, leave format 1
/// unfused (026 T374).
#[test]
fn embed_layer_norm_fusion_refuses_positions_of_another_count_or_order() {
    let op = contrib("EmbedLayerNormalization");
    for positions in [&[0, 1, 2, 0, 1][..], &[0, 1, 2, 0, 2, 1], &[0, 1, 2, 0, 1, 2]] {
        let (mut g, mut w) = load(graphs::embed_layer_norm_format1());
        let value = g.value_id("gather_init").expect("the positions");
        let tensor = g.initializers.iter().find(|i| i.value == value).expect("a weight").tensor;
        w[tensor as usize].dims = vec![positions.len()];
        w[tensor as usize].data = i32s(positions).into();
        run_embed_layer_norm_fusion(&mut g, &mut w);
        assert_eq!(count(&g, &op), usize::from(positions == [0, 1, 2, 0, 1, 2]), "{positions:?}");
    }
}

/// A normalization without its bias, left out or empty, leaves format 1 unfused: the fused node needs it.
#[test]
fn embed_layer_norm_fusion_refuses_a_normalization_without_bias() {
    let op = contrib("EmbedLayerNormalization");
    for truncate in [true, false] {
        let (mut g, mut w) = load(graphs::embed_layer_norm_format1());
        let ln = g
            .nodes
            .iter_mut()
            .find(|n| n.op_type == "LayerNormalization")
            .expect("the normalization");
        if truncate {
            ln.inputs.truncate(2);
        } else {
            ln.inputs[2] = None;
        }
        run_embed_layer_norm_fusion(&mut g, &mut w);
        assert_eq!(count(&g, &op), 0, "truncate {truncate}");
    }
}

/// Every malformed copy of each graph the fusion takes is refused unchanged, or fused into a graph that passes its
/// checks (026 T374).
#[test]
fn embed_layer_norm_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let builders: [fn() -> (Builder, i64); 19] = [
        graphs::embed_layer_norm_format1,
        graphs::embed_layer_norm_format2,
        graphs::embed_layer_norm_format3,
        graphs::embed_layer_norm_format3_opset13,
        graphs::embed_layer_norm_format3_no_cast,
        graphs::embed_layer_norm_format3_no_cast_opset13,
        graphs::embed_layer_norm_format4,
        graphs::embed_layer_norm_format5,
        graphs::embed_layer_norm_format5_opset13,
        graphs::embed_layer_norm_format6,
        graphs::embed_layer_norm_format6_opset13,
        graphs::embed_layer_norm_format7,
        graphs::embed_layer_norm_format7_opset13,
        graphs::embed_layer_norm_format8,
        graphs::embed_layer_norm_format8_opset13,
        graphs::embed_layer_norm_format9,
        graphs::embed_layer_norm_format9_opset13,
        graphs::embed_layer_norm_multiple,
        graphs::embed_layer_norm_multiple_opset13,
    ];
    let op = contrib("EmbedLayerNormalization");
    for build in builders {
        let outcome = crate::optimize::mutation_tests::check_mutations(
            &|| load(build()),
            &|g, w| run_embed_layer_norm_fusion(g, w),
            &crate::optimize::mutation_tests::nodes_of(&op),
            true,
        );
        assert!(outcome.refused > 0, "{outcome:?}");
    }
}
