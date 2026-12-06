// Origin: 85ad723c7f420768f39853380ffa02e1290cca20a2647dd7deb44892716b8ab5
//! The original's tests of `test/contrib_ops/qembed_layer_norm_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QParams, QuantType, quantize_linear_params};
use crate::tests::support::OpTester;

use crate::contrib::encoder::embed_layer_norm_tests::{
    BETA, EPSILON, GAMMA, HIDDEN_SIZE, OUTPUT_DISTILL, OUTPUT_DISTILL_2_0, OUTPUT_SEGMENTED,
    OUTPUT_SEGMENTED_2_0, OpData, POSITION_EMBEDDING, WORD_EMBEDDING, concat, data_batch1,
    data_batch2, distill,
};

/// The original's `RunTest` of the quantized operator: the embeddings, gamma and beta quantized to `W` over their range
/// with zero, each a weight with its scale and zero point; the output compared within `accuracy_threshold`.
fn run_test<W: QuantType>(data: &OpData, accuracy_threshold: f32) {
    run_test_masked::<W>(data, accuracy_threshold, ALL_SEGMENT_INPUTS);
}

/// The original's segment input bits of `RunTest` since its fix between 1.29.0 and 1.31.1 (026 T338).
const SEGMENT_IDS: u8 = 1 << 0;
const SEGMENT_EMBEDDING: u8 = 1 << 1;
const SEGMENT_EMBEDDING_SCALE: u8 = 1 << 2;
const SEGMENT_EMBEDDING_ZERO_POINT: u8 = 1 << 3;
const ALL_SEGMENT_INPUTS: u8 = 0x0F;

/// `run_test` with only the segment inputs of `segment_inputs_mask` given; a partial group must be refused.
fn run_test_masked<W: QuantType>(data: &OpData, accuracy_threshold: f32, segment_inputs_mask: u8) {
    let mut tester = tester_masked::<W>(data, accuracy_threshold, segment_inputs_mask);
    if segment_inputs_mask == 0 || segment_inputs_mask == ALL_SEGMENT_INPUTS {
        tester.run();
    } else {
        tester.run_expect_failure("must either all be provided or all be omitted");
    }
}

/// The tester of `run_test_masked`, before it runs.
fn tester_masked<W: QuantType>(
    data: &OpData,
    accuracy_threshold: f32,
    segment_inputs_mask: u8,
) -> OpTester {
    let given = |bit: u8| data.has_segment && segment_inputs_mask & bit != 0;
    let (b, s, h) = (data.batch_size, data.sequence_size, HIDDEN_SIZE);
    let ids_dims = [b, s];
    let (word, word_params) = quantize_linear_params::<W>(&WORD_EMBEDDING);
    let (position, position_params) = quantize_linear_params::<W>(&POSITION_EMBEDDING);
    let (segment, segment_params) = if data.has_segment {
        quantize_linear_params::<W>(&data.segment_embedding)
    } else {
        (Vec::new(), QParams { scale: 0.0, zero_point: W::default() })
    };
    let (gamma, gamma_params) = quantize_linear_params::<W>(&GAMMA);
    let (beta, beta_params) = quantize_linear_params::<W>(&BETA);
    let mut tester = OpTester::with_domain("QEmbedLayerNormalization", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_input::<i32>(&ids_dims, &data.input_ids);
    if given(SEGMENT_IDS) {
        tester.add_input::<i32>(&ids_dims, &data.segment_ids);
    } else {
        tester.add_optional_input_edge::<i32>();
    }
    tester.add_input_initializer::<W>(&[WORD_EMBEDDING.len() / h, h], &word, true);
    tester.add_input_initializer::<W>(&[POSITION_EMBEDDING.len() / h, h], &position, true);
    if given(SEGMENT_EMBEDDING) {
        tester.add_input_initializer::<W>(&[data.segment_embedding.len() / h, h], &segment, true);
    } else {
        tester.add_optional_input_edge::<W>();
    }
    tester.add_input_initializer::<W>(&[h], &gamma, true);
    tester.add_input_initializer::<W>(&[h], &beta, true);
    if data.has_mask {
        tester.add_input::<i32>(&ids_dims, &data.mask);
    } else {
        tester.add_optional_input_edge::<i32>();
    }
    tester.add_input_initializer::<f32>(&[], &[word_params.scale], true);
    tester.add_input_initializer::<f32>(&[], &[position_params.scale], true);
    if given(SEGMENT_EMBEDDING_SCALE) {
        tester.add_input_initializer::<f32>(&[], &[segment_params.scale], true);
    } else {
        tester.add_optional_input_edge::<f32>();
    }
    tester.add_input_initializer::<f32>(&[], &[gamma_params.scale], true);
    tester.add_input_initializer::<f32>(&[], &[beta_params.scale], true);
    tester.add_input_initializer::<W>(&[], &[word_params.zero_point], true);
    tester.add_input_initializer::<W>(&[], &[position_params.zero_point], true);
    if given(SEGMENT_EMBEDDING_ZERO_POINT) {
        tester.add_input_initializer::<W>(&[], &[segment_params.zero_point], true);
    } else {
        tester.add_optional_input_edge::<W>();
    }
    tester.add_input_initializer::<W>(&[], &[gamma_params.zero_point], true);
    tester.add_input_initializer::<W>(&[], &[beta_params.zero_point], true);
    tester.add_output::<f32>(&[b, s, h], &data.output);
    tester.add_output::<i32>(&[b], &data.mask_index);
    tester.set_output_abs_err(f64::from(accuracy_threshold));
    tester.add_attribute_float("epsilon", EPSILON);
    tester
}

// QEmbedLayerNormTest.PartialSegmentInputsRejected (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn partial_segment_inputs_rejected() {
    let data = data_batch1();
    assert!(data.has_segment);
    for segment_inputs_mask in 1..ALL_SEGMENT_INPUTS {
        run_test_masked::<i8>(&data, ACCURACY_THRESHOLD, segment_inputs_mask);
    }
}

