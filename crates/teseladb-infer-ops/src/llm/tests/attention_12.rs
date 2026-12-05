// Origin: 4969a6fada62a2d11c86a7b52d25e9a2edba29c07a7131263b735fbb40a3c761
//! Tests of Attention translated from the original's `test/providers/cpu/llm/attention_op_test.cc` (026 T257, FR-117,
//! FR-128), part 12 of 13: each test keeps its name, data and expected values. What stays out is listed in
//! `llm/tests.rs`.

use crate::tests::support::{OpTester, dims};

// AttentionTest.AttentionNoPastKeyValue
#[test]
fn attention_no_past_key_value() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 2;
    let q_sequence_length: i64 = 2;
    let head_size: i64 = 3;
    let kv_sequence_length: i64 = 2;
    let kv_num_heads: i64 = 2;
    let v_head_size: i64 = 3;
    let past_sequence_length: i64 = 0;
    let q: Vec<f32> = vec![
        0.548814, 0.715189, 0.602763, 0.423655, 0.645894, 0.437587, 0.963663, 0.383442, 0.791725,
        0.568045, 0.925597, 0.071036,
    ];
    let k: Vec<f32> = vec![
        0.186193, 0.944372, 0.739551, 0.227415, 0.254356, 0.058029, 0.311796, 0.696343, 0.377752,
        0.024679, 0.06725, 0.679393,
    ];
    let v: Vec<f32> = vec![
        0.07087, 0.292794, 0.152355, 0.131289, 0.604118, 0.382808, 0.967795, 0.546885, 0.274824,
        0.896761, 0.406733, 0.552078,
    ];
    assert_eq!(
        q.len(),
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * head_size as usize
    );
    assert_eq!(
        k.len(),
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    );
    assert_eq!(
        v.len(),
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * v_head_size as usize
    );
    let expected_y: Vec<f32> = vec![
        0.477184, 0.407899, 0.207834, 0.521223, 0.503569, 0.469034, 0.48567, 0.410303, 0.208993,
        0.487087, 0.512371, 0.461486,
    ];
    run_test3_d!(
        batch_size,
        q_num_heads,
        q_sequence_length,
        head_size,
        kv_sequence_length,
        kv_num_heads,
        v_head_size,
        past_sequence_length,
        &q,
        &k,
        &v,
        &[],
        &[],
        &[],
        &[],
        -1,
        -1,
        f32::NAN,
        f32::NAN,
        -1,
        &expected_y,
        &[],
        &[],
        &[]
    );
}

// AttentionTest.AttentionNoPastWithPresentOutput
#[test]
fn attention_no_past_with_present_output() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 2;
    let q_sequence_length: i64 = 2;
    let head_size: i64 = 2;
    let kv_sequence_length: i64 = 2;
    let kv_num_heads: i64 = 2;
    let v_head_size: i64 = 2;
    let past_sequence_length: i64 = 0;
    let q: Vec<f32> = vec![0.5, 0.8, 0.3, 0.9, 0.7, 0.4, 0.6, 0.2];
    let k: Vec<f32> = vec![0.1, 0.7, 0.4, 0.6, 0.8, 0.3, 0.2, 0.9];
    let v: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 0.5, 1.5, 2.5, 3.5];
    let expected_present_key: Vec<f32> = vec![0.1, 0.7, 0.8, 0.3, 0.4, 0.6, 0.2, 0.9];
    let expected_present_value: Vec<f32> = vec![1.0, 2.0, 0.5, 1.5, 3.0, 4.0, 2.5, 3.5];
    assert_eq!(
        q.len(),
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * head_size as usize
    );
    assert_eq!(
        k.len(),
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    );
    assert_eq!(
        v.len(),
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * v_head_size as usize
    );
    let expected_y: Vec<f32> =
        vec![0.747348, 1.747348, 2.731472, 3.731472, 0.720963, 1.720963, 2.755302, 3.755302];
    run_test3_d!(
        batch_size,
        q_num_heads,
        q_sequence_length,
        head_size,
        kv_sequence_length,
        kv_num_heads,
        v_head_size,
        past_sequence_length,
        &q,
        &k,
        &v,
        &[],
        &[],
        &[],
        &[],
        -1,
        -1,
        f32::NAN,
        f32::NAN,
        -1,
        &expected_y,
        &expected_present_key,
        &expected_present_value,
        &[]
    );
}

