// Origin: 24d0850f75d29b9f3406734890bc05d14c300d19bac6c775c0d27d41b23e8eed
//! Tests of RotaryEmbedding translated from the original's `test/providers/cpu/llm/rotary_embedding_op_test.cc` (026
//! T257, FR-117, FR-128), part 3 of 3: each test keeps its name, data and expected values. What stays out is listed in
//! `llm/tests.rs`.
//! `RotaryEmbedding_RejectsTotalElementsOverflow` is written by hand: the original calls its
//! `RunRotaryEmbedding<float>` directly.

use teseladb_infer_math::parallel::CallingThread;
use teseladb_infer_math::platform::FloatKernel;

use crate::llm::rotary_embedding::{PositionIdsFormat, RotaryParameters, run_rotary_embedding};
use crate::tests::support::OpTester;

// RotaryEmbeddingTest.RotaryEmbedding_RejectsCosCacheWidthMismatch
#[test]
fn rotary_embedding_rejects_cos_cache_width_mismatch() {
    let batch_size: i64 = 1;
    let sequence_length: i64 = 1;
    let hidden_size: i64 = 64;
    let half_rotary_dim: i64 = 64;
    let max_sequence_length: i64 = 2;
    let mut test = OpTester::with_opset("RotaryEmbedding", 23);
    test.add_attribute_int("interleaved", 0);
    test.add_attribute_int("num_heads", 1);
    test.add_input::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![42.0; hidden_size as usize],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, half_rotary_dim as usize],
        &vec![0.0; max_sequence_length as usize * half_rotary_dim as usize],
    );
    test.add_input::<f32>(
        &[max_sequence_length as usize, half_rotary_dim as usize],
        &vec![1.0; max_sequence_length as usize * half_rotary_dim as usize],
    );
    test.add_input::<i64>(&[batch_size as usize, sequence_length as usize], &[0]);
    test.add_output::<f32>(
        &[batch_size as usize, sequence_length as usize, hidden_size as usize],
        &vec![0.0; hidden_size as usize],
    );
    test.run_expect_failure(
        "Input 'cos_cache' dimension 1 should be same as head_size / 2 or rotary_embedding_dim / 2",
    );
}

// RotaryEmbeddingTest.RotaryEmbedding_RejectsTotalElementsOverflow
// Written by hand: the original calls its `RunRotaryEmbedding<float>` directly with parameters whose product of
// batch, sequence and heads overflows the offsets.
#[test]
fn rotary_embedding_rejects_total_elements_overflow() {
    let max_int = i32::MAX as usize;
    let (batch_size, sequence_length, num_heads, max_sequence_length) = if usize::BITS <= 32 {
        // On narrow ptrdiff_t platforms, kMaxInt * kMaxInt would overflow earlier when validating the position_ids
        // element count: floor(sqrt(INT_MAX)) for batch and sequence, and num_heads triggers the later
        // total_elements overflow.
        (46340, 46340, 2, 46340)
    } else {
        // On wide ptrdiff_t platforms batch_size * sequence_length still fits, and the extra num_heads factor
        // overflows total_elements.
        (max_int, max_int, 3, max_int)
    };
    let parameters = RotaryParameters {
        batch_size,
        sequence_length,
        num_heads,
        max_sequence_length,
        head_size: 4,
        head_stride: 4,
        seq_stride: 8,
        batch_stride: 8,
        position_ids_format: PositionIdsFormat::None,
        rotary_embedding_dim: 4,
    };
    let position_ids: [i64; 1] = [0];
    let status = run_rotary_embedding(
        (FloatKernel::detect(), &CallingThread),
        &parameters,
        &[],
        &position_ids,
        &[],
        &[],
        &mut [],
        false,
    );
    let error = status.expect_err("the parameters overflow total_elements");
    assert!(error.to_string().contains("total_elements overflows ptrdiff_t"), "{error}");
}
