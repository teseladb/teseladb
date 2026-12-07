//! The input checks of GroupQueryAttention (026 T262, T374), called directly: each refusal with its exact message,
//! and the parameters of the accepted layouts (separate and packed QKV, dynamic, static and windowed caches,
//! quantized caches, rotary caches, first and subsequent prompts).

use teseladb_infer::exec::KernelError;
use teseladb_infer::tensor::{Element, JobMemory, Tensor, TensorShape};

use super::group_query_attention_helper::{
    GqaAttributes, GqaInputs, GqaParameters, check_custom_attention_inputs, check_inputs,
    check_outputs,
};

fn tensor<T: Element + Default>(dims: &[usize]) -> Tensor<'static> {
    let n = dims.iter().product();
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).unwrap(), vec![T::default(); n], &mut memory).unwrap()
}

fn f32s(dims: &[usize]) -> Tensor<'static> {
    tensor::<f32>(dims)
}

fn i32s(dims: &[usize], values: Vec<i32>) -> Tensor<'static> {
    let mut memory = JobMemory::new(usize::MAX);
    Tensor::from_vec(TensorShape::new(dims).unwrap(), values, &mut memory).unwrap()
}

/// The inputs of one call, owned; a valid first prompt by default: batch 1, 4 tokens, 2 query heads over 1 key
/// head of 16.
struct Case {
    query: Tensor<'static>,
    key: Option<Tensor<'static>>,
    value: Option<Tensor<'static>>,
    past_key: Option<Tensor<'static>>,
    past_value: Option<Tensor<'static>>,
    cos_cache: Option<Tensor<'static>>,
    sin_cache: Option<Tensor<'static>>,
    seqlens_k: Tensor<'static>,
    total_seqlen: Tensor<'static>,
    attributes: GqaAttributes,
}

impl Case {
    fn new() -> Case {
        Case {
            query: f32s(&[1, 4, 32]),
            key: Some(f32s(&[1, 4, 16])),
            value: Some(f32s(&[1, 4, 16])),
            past_key: None,
            past_value: None,
            cos_cache: None,
            sin_cache: None,
            seqlens_k: i32s(&[1], vec![3]),
            total_seqlen: i32s(&[1], vec![4]),
            attributes: GqaAttributes {
                num_heads: 2,
                kv_num_heads: 1,
                kv_cache_bit_width: 0,
                sliding_window_cache: false,
                local_window_size: -1,
            },
        }
    }

    fn with_past(mut self, dims: &[usize]) -> Case {
        self.past_key = Some(f32s(dims));
        self.past_value = Some(f32s(dims));
        self
    }

    fn with_total(mut self, total: i32) -> Case {
        self.total_seqlen = i32s(&[1], vec![total]);
        self
    }

    fn with_rotary(mut self, dims: &[usize]) -> Case {
        self.cos_cache = Some(f32s(dims));
        self.sin_cache = Some(f32s(dims));
        self
    }

    fn run(&self) -> Result<GqaParameters, KernelError> {
        let inputs = GqaInputs {
            query: &self.query,
            key: self.key.as_ref(),
            value: self.value.as_ref(),
            past_key: self.past_key.as_ref(),
            past_value: self.past_value.as_ref(),
            cos_cache: self.cos_cache.as_ref(),
            sin_cache: self.sin_cache.as_ref(),
            seqlens_k: &self.seqlens_k,
            total_seqlen: &self.total_seqlen,
        };
        check_inputs(&inputs, &self.attributes)
    }

