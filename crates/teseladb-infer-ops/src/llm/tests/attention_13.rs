// Origin: 4969a6fada62a2d11c86a7b52d25e9a2edba29c07a7131263b735fbb40a3c761
//! Tests of Attention translated from the original's `test/providers/cpu/llm/attention_op_test.cc` (026 T257, FR-117,
//! FR-128), part 13 of 13: each test keeps its name, data and expected values. What stays out is listed in
//! `llm/tests.rs`.

use crate::tests::support::{OpTester, dims};

// AttentionTest.Attention4DCausalCrossAttentionUpperLeftSmallHead
#[test]
fn attention4_d_causal_cross_attention_upper_left_small_head() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let q_sequence_length: i64 = 3;
    let head_size: i64 = 8;
    let kv_sequence_length: i64 = 5;
    let kv_num_heads: i64 = 1;
    let v_head_size: i64 = 8;
    let past_sequence_length: i64 = 0;
    let q: Vec<f32> = vec![
        1.0, 0.5, 0.3, 0.2, 0.8, 0.4, 0.6, 0.1, 0.4, 0.8, 0.1, 0.6, 0.3, 0.7, 0.2, 0.9, 0.7, 0.3,
        0.9, 0.5, 0.1, 0.6, 0.4, 0.8,
    ];
    let k: Vec<f32> = vec![
        0.2, 0.4, 0.6, 0.8, 0.1, 0.3, 0.5, 0.7, 0.1, 0.3, 0.5, 0.7, 0.9, 0.2, 0.4, 0.6, 0.9, 0.1,
        0.2, 0.3, 0.4, 0.8, 0.7, 0.5, 0.5, 0.6, 0.7, 0.8, 0.2, 0.4, 0.3, 0.1, 0.3, 0.2, 0.1, 0.4,
        0.6, 0.5, 0.8, 0.9,
    ];
    let v: Vec<f32> = vec![
        1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        1.0, 0.0, 0.0, 0.0,
    ];
    let y: Vec<f32> = vec![
        1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.511488, 0.488512, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        0.344711, 0.305668, 0.349621, 0.0, 0.0, 0.0, 0.0, 0.0,
    ];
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

// AttentionTest.Attention4DCausalDecodeWithPastLowerRight
#[test]
fn attention4_d_causal_decode_with_past_lower_right() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let q_sequence_length: i64 = 1;
    let head_size: i64 = 4;
    let kv_sequence_length: i64 = 1;
    let kv_num_heads: i64 = 1;
    let v_head_size: i64 = 4;
    let past_sequence_length: i64 = 4;
    let q: Vec<f32> = vec![0.7, 0.3, 0.9, 0.5];
    let k: Vec<f32> = vec![0.3, 0.2, 0.1, 0.4];
    let v: Vec<f32> = vec![0.5, 0.5, 0.5, 0.5];
    let past_key: Vec<f32> =
        vec![0.2, 0.4, 0.6, 0.8, 0.1, 0.3, 0.5, 0.7, 0.9, 0.1, 0.2, 0.3, 0.5, 0.6, 0.7, 0.8];
    let past_value: Vec<f32> =
        vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
    let y: Vec<f32> = vec![0.289363, 0.265357, 0.268203, 0.331229];
    let present_key: Vec<f32> = vec![
        0.2, 0.4, 0.6, 0.8, 0.1, 0.3, 0.5, 0.7, 0.9, 0.1, 0.2, 0.3, 0.5, 0.6, 0.7, 0.8, 0.3, 0.2,
        0.1, 0.4,
    ];
    let present_value: Vec<f32> = vec![
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.5, 0.5,
        0.5, 0.5,
    ];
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
        &past_key,
        &past_value,
        1,
        -1,
        f32::NAN,
        f32::NAN,
        -1,
        &y,
        &present_key,
        &present_value,
        &[]
    );
}

