// Origin: 23e9d81cc4e0561baf562a183dbbbc10934e3908c341abfadec3711714b0c264
// Origin: c849c1e9ada632cda1db8926b2ed5f216b4ad7dd0eea3412df0fcf94a59cd4c1
//! The tests of EmbedLayerNormalization (026 T261), translated from the original's
//! `test/contrib_ops/embed_layer_norm_op_test.cc` and its data, `embed_layer_norm_test_vectors.h`. The original
//! registers the operator for float alone; its 16-bit float tests run only on GPU providers. The long decimals of its
//! data are written as the shortest decimal of the same float.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const EMBED_LAYER_NORM: &str = "EmbedLayerNormalization";
/// The epsilon of the original's data (`kEpsilon`).
pub(crate) const EPSILON: f32 = 1e-12;
pub(crate) const HIDDEN_SIZE: usize = 4;

pub(crate) const WORD_EMBEDDING: [f32; 24] = [
    0.2, 0.1, 0.4, -0.6, 0.3, 0.2, 0.5, 0.6, 0.6, 0.7, 0.0, -0.1, 0.8, 0.6, 0.9, 1.2, 0.1, 0.3,
    0.5, 0.9, 1.0, -2.0, 1.1, 0.8,
];
pub(crate) const POSITION_EMBEDDING: [f32; 12] =
    [0.1, 0.1, 0.4, 0.6, 0.6, 0.0, 0.8, 0.6, 0.3, 0.9, -2.0, 0.8];
pub(crate) const SEGMENT_EMBEDDING: [f32; 8] = [0.3, 0.4, 0.9, 0.1, 0.7, 0.3, 0.5, 0.2];
pub(crate) const GAMMA: [f32; 4] = [0.25, 0.15, 0.45, -0.66];
pub(crate) const BETA: [f32; 4] = [0.6, 0.2, 0.5, -0.6];

/// The two rows of output of input ids 1 and 3 with segments 0 and 1.
pub(crate) const OUTPUT_SEGMENTED: [f32; 8] =
    [0.3691717, 0.061503, 1.1598974, -0.85092413, 0.7430194, -0.057434864, 0.8432466, -0.8517142];
/// The two rows of output of input ids 2 and 0 with segment 0.
pub(crate) const OUTPUT_SEGMENTED_2_0: [f32; 8] =
    [0.5766874, 0.29791307, 0.9615899, 0.44627035, 0.6497793, 0.110397376, 1.1869535, 0.14469735];
/// The two rows of output of input ids 1 and 3 without segments.
pub(crate) const OUTPUT_DISTILL: [f32; 8] = [
    0.39587587,
    0.03670068,
    0.74494886,
    -1.4981463,
    0.6132687,
    -0.046796367,
    0.81048584,
    -1.1954958,
];
/// The two rows of output of input ids 2 and 0 without segments.
pub(crate) const OUTPUT_DISTILL_2_0: [f32; 8] = [
    0.7581139,
    0.38973665,
    -0.06920993,
    -0.18257928,
    0.7383675,
    0.071695566,
    1.1113329,
    0.09737229,
];
const EMBEDDING_SUM: [f32; 8] = [0.4, 0.3, 0.9, 1.2, 1.4000001, 0.6, 1.7, 1.8000001];

/// The original's `OpData`.
#[derive(Default)]
pub(crate) struct OpData {
    pub(crate) batch_size: usize,
    pub(crate) sequence_size: usize,
    pub(crate) input_ids: Vec<i32>,
    pub(crate) segment_ids: Vec<i32>,
    pub(crate) mask: Vec<i32>,
    pub(crate) segment_embedding: Vec<f32>,
    pub(crate) output: Vec<f32>,
    pub(crate) mask_index: Vec<i32>,
    pub(crate) mask_index_type: i64,
    pub(crate) has_mask: bool,
    pub(crate) has_segment: bool,
    pub(crate) embedding_sum: Vec<f32>,
    pub(crate) position_ids: Vec<i32>,
}

impl OpData {
    /// The data every test shares: the embeddings, gamma and beta of the original's vectors.
    pub(crate) fn new(batch_size: usize, sequence_size: usize) -> OpData {
        OpData {
            batch_size,
            sequence_size,
            segment_embedding: SEGMENT_EMBEDDING.to_vec(),
            mask_index_type: 1,
            has_mask: true,
            has_segment: true,
            ..OpData::default()
        }
    }
}