// The schema's half of the same fix: the type inference of the node refuses a partial segment group before any kernel
// runs.
#[test]
fn partial_segment_inputs_rejected_by_inference() {
    let data = data_batch1();
    for segment_inputs_mask in 1..ALL_SEGMENT_INPUTS {
        let tester = tester_masked::<i8>(&data, ACCURACY_THRESHOLD, segment_inputs_mask);
        let failure = tester.schema_failure().unwrap_or_default();
        assert!(
            failure.contains("must either all be provided or all be omitted"),
            "mask {segment_inputs_mask}: {failure}"
        );
    }
    assert_eq!(
        tester_masked::<i8>(&data, ACCURACY_THRESHOLD, ALL_SEGMENT_INPUTS).schema_failure(),
        None
    );
}

/// The original's default `accuracy_threshold`.
const ACCURACY_THRESHOLD: f32 = 0.25;

/// The data of `EmbedLayerNormLargeBatchSmallHiddenSize`.
fn large_batch_small_hidden_size() -> OpData {
    OpData {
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
    }
}

/// The data of `EmbedLayerNormBatch_Distill`.
fn batch_distill() -> OpData {
    OpData {
        input_ids: vec![1, 3, 1, 3, 2, 0],
        mask: vec![1, 1, 1, 1, 1, 0],
        output: concat(&[&OUTPUT_DISTILL, &OUTPUT_DISTILL, &OUTPUT_DISTILL_2_0]),
        mask_index: vec![2, 2, 1],
        ..distill(3)
    }
}

// QEmbedLayerNormTest.EmbedLayerNormBatch1
#[test]
fn embed_layer_norm_batch1() {
    run_test::<i8>(&data_batch1(), ACCURACY_THRESHOLD);
    run_test::<u8>(&data_batch1(), ACCURACY_THRESHOLD);
}

// QEmbedLayerNormTest.EmbedLayerNormBatch1_Float16: the original passes `use_float16 = true` as the accuracy threshold,
// which C++ converts to 1.0, and runs the same 8-bit operator.
#[test]
fn embed_layer_norm_batch1_float16() {
    run_test::<i8>(&data_batch1(), 1.0);
    run_test::<u8>(&data_batch1(), 1.0);
}

// QEmbedLayerNormTest.EmbedLayerNormBatch2
#[test]
fn embed_layer_norm_batch2() {
    run_test::<i8>(&data_batch2(true), ACCURACY_THRESHOLD);
    run_test::<u8>(&data_batch2(true), ACCURACY_THRESHOLD);
}

// QEmbedLayerNormTest.EmbedLayerNormBatch2_NoMask
#[test]
fn embed_layer_norm_batch2_no_mask() {
    run_test::<i8>(&data_batch2(false), ACCURACY_THRESHOLD);
    run_test::<u8>(&data_batch2(false), ACCURACY_THRESHOLD);
}

// QEmbedLayerNormTest.EmbedLayerNormLargeBatchSmallHiddenSize
#[test]
fn embed_layer_norm_large_batch_small_hidden_size() {
    run_test::<i8>(&large_batch_small_hidden_size(), ACCURACY_THRESHOLD);
    run_test::<u8>(&large_batch_small_hidden_size(), ACCURACY_THRESHOLD);
}

// QEmbedLayerNormTest.EmbedLayerNormBatch_Distill
#[test]
fn embed_layer_norm_batch_distill() {
    run_test::<i8>(&batch_distill(), ACCURACY_THRESHOLD);
    run_test::<u8>(&batch_distill(), ACCURACY_THRESHOLD);
}