// AttentionTest.Attention4DCausalSquareNoPast
#[test]
fn attention4_d_causal_square_no_past() {
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let q_sequence_length: i64 = 4;
    let head_size: i64 = 4;
    let kv_sequence_length: i64 = 4;
    let kv_num_heads: i64 = 1;
    let v_head_size: i64 = 4;
    let past_sequence_length: i64 = 0;
    let q: Vec<f32> =
        vec![1.0, 0.5, 0.3, 0.2, 0.4, 0.8, 0.1, 0.6, 0.7, 0.3, 0.9, 0.5, 0.2, 0.6, 0.4, 0.8];
    let k: Vec<f32> =
        vec![0.2, 0.4, 0.6, 0.8, 0.1, 0.3, 0.5, 0.7, 0.9, 0.1, 0.2, 0.3, 0.5, 0.6, 0.7, 0.8];
    let v: Vec<f32> =
        vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
    let y: Vec<f32> = vec![
        1.0, 0.0, 0.0, 0.0, 0.523732, 0.476268, 0.0, 0.0, 0.358777, 0.318207, 0.323016, 0.0,
        0.265821, 0.240525, 0.196925, 0.29673,
    ];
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

// AttentionTest.Attention_Unfused_Softcap_NegInfMask_PoisonV_CPU
#[test]
fn attention_unfused_softcap_neg_inf_mask_poison_v_cpu() {
    let mut test = OpTester::with_opset("Attention", 24);
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 4;
    let kv_num_heads: i64 = 2;
    let q_sequence_length: i64 = 1;
    let kv_sequence_length: i64 = 3;
    let head_size: i64 = 64;
    test.add_attribute_int("kv_num_heads", kv_num_heads);
    test.add_attribute_int("q_num_heads", q_num_heads);
    test.add_attribute_float("softcap", 1.0);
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
        0.2;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    ];
    for n in 0..kv_num_heads as usize {
        for h in 0..head_size as usize {
            v[(n * kv_sequence_length as usize + 1) * head_size as usize + h] = 1.0e3;
        }
    }
    let neg_inf: f32 = -f32::INFINITY;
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
    test.add_input::<f32>(
        &[q_sequence_length as usize, kv_sequence_length as usize],
        &[0.0, neg_inf, 0.0],
    );
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    let expected_y: Vec<f32> = vec![
        0.2;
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
        0.01f32 as f64,
    );
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run();
}

// AttentionTest.Attention_QkMatmulOutputMode_PostSoftCap_WithSoftcap_CPU
#[test]
fn attention_qk_matmul_output_mode_post_soft_cap_with_softcap_cpu() {
    let mut test = OpTester::with_opset("Attention", 24);
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let kv_num_heads: i64 = 1;
    let q_sequence_length: i64 = 1;
    let kv_sequence_length: i64 = 2;
    let head_size: i64 = 4;
    let softcap: f32 = 1.0;
    test.add_attribute_int("kv_num_heads", kv_num_heads);
    test.add_attribute_int("q_num_heads", q_num_heads);
    test.add_attribute_float("softcap", softcap);
    test.add_attribute_int("qk_matmul_output_mode", 1);
    let q: Vec<f32> = vec![1.0, 0.0, 0.0, 0.0];
    let k: Vec<f32> = vec![1.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0];
    let v: Vec<f32> = vec![0.5, 0.5, 0.5, 0.5, 1.0e2, 1.0e2, 1.0e2, 1.0e2];
    let neg_inf: f32 = -f32::INFINITY;
    let attn_mask: Vec<f32> = vec![0.0, neg_inf];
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
    test.add_input::<f32>(&[q_sequence_length as usize, kv_sequence_length as usize], &attn_mask);
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    let expected_y: Vec<f32> = vec![0.5, 0.5, 0.5, 0.5];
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
    let expected_qk: Vec<f32> = vec![f32::tanh(0.5), f32::tanh(1.0)];
    test.add_output_with_tolerance::<f32>(
        &[
            batch_size as usize,
            q_num_heads as usize,
            q_sequence_length as usize,
            kv_sequence_length as usize,
        ],
        &expected_qk,
        0.0,
        1.0e-5f32 as f64,
    );
    test.run();
}

// AttentionTest.Attention_NonPadKVSeqLen_WithSoftcap_NoLeakage_CPU
#[test]
fn attention_non_pad_kv_seq_len_with_softcap_no_leakage_cpu() {
    let mut test = OpTester::with_opset("Attention", 24);
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let kv_num_heads: i64 = 1;
    let q_sequence_length: i64 = 1;
    let kv_sequence_length: i64 = 4;
    let head_size: i64 = 2;
    let valid_kv_len: i64 = 2;
    test.add_attribute_int("kv_num_heads", kv_num_heads);
    test.add_attribute_int("q_num_heads", q_num_heads);
    test.add_attribute_float("softcap", 1.0);
    let q: Vec<f32> = vec![1.0, 1.0];
    let k: Vec<f32> = vec![
        1.0;
        batch_size as usize
            * kv_num_heads as usize
            * kv_sequence_length as usize
            * head_size as usize
    ];
    let v: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0e3, 1.0e3, 1.0e3, 1.0e3];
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
    test.add_input::<i64>(&[batch_size as usize], &[valid_kv_len]);
    let expected_y: Vec<f32> = vec![1.0, 1.0];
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