pub(crate) fn concat(parts: &[&[f32]]) -> Vec<f32> {
    parts.concat()
}

/// The original's `RunTest` on the CPU, in float.
fn run_test(data: &OpData, sum_output: bool, broadcast_position_ids: bool) {
    let (b, s, h) = (data.batch_size, data.sequence_size, HIDDEN_SIZE);
    let ids_dims = [b, s];
    let mut tester = OpTester::with_domain(EMBED_LAYER_NORM, 1, ONNX_DOMAIN_CONTRIB);
    tester.add_input::<i32>(&ids_dims, &data.input_ids);
    if data.has_segment {
        tester.add_input::<i32>(&ids_dims, &data.segment_ids);
    } else {
        tester.add_optional_input_edge::<i32>();
    }
    tester.add_input_initializer::<f32>(&[WORD_EMBEDDING.len() / h, h], &WORD_EMBEDDING, true);
    tester.add_input_initializer::<f32>(
        &[POSITION_EMBEDDING.len() / h, h],
        &POSITION_EMBEDDING,
        true,
    );
    if data.has_segment {
        let rows = data.segment_embedding.len() / h;
        tester.add_input_initializer::<f32>(&[rows, h], &data.segment_embedding, true);
    } else {
        tester.add_optional_input_edge::<f32>();
    }
    tester.add_input_initializer::<f32>(&[h], &GAMMA, true);
    tester.add_input_initializer::<f32>(&[h], &BETA, true);
    tester.add_attribute_float("epsilon", EPSILON);
    if data.has_mask && !data.mask.is_empty() {
        tester.add_input::<i32>(&ids_dims, &data.mask);
    }
    tester.add_output::<f32>(&[b, s, h], &data.output);
    tester.add_attribute_int("mask_index_type", data.mask_index_type);
    if data.mask_index.is_empty() {
        tester.add_optional_output_edge::<i32>();
    } else {
        tester.add_output::<i32>(&[b], &data.mask_index);
    }
    if sum_output {
        tester.add_output::<f32>(&[b, s, h], &data.embedding_sum);
    }
    if !data.position_ids.is_empty() {
        let dims = if broadcast_position_ids { [1, s] } else { ids_dims };
        tester.add_input::<i32>(&dims, &data.position_ids);
    }
    tester.run();
}

pub(crate) fn data_batch1() -> OpData {
    OpData {
        input_ids: vec![1, 3],
        segment_ids: vec![0, 1],
        mask: vec![1, 1],
        output: OUTPUT_SEGMENTED.to_vec(),
        mask_index: vec![2],
        ..OpData::new(1, 2)
    }
}

pub(crate) fn data_batch2(has_mask: bool) -> OpData {
    OpData {
        input_ids: vec![1, 3, 1, 3, 2, 0],
        segment_ids: vec![0, 1, 0, 1, 0, 0],
        mask: if has_mask { vec![1, 1, 1, 1, 1, 0] } else { Vec::new() },
        output: concat(&[&OUTPUT_SEGMENTED, &OUTPUT_SEGMENTED, &OUTPUT_SEGMENTED_2_0]),
        mask_index: if has_mask { vec![2, 2, 1] } else { vec![0, 0, 0] },
        has_mask,
        ..OpData::new(3, 2)
    }
}

/// The data without segments of input ids 1 and 3, as the original's distilled tests give it.
pub(crate) fn distill(batch_size: usize) -> OpData {
    OpData {
        input_ids: [1, 3].repeat(batch_size),
        mask: vec![1; 2 * batch_size],
        output: OUTPUT_DISTILL.repeat(batch_size),
        mask_index: vec![2; batch_size],
        has_segment: false,
        segment_embedding: Vec::new(),
        ..OpData::new(batch_size, 2)
    }
}

fn data_position_ids(diff_order: bool) -> OpData {
    let (position_ids, output) = if diff_order {
        let first: [f32; 4] = [0.6000001, -0.04412003, 0.9184914, -1.0603408];
        (vec![1, 1], concat(&[&first, &OUTPUT_DISTILL[4..]]))
    } else {
        (vec![0, 1], OUTPUT_DISTILL.to_vec())
    };
    OpData { position_ids, output, ..distill(1) }
}