// AttentionTest.Attention_NonPadKVSeqLen_4D
#[test]
fn attention_non_pad_kv_seq_len_4_d() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![1, 1, 1, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    let q: Vec<f32> = vec![1.0, 1.0];
    let k: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    let v: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 99.0, 99.0, 99.0, 99.0];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[2]);
    let expected_y: Vec<f32> = vec![1.0, 1.0];
    test.add_output_with_tolerance::<f32>(&[1, 1, 1, 2], &expected_y, 0.0, 0.0001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_NonPadKVSeqLen_MultiBatch_4D
#[test]
fn attention_non_pad_kv_seq_len_multi_batch_4_d() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![2, 1, 1, 2];
    let k_shape: Vec<i64> = vec![2, 1, 4, 2];
    let v_shape: Vec<i64> = vec![2, 1, 4, 2];
    let q: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let k: Vec<f32> = vec![1.0; 16];
    let v: Vec<f32> =
        vec![1.0, 1.0, 1.0, 1.0, 99.0, 99.0, 99.0, 99.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 99.0, 99.0];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[2], &[2, 3]);
    let expected_y: Vec<f32> = vec![1.0, 1.0, 2.0, 2.0];
    test.add_output_with_tolerance::<f32>(&[2, 1, 1, 2], &expected_y, 0.0, 0.0001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_NonPadKVSeqLen_AllMasked
#[test]
fn attention_non_pad_kv_seq_len_all_masked() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![1, 1, 1, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    let q: Vec<f32> = vec![1.0, 1.0];
    let k: Vec<f32> = vec![1.0; 8];
    let v: Vec<f32> = vec![1.0e1, 2.0e1, 3.0e1, 4.0e1, 5.0e1, 6.0e1, 7.0e1, 8.0e1];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[0]);
    let expected_y: Vec<f32> = vec![0.0, 0.0];
    test.add_output_with_tolerance::<f32>(&[1, 1, 1, 2], &expected_y, 0.0, 0.001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_NonPadKVSeqLen_NoneMasked
#[test]
fn attention_non_pad_kv_seq_len_none_masked() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![1, 1, 1, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    let q: Vec<f32> = vec![1.0, 1.0];
    let k: Vec<f32> = vec![1.0; 8];
    let v: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[4]);
    let expected_y: Vec<f32> = vec![4.0, 5.0];
    test.add_output_with_tolerance::<f32>(&[1, 1, 1, 2], &expected_y, 0.0, 0.001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_Causal_NonPadKVSeqLen_Decode_BottomRight
#[test]
fn attention_causal_non_pad_kv_seq_len_decode_bottom_right() {
    let mut test = OpTester::with_opset("Attention", 24);
    test.add_attribute_int("is_causal", 1);
    let q_shape: Vec<i64> = vec![2, 1, 1, 2];
    let k_shape: Vec<i64> = vec![2, 1, 4, 2];
    let v_shape: Vec<i64> = vec![2, 1, 4, 2];
    let q: Vec<f32> = vec![1.0; 4];
    let k: Vec<f32> = vec![1.0; 16];
    let v: Vec<f32> = vec![
        1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 1.0e1, 1.0e1, 2.0e1, 2.0e1, 3.0e1, 3.0e1, 4.0e1,
        4.0e1,
    ];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[2], &[4, 2]);
    let expected_y: Vec<f32> = vec![2.5, 2.5, 15.0, 15.0];
    test.add_output_with_tolerance::<f32>(&[2, 1, 1, 2], &expected_y, 0.0, 0.0001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_Causal_NonPadKVSeqLen_SingleQueryKeepsBottomRight_CPU
#[test]
fn attention_causal_non_pad_kv_seq_len_single_query_keeps_bottom_right_cpu() {
    let mut test = OpTester::with_opset("Attention", 24);
    test.add_attribute_int("is_causal", 1);
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let kv_num_heads: i64 = 1;
    let q_sequence_length: i64 = 1;
    let kv_sequence_length: i64 = 6;
    let head_size: i64 = 8;
    let q: Vec<f32> = vec![
        0.0;
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * head_size as usize
    ];
    let k: Vec<f32> = vec![
        0.0;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    ];
    let mut v: Vec<f32> = vec![
        0.0;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    ];
    v[..head_size as usize].fill(1.0);
    test.add_input::<f32>(
        &[
            batch_size as usize,
            q_num_heads as usize,
            q_sequence_length as usize,
            head_size as usize,
        ],
        &q,
    );
    test.add_input::<f32>(
        &[
            batch_size as usize,
            kv_num_heads as usize,
            kv_sequence_length as usize,
            head_size as usize,
        ],
        &k,
    );
    test.add_input::<f32>(
        &[
            batch_size as usize,
            kv_num_heads as usize,
            kv_sequence_length as usize,
            head_size as usize,
        ],
        &v,
    );
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[batch_size as usize], &[kv_sequence_length]);
    let expected_y: Vec<f32> = vec![
        1.0 / kv_sequence_length as f32;
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * head_size as usize
    ];
    test.add_output_with_tolerance::<f32>(
        &[
            batch_size as usize,
            q_num_heads as usize,
            q_sequence_length as usize,
            head_size as usize,
        ],
        &expected_y,
        0.0,
        0.0001f32 as f64,
    );
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_Causal_NonPadKVSeqLen_ContinuedPrefill_BottomRight
#[test]
fn attention_causal_non_pad_kv_seq_len_continued_prefill_bottom_right() {
    let mut test = OpTester::with_opset("Attention", 24);
    test.add_attribute_int("is_causal", 1);
    let q_shape: Vec<i64> = vec![1, 1, 2, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    let q: Vec<f32> = vec![1.0; 4];
    let k: Vec<f32> = vec![1.0; 8];
    let v: Vec<f32> = vec![1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[4]);
    let expected_y: Vec<f32> = vec![2.0, 2.0, 2.5, 2.5];
    test.add_output_with_tolerance::<f32>(&[1, 1, 2, 2], &expected_y, 0.0, 0.0001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_Causal_BoolMask_FullyMaskedRow_Zero
#[test]
fn attention_causal_bool_mask_fully_masked_row_zero() {
    let mut test = OpTester::with_opset("Attention", 24);
    test.add_attribute_int("is_causal", 1);
    let q_shape: Vec<i64> = vec![1, 1, 2, 2];
    let k_shape: Vec<i64> = vec![1, 1, 2, 2];
    let v_shape: Vec<i64> = vec![1, 1, 2, 2];
    let q: Vec<f32> = vec![1.0; 4];
    let k: Vec<f32> = vec![1.0; 4];
    let v: Vec<f32> = vec![5.0, 7.0, 9.0, 11.0];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_input::<bool>(&[2, 2], &[true, false, false, false]);
    let expected_y: Vec<f32> = vec![5.0, 7.0, 0.0, 0.0];
    test.add_output_with_tolerance::<f32>(&[1, 1, 2, 2], &expected_y, 0.0, 0.0001f32 as f64);
    test.run();
}

// AttentionTest.Attention_Causal_NonPadKVSeqLen_StructuralEmptyRow_Zero
#[test]
fn attention_causal_non_pad_kv_seq_len_structural_empty_row_zero() {
    let mut test = OpTester::with_opset("Attention", 24);
    test.add_attribute_int("is_causal", 1);
    let q_shape: Vec<i64> = vec![1, 1, 4, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    let q: Vec<f32> = vec![1.0; 8];
    let k: Vec<f32> = vec![1.0; 8];
    let v: Vec<f32> = vec![5.0, 7.0, 9.0, 11.0, 0.0, 0.0, 0.0, 0.0];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[2]);
    let expected_y: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 5.0, 7.0, 7.0, 9.0];
    test.add_output_with_tolerance::<f32>(&[1, 1, 4, 2], &expected_y, 0.0, 0.0001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_NonPadKVSeqLen_NegativeValue
#[test]
fn attention_non_pad_kv_seq_len_negative_value() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![1, 1, 1, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    test.add_input::<f32>(&dims(&q_shape), &[1.0, 1.0]);
    test.add_input::<f32>(&dims(&k_shape), &[1.0; 8]);
    test.add_input::<f32>(&dims(&v_shape), &[1.0; 8]);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[-1]);
    test.add_output::<f32>(&[1, 1, 1, 2], &[0.0, 0.0]);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run_expect_failure("nonpad_kv_seqlen[0] = -1 is out of range");
}

// AttentionTest.Attention_NonPadKVSeqLen_ExceedsTotalSeqLen
#[test]
fn attention_non_pad_kv_seq_len_exceeds_total_seq_len() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![1, 1, 1, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    test.add_input::<f32>(&dims(&q_shape), &[1.0, 1.0]);
    test.add_input::<f32>(&dims(&k_shape), &[1.0; 8]);
    test.add_input::<f32>(&dims(&v_shape), &[1.0; 8]);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[5]);
    test.add_output::<f32>(&[1, 1, 1, 2], &[0.0, 0.0]);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run_expect_failure("nonpad_kv_seqlen[0] = 5 is out of range");
}

// AttentionTest.Attention_NonPadKVSeqLen_MultiBatchOneBad_Rejected_CPU
#[test]
fn attention_non_pad_kv_seq_len_multi_batch_one_bad_rejected_cpu() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![2, 1, 1, 2];
    let k_shape: Vec<i64> = vec![2, 1, 4, 2];
    let v_shape: Vec<i64> = vec![2, 1, 4, 2];
    test.add_input::<f32>(&dims(&q_shape), &[1.0; 4]);
    test.add_input::<f32>(&dims(&k_shape), &[1.0; 16]);
    test.add_input::<f32>(&dims(&v_shape), &[1.0; 16]);
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[2], &[0, -3]);
    test.add_output::<f32>(&[2, 1, 1, 2], &[0.0; 4]);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run_expect_failure("nonpad_kv_seqlen[1] = -3 is out of range");
}

// AttentionTest.Attention_NonPadKVSeqLen_WithBoolAttnMask
#[test]
fn attention_non_pad_kv_seq_len_with_bool_attn_mask() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![1, 1, 1, 2];
    let k_shape: Vec<i64> = vec![1, 1, 4, 2];
    let v_shape: Vec<i64> = vec![1, 1, 4, 2];
    let q: Vec<f32> = vec![1.0, 1.0];
    let k: Vec<f32> = vec![1.0; 8];
    let v: Vec<f32> = vec![1.0e1, 2.0e1, 3.0e1, 4.0e1, 5.0e1, 6.0e1, 7.0e1, 8.0e1];
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_input::<bool>(&[1, 4], &[true, false, true, true]);
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[1], &[3]);
    let expected_y: Vec<f32> = vec![3.0e1, 4.0e1];
    test.add_output_with_tolerance::<f32>(&[1, 1, 1, 2], &expected_y, 0.0, 0.001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_NonPadKVSeqLen_WithFloatAttnMask_MultiBatch
#[test]
fn attention_non_pad_kv_seq_len_with_float_attn_mask_multi_batch() {
    let mut test = OpTester::with_opset("Attention", 24);
    let q_shape: Vec<i64> = vec![2, 1, 1, 2];
    let k_shape: Vec<i64> = vec![2, 1, 4, 2];
    let v_shape: Vec<i64> = vec![2, 1, 4, 2];
    let q: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let k: Vec<f32> = vec![1.0; 16];
    let v: Vec<f32> =
        vec![1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 99.0, 99.0, 5.0, 5.0, 6.0, 6.0, 99.0, 99.0, 99.0, 99.0];
    let neg_inf: f32 = -f32::INFINITY;
    test.add_input::<f32>(&dims(&q_shape), &q);
    test.add_input::<f32>(&dims(&k_shape), &k);
    test.add_input::<f32>(&dims(&v_shape), &v);
    test.add_input::<f32>(&[1, 4], &[0.0, neg_inf, 0.0, 0.0]);
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[2], &[3, 2]);
    let expected_y: Vec<f32> = vec![2.0, 2.0, 5.0, 5.0];
    test.add_output_with_tolerance::<f32>(&[2, 1, 1, 2], &expected_y, 0.0, 0.001f32 as f64);
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention4DSoftCapOutputQkRawLogits
#[test]
fn attention4_d_soft_cap_output_qk_raw_logits() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 2;
    let q_sequence_length: i64 = 2;
    let head_size: i64 = 4;
    let kv_sequence_length: i64 = 3;
    let kv_num_heads: i64 = 2;
    let v_head_size: i64 = 6;
    let past_sequence_length: i64 = 0;
    let total_sequence_length: i64 = past_sequence_length + kv_sequence_length;
    let q: Vec<f32> = vec![
        1.0;
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * head_size as usize
    ];
    let k: Vec<f32> = vec![
        1.0;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    ];
    let mut v: Vec<f32> = vec![
        0.0;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * v_head_size as usize
    ];
    for n in 0..kv_num_heads as usize {
        for s in 0..kv_sequence_length as usize {
            let val: f32 = (s + 1) as f32 * 0.1;
            for h in 0..v_head_size as usize {
                v[(n * kv_sequence_length as usize + s) * v_head_size as usize + h] = val;
            }
        }
    }
    let expected_qk: Vec<f32> = vec![
        2.0;
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * total_sequence_length as usize
    ];
    let ys: Vec<f32> = vec![
        0.2;
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * v_head_size as usize
    ];
    run_test4_d!(
        batch_size,
        q_num_heads,
        q_sequence_length,
        head_size,
        kv_sequence_length,
        kv_num_heads,
        v_head_size,
        past_sequence_length,
        &q,
        &k,
        &v,
        &[],
        &[],
        &[],
        &[],
        -1,
        0,
        f32::NAN,
        1.0,
        -1,
        &ys,
        &k,
        &v,
        &expected_qk
    );
}

// AttentionTest.Attention4DCausalSingleQueryCrossAttentionUpperLeft
#[test]
fn attention4_d_causal_single_query_cross_attention_upper_left() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let q_sequence_length: i64 = 1;
    let head_size: i64 = 8;
    let kv_sequence_length: i64 = 6;
    let kv_num_heads: i64 = 1;
    let v_head_size: i64 = 8;
    let past_sequence_length: i64 = 0;
    let q: Vec<f32> = vec![
        0.0;
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * head_size as usize
    ];
    let k: Vec<f32> = vec![
        0.0;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    ];
    let mut v: Vec<f32> = vec![
        0.0;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * v_head_size as usize
    ];
    for value in v.iter_mut().take(v_head_size as usize) {
        *value = 1.0;
    }
    let y: Vec<f32> = vec![
        1.0;
        batch_size as usize
            * q_num_heads as usize
            * q_sequence_length as usize
            * v_head_size as usize
    ];
    run_test4_d!(
        batch_size,
        q_num_heads,
        q_sequence_length,
        head_size,
        kv_sequence_length,
        kv_num_heads,
        v_head_size,
        past_sequence_length,
        &q,
        &k,
        &v,
        &[],
        &[],
        &[],
        &[],
        1,
        -1,
        f32::NAN,
        f32::NAN,
        -1,
        &y,
        &[],
        &[],
        &[]
    );
}

// AttentionTest.Attention4DCausalCrossAttentionUpperLeft
#[test]
fn attention4_d_causal_cross_attention_upper_left() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let q_sequence_length: i64 = 3;
    let head_size: i64 = 4;
    let kv_sequence_length: i64 = 5;
    let kv_num_heads: i64 = 1;
    let v_head_size: i64 = 4;
    let past_sequence_length: i64 = 0;
    let q: Vec<f32> = vec![1.0, 0.5, 0.3, 0.2, 0.4, 0.8, 0.1, 0.6, 0.7, 0.3, 0.9, 0.5];
    let k: Vec<f32> = vec![
        0.2, 0.4, 0.6, 0.8, 0.1, 0.3, 0.5, 0.7, 0.9, 0.1, 0.2, 0.3, 0.5, 0.6, 0.7, 0.8, 0.3, 0.2,
        0.1, 0.4,
    ];
    let v: Vec<f32> = vec![
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.5, 0.5,
        0.5, 0.5,
    ];
    let y: Vec<f32> =
        vec![1.0, 0.0, 0.0, 0.0, 0.523732, 0.476268, 0.0, 0.0, 0.358777, 0.318207, 0.323016, 0.0];
    assert_eq!(q.len(), (batch_size * q_num_heads * q_sequence_length * head_size) as usize);
    assert_eq!(k.len(), (batch_size * kv_num_heads * kv_sequence_length * head_size) as usize);
    assert_eq!(v.len(), (batch_size * kv_num_heads * kv_sequence_length * v_head_size) as usize);
    assert_eq!(y.len(), (batch_size * q_num_heads * q_sequence_length * v_head_size) as usize);
    run_test4_d!(
        batch_size,
        q_num_heads,
        q_sequence_length,
        head_size,
        kv_sequence_length,
        kv_num_heads,
        v_head_size,
        past_sequence_length,
        &q,
        &k,
        &v,
        &[],
        &[],
        &[],
        &[],
        1,
        -1,
        f32::NAN,
        f32::NAN,
        -1,
        &y,
        &[],
        &[],
        &[]
    );
}