    fn refusal(&self) -> String {
        match self.run() {
            Err(KernelError::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

fn assert_refused(case: &Case, message: &str) {
    assert_eq!(case.refusal(), message);
}

#[test]
fn accepts_a_first_prompt_without_past() {
    let p = Case::new().run().unwrap();
    assert_eq!(
        (p.batch_size, p.sequence_length, p.kv_sequence_length, p.total_sequence_length),
        (1, 4, 4, 4)
    );
    assert_eq!((p.hidden_size, p.head_size, p.num_heads, p.kv_num_heads), (32, 16, 2, 1));
    assert_eq!((p.seqlen_past_kv_cache, p.seqlen_present_kv_cache, p.rotary_dim), (0, 4, 0));
    assert!(
        p.is_first_prompt && !p.is_subsequent_prompt && !p.is_packed_qkv && !p.is_windowed_kv_cache
    );
}

#[test]
fn refuses_heads_that_do_not_group() {
    let mut case = Case::new();
    case.attributes.num_heads = 3;
    case.attributes.kv_num_heads = 2;
    assert_refused(
        &case,
        "num_heads must be a multiple of kv_num_heads. Got num_heads % kv_num_heads == 1",
    );
}

#[test]
fn refuses_a_cache_bit_width_other_than_0_4_or_8() {
    let mut case = Case::new();
    case.attributes.kv_cache_bit_width = 2;
    assert_refused(&case, "kv_cache_bit_width must be 0, 4 or 8. Got kv_cache_bit_width == 2");
}

#[test]
fn refuses_bad_query_key_and_value_shapes() {
    let mut case = Case::new();
    case.query = f32s(&[4, 32]);
    assert_refused(&case, "Input 'query' is expected to have 3 dimensions, got 2");

    let mut case = Case::new();
    case.query = f32s(&[1, 4, 24]);
    assert_refused(&case, "head_size must be a multiple of 8. Got head_size % 8 == 4");

    let mut case = Case::new();
    case.value = None;
    assert_refused(
        &case,
        "Input 'key' and 'value' shall be both present, or both absent in the case of packed qkv.",
    );

    let mut case = Case::new();
    case.key = Some(f32s(&[4, 16]));
    assert_refused(&case, "Input 'key' is expected to have 3 dimensions, got 2");

    let mut case = Case::new();
    case.key = Some(f32s(&[2, 4, 16]));
    assert_refused(&case, "Input 'query' and 'key' shall have same dim 0 (batch size)");

    let mut case = Case::new();
    case.attributes.kv_num_heads = 2;
    case.key = Some(f32s(&[1, 4, 17]));
    assert_refused(
        &case,
        "kv_hidden_size must be a multiple of kv_num_heads. Got kv_hidden_size % kv_num_heads == 1",
    );

    let mut case = Case::new();
    case.key = Some(f32s(&[1, 4, 8]));
    assert_refused(
        &case,
        "kv_hidden_size / kv_num_heads must be equal to head_size. Got kv_hidden_size / kv_num_heads == 8",
    );

    let mut case = Case::new();
    case.value = Some(f32s(&[4, 16]));
    assert_refused(&case, "Input 'value' is expected to have 3 dimensions, got 2");

    let mut case = Case::new();
    case.value = Some(f32s(&[2, 4, 16]));
    assert_refused(&case, "Input 'query' and 'value' shall have same dim 0 (batch size)");

    let mut case = Case::new();
    case.value = Some(f32s(&[1, 3, 16]));
    assert_refused(&case, "Input 'key' and 'value' shall have same dim 1 (sequence length)");

    let mut case = Case::new();
    case.value = Some(f32s(&[1, 4, 32]));
    assert_refused(&case, "Input 'value' is expected to have same hidden size as key.");
}

#[test]
fn checks_a_packed_qkv() {
    let mut case = Case::new();
    case.key = None;
    case.value = None;
    case.query = f32s(&[1, 4, 64]);
    let p = case.run().unwrap();
    assert!(p.is_packed_qkv);
    assert_eq!((p.hidden_size, p.head_size, p.kv_sequence_length), (32, 16, 4));

    case.query = f32s(&[4, 64]);
    assert_refused(&case, "Input 'query' is expected to have 3 dimensions, got 2");
    case.query = f32s(&[1, 4, 40]);
    assert_refused(&case, "head_size must be a multiple of 8. Got head_size % 8 == 2");
    case.query = f32s(&[1, 4, 64]);
    case.value = Some(f32s(&[1, 4, 16]));
    assert_refused(
        &case,
        "Input 'key' and 'value' shall be both present, or both absent in the case of packed qkv.",
    );
}

#[test]
fn refuses_bad_past_shapes() {
    let mut case = Case::new().with_past(&[1, 1, 8, 16]).with_total(8);
    case.query = f32s(&[1, 1, 32]);
    case.key = Some(f32s(&[1, 1, 16]));
    case.value = Some(f32s(&[1, 1, 16]));
    let p = case.run().unwrap();
    assert_eq!((p.seqlen_past_kv_cache, p.seqlen_present_kv_cache), (8, 8));
    assert!(!p.is_first_prompt && !p.is_subsequent_prompt);

    let checks: [(&[usize], &[usize], &str); 8] = [
        (&[1, 8, 16], &[1, 1, 8, 16], "Input 'past_key' is expected to have 4 dimensions, got 3"),
        (&[1, 1, 8, 16], &[1, 8, 16], "Input 'past_value' is expected to have 4 dimensions, got 3"),
        (
            &[2, 1, 8, 16],
            &[1, 1, 8, 16],
            "Input 'past_key' dimension 0 should be batch_size, got 2",
        ),
        (
            &[1, 1, 8, 16],
            &[2, 1, 8, 16],
            "Input 'past_value' dimension 0 should be batch_size, got 2",
        ),
        (
            &[1, 1, 8, 16],
            &[1, 1, 9, 16],
            "BNSH Input 'past_key' and 'past_value' should have same dimension 2 (max sequencelength or past \
             sequence length), got 1",
        ),
        (&[1, 2, 8, 16], &[1, 1, 8, 16], "Input 'past_key' shall have kv_num_heads"),
        (&[1, 1, 8, 16], &[1, 2, 8, 16], "Input 'past_value' shall have kv_num_heads"),
        (
            &[1, 1, 8, 8],
            &[1, 1, 8, 16],
            "Input 'past_key' dimension 3 should match the packed KV head dimension, got 8 expected 16",
        ),
    ];
    for (key, value, message) in checks {
        case.past_key = Some(f32s(key));
        case.past_value = Some(f32s(value));
        assert_refused(&case, message);
    }
    case.past_key = Some(f32s(&[1, 1, 8, 16]));
    case.past_value = Some(f32s(&[1, 1, 8, 8]));
    assert_refused(
        &case,
        "Input 'past_value' dimension 3 should match the packed KV head dimension, got 8 expected 16",
    );

    case.past_value = None;
    assert_refused(
        &case,
        "Input 'past_key' and 'past_value' shall be both present or both absent.",
    );
}

#[test]
fn packs_the_head_of_a_quantized_past() {
    // 16 values of 4 bits in bytes: 8 bytes; of 8 bits: 16 bytes.
    for (bit_width, packed) in [(4, 8), (8, 16)] {
        let mut case = Case::new().with_total(8);
        case.query = f32s(&[1, 1, 32]);
        case.key = Some(f32s(&[1, 1, 16]));
        case.value = Some(f32s(&[1, 1, 16]));
        case.attributes.kv_cache_bit_width = bit_width;
        case.past_key = Some(tensor::<u8>(&[1, 1, 8, packed]));
        case.past_value = Some(tensor::<u8>(&[1, 1, 8, packed]));
        assert_eq!(case.run().unwrap().seqlen_past_kv_cache, 8);
        case.past_key = Some(tensor::<u8>(&[1, 1, 8, 16 + packed]));
        assert_refused(
            &case,
            &format!(
                "Input 'past_key' dimension 3 should match the packed KV head dimension, got {} expected {packed}",
                16 + packed
            ),
        );
    }
}

#[test]
fn refuses_key_lengths_that_do_not_match_the_query() {
    let mut case = Case::new().with_past(&[1, 1, 8, 16]).with_total(8);
    case.key = Some(f32s(&[1, 2, 16]));
    case.value = Some(f32s(&[1, 2, 16]));
    assert_refused(
        &case,
        "query and key must have the same sequence length when past_key is provided, or key sequence length \
         must be 0 for shared KV (no new KV to append). Got sequence_length=4, kv_sequence_length=2",
    );

    let mut case = Case::new();
    case.key = Some(f32s(&[1, 3, 16]));
    case.value = Some(f32s(&[1, 3, 16]));
    assert_refused(
        &case,
        "query and key must have the same sequence length when past_key is not provided. Got sequence_length=4, \
         kv_sequence_length=3",
    );
}

#[test]
fn refuses_bad_seqlens_k_and_total_sequence_length() {
    let mut case = Case::new();
    case.seqlens_k = i32s(&[], vec![3]);
    assert_refused(&case, "seqlens_k must be at least 1D, got scalar.");
    case.seqlens_k = i32s(&[2], vec![3, 3]);
    assert_refused(&case, "seqlens_k must have batch_size (1) elements, got 2.");

    let mut case = Case::new();
    case.query = f32s(&[4, 1, 32]);
    case.key = Some(f32s(&[4, 1, 16]));
    case.value = Some(f32s(&[4, 1, 16]));
    case.total_seqlen = i32s(&[1], vec![1]);
    case.seqlens_k = i32s(&[2, 2], vec![0; 4]);
    assert_refused(
        &case,
        "seqlens_k has unexpected shape. Each dimension must be 1 or batch_size (4), got dim[0] = 2.",
    );
    case.seqlens_k = i32s(&[1, 4], vec![0; 4]);
    assert_eq!(case.run().unwrap().batch_size, 4);

    let mut case = Case::new();
    case.total_seqlen = i32s(&[1, 1], vec![4]);
    assert_refused(&case, "total_sequence_length tensor must be of one element.");
    case.total_seqlen = i32s(&[2], vec![4, 4]);
    assert_refused(&case, "total_sequence_length tensor must be of one element.");
    case.total_seqlen = i32s(&[], vec![0]);
    assert_refused(&case, "total_sequence_length must be positive, got 0.");
    case.total_seqlen = f32s(&[1]);
    assert!(matches!(case.run(), Err(KernelError::Invalid(_))));
    case.total_seqlen = i32s(&[], vec![4]);
    assert_eq!(case.run().unwrap().total_sequence_length, 4);
}

#[test]
fn refuses_a_total_length_that_does_not_fit_the_cache() {
    let case = Case::new().with_total(3);
    assert_refused(
        &case,
        "total_sequence_length must be at least kv_sequence_length for a non-sliding cache. Got 3 and 4.",
    );
    let case = Case::new().with_past(&[1, 1, 2, 16]).with_total(7);
    assert_refused(
        &case,
        "total_sequence_length must equal past_sequence_length + kv_sequence_length for a dynamic cache, or be no \
         greater than past_sequence_length for a static cache. Got total_sequence_length=7, \
         past_sequence_length=2, kv_sequence_length=4.",
    );
    // A dynamic cache: the past plus the new keys; the present holds the total.
    let p = Case::new().with_past(&[1, 1, 2, 16]).with_total(6).run().unwrap();
    assert_eq!((p.seqlen_past_kv_cache, p.seqlen_present_kv_cache), (2, 6));
}

#[test]
fn checks_a_windowed_cache() {
    let windowed = |past: &[usize]| {
        let mut case = Case::new().with_past(past).with_total(4);
        case.attributes.sliding_window_cache = true;
        case.attributes.local_window_size = 4;
        case
    };
    let p = windowed(&[1, 1, 6, 16]).run().unwrap();
    assert!(p.is_windowed_kv_cache);
    assert_eq!((p.kv_cache_capacity, p.seqlen_present_kv_cache), (6, 6));

    let mut case = windowed(&[1, 1, 6, 16]);
    case.attributes.local_window_size = 0;
    assert_refused(&case, "sliding_window_cache=1 requires local_window_size > 0.");

    let mut case = windowed(&[1, 1, 6, 16]);
    case.past_key = None;
    case.past_value = None;
    assert_refused(&case, "sliding_window_cache=1 requires past_key and past_value to be present.");

    let mut case = windowed(&[1, 1, 6, 16]);
    case.key = Some(f32s(&[1, 0, 16]));
    case.value = Some(f32s(&[1, 0, 16]));
    assert_refused(
        &case,
        "sliding_window_cache=1 is not supported when kv_sequence_length == 0 (shared KV).",
    );

    let mut case = windowed(&[1, 1, 6, 8]);
    case.query = f32s(&[1, 4, 16]);
    case.key = Some(f32s(&[1, 4, 8]));
    case.value = Some(f32s(&[1, 4, 8]));
    case.attributes.kv_cache_bit_width = 8;
    case.past_key = Some(tensor::<u8>(&[1, 1, 6, 8]));
    case.past_value = Some(tensor::<u8>(&[1, 1, 6, 8]));
    assert_refused(
        &case,
        "sliding_window_cache: head_size (8) must be a multiple of 16 for an 8-bit KV cache.",
    );

    let mut case = windowed(&[1, 1, 6, 8]);
    case.attributes.kv_cache_bit_width = 4;
    case.past_key = Some(tensor::<u8>(&[1, 1, 6, 8]));
    case.past_value = Some(tensor::<u8>(&[1, 1, 6, 8]));
    assert_refused(
        &case,
        "sliding_window_cache: head_size (16) must be a multiple of 32 for a 4-bit KV cache.",
    );

    let case = windowed(&[1, 1, 3, 16]);
    assert_refused(
        &case,
        "sliding_window_cache: KV cache capacity (3) must be at least local_window_size (4).",
    );
}

#[test]
fn checks_the_rotary_caches() {
    let p = Case::new().with_rotary(&[4, 8]).run().unwrap();
    assert_eq!(p.rotary_dim, 16);

    let mut case = Case::new().with_rotary(&[4, 8]);
    case.sin_cache = Some(f32s(&[4, 16]));
    assert_refused(
        &case,
        "cos_cache and sin_cache must have the same shape. Got cos_cache shape [4, 8] and sin_cache shape [4, 16].",
    );
    assert_refused(
        &Case::new().with_rotary(&[32]),
        "cos_cache and sin_cache must have 2 dimensions.",
    );

    let mut case = Case::new().with_rotary(&[4, 8]);
    case.query = f32s(&[1, 4, 48]);
    case.key = Some(f32s(&[1, 4, 24]));
    case.value = Some(f32s(&[1, 4, 24]));
    assert_refused(&case, "head_size shall be a multiple of 16. Got head_size % 16 == 8");

    assert_refused(
        &Case::new().with_rotary(&[3, 8]),
        "cos_cache dimension 0 shall not be less than total_sequence_length.",
    );
    for dims in [[4, 16], [4, 4]] {
        assert_refused(
            &Case::new().with_rotary(&dims),
            "cos_cache dimension 1 must be <= head_size / 2 and a multiple of 8.",
        );
    }

    for k in [-1, 4] {
        let mut case = Case::new().with_rotary(&[4, 8]);
        case.seqlens_k = i32s(&[1], vec![k]);
        assert_refused(
            &case,
            &format!("seqlens_k[0] = {k} is out of range for rotary cache dimension 0 (4)"),
        );
    }
    let mut case = Case::new().with_rotary(&[4, 8]);
    case.seqlens_k = f32s(&[1]);
    assert!(matches!(case.run(), Err(KernelError::Invalid(_))));

    let mut case = Case::new().with_rotary(&[4, 8]);
    case.sin_cache = None;
    assert_refused(
        &case,
        "Input 'cos_cache' and 'sin_cache' shall be both present or both absent.",
    );
}

#[test]
fn tells_first_subsequent_and_token_prompts() {
    // Two new tokens after a past of 3, batch 1: a subsequent prompt.
    let mut case = Case::new().with_past(&[1, 1, 3, 16]).with_total(5);
    case.query = f32s(&[1, 2, 32]);
    case.key = Some(f32s(&[1, 2, 16]));
    case.value = Some(f32s(&[1, 2, 16]));
    let p = case.run().unwrap();
    assert!(p.is_subsequent_prompt && !p.is_first_prompt);

    let mut case = Case::new().with_past(&[2, 1, 3, 16]).with_total(5);
    case.query = f32s(&[2, 2, 32]);
    case.key = Some(f32s(&[2, 2, 16]));
    case.value = Some(f32s(&[2, 2, 16]));
    case.seqlens_k = i32s(&[2], vec![4, 4]);
    assert_refused(
        &case,
        "batch_size must be 1 when sequence_length > 1 and past context is given.",
    );

    // No new token over a static cache: neither a prompt nor a single token.
    let mut case = Case::new().with_past(&[1, 1, 3, 16]).with_total(3);
    case.query = f32s(&[1, 0, 32]);
    case.key = Some(f32s(&[1, 0, 16]));
    case.value = Some(f32s(&[1, 0, 16]));
    assert_refused(&case, "sequence_length shall be 1 when it is not prompt.");
}

fn parameters() -> GqaParameters {
    GqaParameters {
        batch_size: 2,
        sequence_length: 3,
        total_sequence_length: 5,
        num_heads: 4,
        ..GqaParameters::default()
    }
}

fn custom_refusal(
    position_ids: Option<&Tensor<'_>>,
    attention_bias: Option<&Tensor<'_>>,
    head_sink: Option<&Tensor<'_>>,
    parameters: &GqaParameters,
) -> String {
    match check_custom_attention_inputs(position_ids, attention_bias, head_sink, parameters) {
        Err(KernelError::Invalid(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn checks_the_custom_attention_inputs() {
    let p = parameters();
    check_custom_attention_inputs(None, None, None, &p).unwrap();
    let ids = f32s(&[2, 4]);
    let bias = f32s(&[1, 1, 3, 5]);
    let full_bias = f32s(&[2, 4, 3, 5]);
    let sink = f32s(&[4]);
    check_custom_attention_inputs(Some(&ids), Some(&bias), Some(&sink), &p).unwrap();
    check_custom_attention_inputs(None, Some(&full_bias), None, &p).unwrap();

    let refusals: [(&[usize], &str); 3] = [
        (&[2], "position_ids must be a 2D tensor"),
        (&[3, 4], "position_ids dimension 0 must be equal to the batch size, got 3"),
        (&[2, 2], "position_ids dimension 1 must be at least sequence length, got 2"),
    ];
    for (dims, message) in refusals {
        assert_eq!(custom_refusal(Some(&f32s(dims)), None, None, &p), message);
    }

    let refusals: [(&[usize], &str); 5] = [
        (&[1, 3, 5], "attention_bias must be a 4D tensor, got 3 dimensions"),
        (&[3, 1, 3, 5], "attention_bias dimension 0 must be equal to the batch size or 1, got 3"),
        (&[1, 2, 3, 5], "attention_bias dimension 1 must be equal to the num heads or 1, got 2"),
        (&[1, 1, 2, 5], "attention_bias dimension 2 must be equal to the sequence length, got 2"),
        (&[1, 1, 3, 4], "attention_bias dimension 3 must be equal to total_sequence_length, got 4"),
    ];
    for (dims, message) in refusals {
        assert_eq!(custom_refusal(None, Some(&f32s(dims)), None, &p), message);
    }
    let windowed = GqaParameters { is_windowed_kv_cache: true, ..p };
    assert_eq!(
        custom_refusal(None, Some(&bias), None, &windowed),
        "attention_bias with sliding_window_cache is not implemented in GroupQueryAttention."
    );

    assert_eq!(
        custom_refusal(None, None, Some(&f32s(&[4, 1])), &p),
        "head_sink must be a 1D tensor"
    );
    assert_eq!(
        custom_refusal(None, None, Some(&f32s(&[3])), &p),
        "head_sink dimension 0 must be equal to the num heads, got 3"
    );
}

#[test]
fn checks_the_qk_output_attribute() {
    check_outputs(false, 0).unwrap();
    check_outputs(true, 1).unwrap();
    check_outputs(true, 2).unwrap();
    assert!(matches!(
        check_outputs(true, 3),
        Err(KernelError::Invalid(m)) if m == "qk_output attribute received unsupported value 3"
    ));
    assert!(matches!(
        check_outputs(false, 2),
        Err(KernelError::Invalid(m)) if m == "qk_output attribute was configured but output buffer was not provided"
    ));
}