// AttentionTest.Attention_QkMatmulOutputMode_PostMaskBias_WithSoftcapAndNonpad_CPU
#[test]
fn attention_qk_matmul_output_mode_post_mask_bias_with_softcap_and_nonpad_cpu() {
    let mut test = OpTester::with_opset("Attention", 24);
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 1;
    let kv_num_heads: i64 = 1;
    let q_sequence_length: i64 = 1;
    let kv_sequence_length: i64 = 4;
    let head_size: i64 = 4;
    let valid_kv_len: i64 = 2;
    let softcap: f32 = 1.0;
    test.add_attribute_int("kv_num_heads", kv_num_heads);
    test.add_attribute_int("q_num_heads", q_num_heads);
    test.add_attribute_float("softcap", softcap);
    test.add_attribute_int("qk_matmul_output_mode", 2);
    let q: Vec<f32> = vec![1.0, 0.0, 0.0, 0.0];
    let k: Vec<f32> =
        vec![1.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    let v: Vec<f32> = vec![
        1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0e3, 1.0e3, 1.0e3, 1.0e3, 1.0e3, 1.0e3, 1.0e3,
        1.0e3,
    ];
    let large_neg: f32 = -1.0e9;
    let attn_mask: Vec<f32> = vec![0.0, large_neg, 0.0, 0.0];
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
    test.add_input::<f32>(&[q_sequence_length as usize, kv_sequence_length as usize], &attn_mask);
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_input::<i64>(&[batch_size as usize], &[valid_kv_len]);
    let expected_y: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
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
    let expected_qk: Vec<f32> =
        vec![f32::tanh(0.5), f32::tanh(1.0) + large_neg, f32::MIN, f32::MIN];
    test.add_output_with_tolerance::<f32>(
        &[
            batch_size as usize,
            q_num_heads as usize,
            q_sequence_length as usize,
            kv_sequence_length as usize,
        ],
        &expected_qk,
        0.0001f32 as f64,
        1.0e-5f32 as f64,
    );
    test.run();
}

// AttentionTest.Attention3DInconsistentHeadSizeInK
#[test]
fn attention3_d_inconsistent_head_size_in_k() {
    let mut test = OpTester::with_opset("Attention", 23);
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 2;
    let kv_num_heads: i64 = 2;
    let head_size: i64 = 8;
    let v_head_size: i64 = 8;
    let q_seq: i64 = 2;
    let kv_seq: i64 = 3;
    let q_shape: Vec<i64> = vec![batch_size, q_seq, q_num_heads * head_size];
    let k_shape: Vec<i64> = vec![batch_size, kv_seq, kv_num_heads * head_size / 2];
    let v_shape: Vec<i64> = vec![batch_size, kv_seq, kv_num_heads * v_head_size];
    test.add_attribute_int("kv_num_heads", kv_num_heads);
    test.add_attribute_int("q_num_heads", q_num_heads);
    test.add_input::<f32>(
        &dims(&q_shape),
        &vec![
            1.0;
            batch_size as usize * q_seq as usize * q_num_heads as usize * head_size as usize
        ],
    );
    test.add_input::<f32>(
        &dims(&k_shape),
        &vec![
            1.0;
            batch_size as usize
                * kv_seq as usize
                * (kv_num_heads as usize * head_size as usize / 2)
        ],
    );
    test.add_input::<f32>(
        &dims(&v_shape),
        &vec![
            1.0;
            batch_size as usize * kv_seq as usize * kv_num_heads as usize * v_head_size as usize
        ],
    );
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_output::<f32>(
        &[batch_size as usize, q_seq as usize, q_num_heads as usize * v_head_size as usize],
        &vec![
            0.0;
            batch_size as usize * q_seq as usize * q_num_heads as usize * v_head_size as usize
        ],
    );
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run_expect_failure("inconsistent head_size");
}

// AttentionTest.Attention3DInconsistentKvSequenceLength
#[test]
fn attention3_d_inconsistent_kv_sequence_length() {
    let mut test = OpTester::with_opset("Attention", 23);
    let batch_size: i64 = 1;
    let q_num_heads: i64 = 2;
    let kv_num_heads: i64 = 2;
    let head_size: i64 = 4;
    let v_head_size: i64 = 4;
    let q_seq: i64 = 2;
    let k_seq: i64 = 5;
    let v_seq: i64 = 3;
    let q_shape: Vec<i64> = vec![batch_size, q_seq, q_num_heads * head_size];
    let k_shape: Vec<i64> = vec![batch_size, k_seq, kv_num_heads * head_size];
    let v_shape: Vec<i64> = vec![batch_size, v_seq, kv_num_heads * v_head_size];
    test.add_attribute_int("kv_num_heads", kv_num_heads);
    test.add_attribute_int("q_num_heads", q_num_heads);
    test.add_input::<f32>(
        &dims(&q_shape),
        &vec![
            1.0;
            batch_size as usize * q_seq as usize * q_num_heads as usize * head_size as usize
        ],
    );
    test.add_input::<f32>(
        &dims(&k_shape),
        &vec![
            1.0;
            batch_size as usize * k_seq as usize * kv_num_heads as usize * head_size as usize
        ],
    );
    test.add_input::<f32>(
        &dims(&v_shape),
        &vec![
            1.0;
            batch_size as usize * v_seq as usize * kv_num_heads as usize * v_head_size as usize
        ],
    );
    test.add_optional_input_edge::<bool>();
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<f32>();
    test.add_output::<f32>(
        &[batch_size as usize, q_seq as usize, q_num_heads as usize * v_head_size as usize],
        &vec![
            0.0;
            batch_size as usize * q_seq as usize * q_num_heads as usize * v_head_size as usize
        ],
    );
    test.add_optional_output_edge::<f32>();
    test.add_optional_output_edge::<f32>();
    test.run_expect_failure("inconsistent kv_sequence_length");
}