#[test]
fn embed_layer_norm_batch1() {
    run_test(&data_batch1(), false, false);
}

#[test]
fn embed_layer_norm_batch1_position_ids() {
    run_test(&data_position_ids(false), false, false);
}

#[test]
fn embed_layer_norm_batch1_position_ids_diff_order() {
    run_test(&data_position_ids(true), false, false);
}

#[test]
fn embed_layer_norm_batch3_position_ids_broadcast() {
    run_test(&OpData { position_ids: vec![0, 1], ..distill(3) }, false, true);
}

#[test]
fn embed_layer_norm_batch1_embedding_sum() {
    run_test(&OpData { embedding_sum: EMBEDDING_SUM.to_vec(), ..distill(1) }, true, false);
}

/// The original's `EmbedLayerNormBatch1_EmbeddingSum_NoMaskIndex`: no mask, no mask index, mask_index_type 0.
fn no_mask_index() -> OpData {
    OpData {
        mask: Vec::new(),
        mask_index: Vec::new(),
        mask_index_type: 0,
        embedding_sum: EMBEDDING_SUM.to_vec(),
        ..distill(1)
    }
}

#[test]
fn embed_layer_norm_batch1_embedding_sum_no_mask_index() {
    run_test(&no_mask_index(), true, false);
}

#[test]
fn embed_layer_norm_batch1_no_mask_index_no_sum_output() {
    run_test(&no_mask_index(), false, false);
}

#[test]
fn embed_layer_norm_batch2() {
    run_test(&data_batch2(true), false, false);
}

#[test]
fn embed_layer_norm_batch2_no_mask() {
    run_test(&data_batch2(false), false, false);
}

#[test]
fn embed_layer_norm_large_batch_small_hidden_size() {
    run_test(
        &OpData {
            input_ids: vec![1, 3, 1, 3, 2, 0, 1, 3, 2, 0],
            segment_ids: vec![0, 1, 0, 1, 0, 0, 0, 1, 0, 0],
            mask: vec![1, 1, 1, 1, 1, 0, 1, 1, 1, 0],
            output: concat(&[
                &OUTPUT_SEGMENTED,
                &OUTPUT_SEGMENTED,
                &OUTPUT_SEGMENTED_2_0,
                &OUTPUT_SEGMENTED,
                &OUTPUT_SEGMENTED_2_0,
            ]),
            mask_index: vec![2, 2, 1, 2, 1],
            ..OpData::new(5, 2)
        },
        false,
        false,
    );
}

#[test]
fn embed_layer_norm_batch_distill() {
    run_test(
        &OpData {
            input_ids: vec![1, 3, 1, 3, 2, 0],
            mask: vec![1, 1, 1, 1, 1, 0],
            output: concat(&[&OUTPUT_DISTILL, &OUTPUT_DISTILL, &OUTPUT_DISTILL_2_0]),
            mask_index: vec![2, 2, 1],
            ..distill(3)
        },
        false,
        false,
    );
}

/// Negative position ids are refused, not read out of the position embedding.
#[test]
fn embed_layer_norm_negative_position_ids() {
    let (b, s, h) = (1, 2, HIDDEN_SIZE);
    let mut tester = OpTester::with_domain(EMBED_LAYER_NORM, 1, ONNX_DOMAIN_CONTRIB);
    tester.add_input::<i32>(&[b, s], &[1, 3]);
    tester.add_input::<i32>(&[b, s], &[0, 1]);
    tester.add_input_initializer::<f32>(&[6, h], &WORD_EMBEDDING, true);
    tester.add_input_initializer::<f32>(&[3, h], &POSITION_EMBEDDING, true);
    tester.add_input_initializer::<f32>(&[2, h], &SEGMENT_EMBEDDING, true);
    tester.add_input_initializer::<f32>(&[h], &GAMMA, true);
    tester.add_input_initializer::<f32>(&[h], &BETA, true);
    tester.add_attribute_float("epsilon", EPSILON);
    tester.add_optional_input_edge::<i32>();
    tester.add_input::<i32>(&[b, s], &[-5, 1]);
    tester.add_output::<f32>(&[b, s, h], &[0.0; 8]);
    tester.add_output::<i32>(&[b], &[0]);
    tester.run_expect_failure("input index out of range");
}
