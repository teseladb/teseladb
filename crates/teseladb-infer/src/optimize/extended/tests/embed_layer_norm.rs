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

/// The value `name` of the graph takes type `dtype` and dimensions `dims`.
fn retype(g: &mut Graph, name: &str, dtype: DataType, dims: Vec<Dim>) {
    let id = g.value_id(name).expect("the value");
    let shape = SymbolicShape::new(dims).expect("a shape");
    g.values[id as usize].ty = Some(ValueType { dtype, shape: Some(shape) });
}

fn named(names: &[&str]) -> Vec<Dim> {
    names.iter().map(|n| Dim::Param((*n).to_string())).collect()
}

fn sized(sizes: &[usize]) -> Vec<Dim> {
    sizes.iter().map(|&n| Dim::Value(n)).collect()
}

/// The weight of value `name`.
fn weight_of<'w>(g: &Graph, w: &'w mut [Weight<'static>], name: &str) -> &'w mut Weight<'static> {
    let value = g.value_id(name).expect("the value");
    let tensor = g.initializers.iter().find(|i| i.value == value).expect("a weight").tensor;
    &mut w[tensor as usize]
}

/// How many `EmbedLayerNormalization` nodes the fusion leaves in the graph `build` gives once `change` applies.
fn fused_after(
    build: fn() -> (Builder, i64),
    change: &dyn Fn(&mut Graph, &mut Vec<Weight<'static>>),
) -> usize {
    let (mut g, mut w) = load(build());
    change(&mut g, &mut w);
    run_embed_layer_norm_fusion(&mut g, &mut w);
    count(&g, &contrib("EmbedLayerNormalization"))
}

/// Ids of no fixed batch and sequence, or of a batch or sequence of no element, leave the constant positions of
/// format 1 and the folded position embedding of format 5 unfused.
#[test]
fn embed_layer_norm_fusion_refuses_ids_of_no_fixed_sizes() {
    let free_x = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        retype(g, "X", DataType::I32, named(&["batch", "sequence"]));
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format1, &free_x), 0);
    let free = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        retype(g, "input_ids", DataType::I64, named(&["batch", "sequence"]));
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format5, &free), 0);
    for sizes in [[0, 3], [2, 0]] {
        let empty = move |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
            retype(g, "input_ids", DataType::I64, sized(&sizes));
        };
        assert_eq!(fused_after(graphs::embed_layer_norm_format5, &empty), 0, "{sizes:?}");
    }
}

/// A folded position embedding of another type, shorter than its dimensions or of batches that differ is not taken.
#[test]
fn embed_layer_norm_fusion_refuses_a_folded_position_embedding_it_cannot_take() {
    let build = graphs::embed_layer_norm_format5;
    assert_eq!(fused_after(build, &|_, _| {}), 1);
    let f64_weight = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        weight_of(g, w, "pos_gather_out").dtype = DataType::F64;
    };
    assert_eq!(fused_after(build, &f64_weight), 0);
    let short = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        let weight = weight_of(g, w, "pos_gather_out");
        weight.data = weight.data[..48].to_vec().into();
    };
    assert_eq!(fused_after(build, &short), 0);
    let other_batch = |g: &mut Graph, w: &mut Vec<Weight<'static>>| {
        let weight = weight_of(g, w, "pos_gather_out");
        let mut data = weight.data.to_vec();
        data[48..52].copy_from_slice(&0.5f32.to_le_bytes());
        weight.data = data.into();
    };
    assert_eq!(fused_after(build, &other_batch), 0);
}

/// Ids that are not integers, segment ids of another shape and a `Where` that does not read the `Reshape` second
/// leave the fusion out.
#[test]
fn embed_layer_norm_fusion_refuses_ids_and_masks_it_cannot_take() {
    let float_x = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        retype(g, "X", DataType::F32, sized(&[2, 3]));
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format1, &float_x), 0);
    let float_ids = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        retype(g, "input_ids", DataType::F32, sized(&[2, 3]));
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format7, &float_ids), 0);
    let other_segments = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        retype(g, "Y", DataType::I32, sized(&[2, 4]));
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format1, &other_segments), 0);
    assert_eq!(fused_after(graphs::embed_layer_norm_format6, &|_, _| {}), 1);
    let where_swapped = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        let node = g.nodes.iter_mut().find(|n| n.op_type == "Where").expect("the Where");
        node.inputs.swap(1, 2);
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format6, &where_swapped), 0);
    let rank_3 = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        retype(g, "X", DataType::I32, sized(&[2, 3, 1]));
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format1, &rank_3), 0, "ids of rank 3");
}

/// The node of a name.
fn node_named(g: &Graph, name: &str) -> usize {
    g.nodes.iter().position(|n| n.name == name).expect("the node")
}

/// A new value `output`, a graph output, that an Identity writes from the value `input`.
fn read_also(g: &mut Graph, input: &str, output: &str) {
    let input = g.value_id(input).expect("the value");
    let id = u32::try_from(g.values.len()).expect("a value id");
    g.values.push(crate::model::Value { name: output.to_string(), ty: None });
    let mut node = g.nodes[0].clone();
    node.name = format!("extra_{output}");
    node.domain = String::new();
    node.op_type = "Identity".to_string();
    node.attributes = Vec::new();
    node.inputs = vec![Some(input)];
    node.outputs = vec![Some(id)];
    g.nodes.push(node);
    g.outputs.push(id);
}

/// The sizes Concat of format 3 from one Shape of the ids, read by its two Gathers alone or by a third node.
#[test]
fn embed_layer_norm_fusion_takes_a_shared_shape_of_two_readers() {
    let share = |g: &mut Graph| {
        let shape2 = node_named(g, "shape2");
        let gather1 = node_named(g, "gather1");
        g.nodes[gather1].inputs[0] = g.nodes[node_named(g, "shape1")].outputs[0];
        g.nodes.remove(shape2);
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format3, &|g, _| share(g)), 1);
    let three_readers = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        share(g);
        read_also(g, "shape1_out", "shape_reader");
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format3, &three_readers), 0);
}

/// A Gather of the sequence size read by a third node, or the Concat's Gather another than the positions' one.
#[test]
fn embed_layer_norm_fusion_refuses_a_sizes_gather_it_does_not_share() {
    let third_reader = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        read_also(g, "gather1_out", "gather_reader");
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format3, &third_reader), 0);
    let other_gather = |g: &mut Graph, _: &mut Vec<Weight<'static>>| {
        let gather1 = node_named(g, "gather1");
        let mut copy = g.nodes[gather1].clone();
        copy.name = "gather1_copy".to_string();
        let out = u32::try_from(g.values.len()).expect("a value id");
        g.values.push(crate::model::Value { name: "gather1_copy_out".to_string(), ty: None });
        copy.outputs = vec![Some(out)];
        g.nodes.push(copy);
        let unsqueeze1 = node_named(g, "unsqueeze1");
        g.nodes[unsqueeze1].inputs[0] = Some(out);
        read_also(g, "gather1_copy_out", "copy_reader");
    };
    assert_eq!(fused_after(graphs::embed_layer_norm_format3, &other_gather), 0);
}
