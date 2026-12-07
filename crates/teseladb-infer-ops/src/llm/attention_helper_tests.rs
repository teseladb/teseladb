//! The shapes and checks of Attention of the standard domain (026 T258, T374), called with dimensions alone: each
//! refusal with its exact message, in 4D and 3D layouts, with a past, a mask and `nonpad_kv_seqlen`, and the
//! parameters and output shapes of the accepted ones.

use teseladb_infer::exec::KernelError;

use super::attention_helper::{
    AttentionAttributes, AttentionDims, AttentionParameters, AttentionShapes, QkMatMulOutputMode,
    compute_output_shape,
};

const ATTRS: AttentionAttributes = AttentionAttributes {
    is_causal: false,
    softcap: 0.0,
    qk_matmul_output_mode: QkMatMulOutputMode::None,
    kv_num_heads: 0,
    q_num_heads: 0,
    scale: f32::NAN,
};

/// 4D: batch 2, 4 query heads over 2 key heads, 3 queries over 5 keys, heads of 8, values of 6.
const DIMS_4D: AttentionDims<'static> = AttentionDims {
    q: &[2, 4, 3, 8],
    k: &[2, 2, 5, 8],
    v: &[2, 2, 5, 6],
    attn_mask: None,
    past_key: None,
    past_value: None,
    nonpad_kv_seqlen: None,
};

/// 3D: the same node with its heads in the hidden sizes.
const DIMS_3D: AttentionDims<'static> =
    AttentionDims { q: &[2, 3, 32], k: &[2, 5, 16], v: &[2, 5, 12], ..DIMS_4D };
const ATTRS_3D: AttentionAttributes =
    AttentionAttributes { kv_num_heads: 2, q_num_heads: 4, ..ATTRS };

fn run(
    d: &AttentionDims<'static>,
    a: &AttentionAttributes,
) -> Result<(AttentionParameters<'static>, AttentionShapes), KernelError> {
    compute_output_shape(d, a)
}

fn assert_refused(d: AttentionDims<'static>, a: AttentionAttributes, message: &str) {
    match run(&d, &a) {
        Err(KernelError::Invalid(m)) => assert_eq!(m, message, "{d:?}"),
        other => panic!("{d:?}: expected a refusal, got {other:?}"),
    }
}

#[test]
fn reads_4d_inputs() {
    let (p, shapes) = run(&DIMS_4D, &ATTRS).unwrap();
    assert_eq!((p.batch_size, p.q_num_heads, p.kv_num_heads), (2, 4, 2));
    assert_eq!((p.q_sequence_length, p.kv_sequence_length, p.total_sequence_length), (3, 5, 5));
    assert_eq!((p.head_size, p.v_head_size, p.past_sequence_length), (8, 6, 0));
    assert!(!p.transpose_output);
    assert_eq!(p.scale, (1.0f64 / 8f64.sqrt()) as f32);
    assert_eq!(
        shapes,
        AttentionShapes {
            y: vec![2, 4, 3, 6],
            present_key: vec![2, 2, 5, 8],
            present_value: vec![2, 2, 5, 6],
            output_qk: vec![2, 4, 3, 5],
        }
    );

    // A past of 4, a given scale, a mask of every rank, and the head counts given by the attributes.
    let d = AttentionDims {
        past_key: Some(&[2, 2, 4, 8]),
        past_value: Some(&[2, 2, 4, 6]),
        attn_mask: Some(&[1, 4, 3, 9]),
        ..DIMS_4D
    };
    let a = AttentionAttributes { scale: 0.5, kv_num_heads: 2, q_num_heads: 4, ..ATTRS };
    let (p, shapes) = run(&d, &a).unwrap();
    assert_eq!((p.past_sequence_length, p.total_sequence_length, p.scale), (4, 9, 0.5));
    assert_eq!(shapes.present_key, [2, 2, 9, 8]);
    for mask in [&[3, 9][..], &[1, 3, 9], &[4, 3, 9], &[2, 1, 3, 9]] {
        run(&AttentionDims { attn_mask: Some(mask), ..d }, &a).unwrap();
    }
}

#[test]
fn reads_3d_inputs() {
    let (p, shapes) = run(&DIMS_3D, &ATTRS_3D).unwrap();
    assert!(p.transpose_output);
    assert_eq!(
        (p.head_size, p.v_head_size, p.q_sequence_length, p.kv_sequence_length),
        (8, 6, 3, 5)
    );
    assert_eq!(shapes.y, [2, 3, 24]);
    let d = AttentionDims {
        past_key: Some(&[2, 2, 1, 8]),
        past_value: Some(&[2, 2, 1, 6]),
        attn_mask: Some(&[3, 6]),
        ..DIMS_3D
    };
    let (p, _) = run(&d, &ATTRS_3D).unwrap();
    assert_eq!((p.past_sequence_length, p.total_sequence_length), (1, 6));
}

#[test]
fn refuses_inconsistent_ranks_batches_and_pasts() {
    let d = DIMS_4D;
    let cases: [(AttentionDims<'static>, &str); 10] = [
        (AttentionDims { q: &[2, 3], ..d }, "Q must be a 3D or 4D tensor"),
        (AttentionDims { q: &[2, 4, 3, 8, 1], ..d }, "Q must be a 3D or 4D tensor"),
        (AttentionDims { k: &[2, 5, 16], ..d }, "Q and K must have the same rank."),
        (AttentionDims { v: &[2, 5, 12], ..d }, "Q and V must have the same rank."),
        (
            AttentionDims { past_key: Some(&[2, 2, 4, 8]), ..d },
            "past_key and past_value must be both null or both not null",
        ),
        (AttentionDims { k: &[3, 2, 5, 8], ..d }, "inconsistent batch_size (between Q and K)"),
        (AttentionDims { v: &[3, 2, 5, 6], ..d }, "inconsistent batch_size (between Q and V)"),
        (
            AttentionDims { past_key: Some(&[3, 2, 4, 8]), past_value: Some(&[2, 2, 4, 6]), ..d },
            "inconsistent batch_size (between Q and past_key)",
        ),
        (
            AttentionDims { past_key: Some(&[2, 2, 4, 8]), past_value: Some(&[3, 2, 4, 6]), ..d },
            "inconsistent batch_size (between Q and past_value)",
        ),
        (
            AttentionDims { q: &[0, 4, 3, 8], k: &[0, 2, 5, 8], v: &[0, 2, 5, 6], ..d },
            "Batch size must be greater than 0",
        ),
    ];
    for (dims, message) in cases {
        assert_refused(dims, ATTRS, message);
    }
    let past = "inconsistent past_sequence_length (between past_key and past_value)";
    for (key, value) in [
        (&[2, 2, 4][..], &[2, 2, 4, 6][..]),
        (&[2, 2, 4, 8], &[2, 2, 4]),
        (&[2, 2, 4, 8], &[2, 2, 3, 6]),
    ] {
        assert_refused(
            AttentionDims { past_key: Some(key), past_value: Some(value), ..d },
            ATTRS,
            past,
        );
    }
    for mask in [&[5][..], &[1, 1, 1, 3, 5]] {
        assert_refused(
            AttentionDims { attn_mask: Some(mask), ..d },
            ATTRS,
            "attn_mask must be 2D or 3D or 4D tensor",
        );
    }
    // A past whose last dimensions do not match the heads.
    assert_refused(
        AttentionDims { past_key: Some(&[2, 2, 4, 4]), past_value: Some(&[2, 2, 4, 6]), ..d },
        ATTRS,
        "Output shapes for Attention could not be computed.",
    );
    assert_refused(
        AttentionDims { past_key: Some(&[2, 2, 4, 8]), past_value: Some(&[2, 2, 4, 4]), ..d },
        ATTRS,
        "Output shapes for Attention could not be computed.",
    );
}

#[test]
fn refuses_inconsistent_4d_heads_and_lengths() {
    let d = DIMS_4D;
    let cases: [(AttentionDims<'static>, AttentionAttributes, &str); 9] = [
        (
            d,
            AttentionAttributes { kv_num_heads: 1, ..ATTRS },
            "kv_num_heads different from K.shape[1]",
        ),
        (AttentionDims { v: &[2, 1, 5, 6], ..d }, ATTRS, "kv_num_heads different from V.shape[1]"),
        (
            d,
            AttentionAttributes { q_num_heads: 2, ..ATTRS },
            "q_num_heads different from Q.shape[1]",
        ),
        (AttentionDims { k: &[2, 2, 5, 4], ..d }, ATTRS, "inconsistent head_size"),
        (AttentionDims { v: &[2, 2, 4, 6], ..d }, ATTRS, "inconsistent kv_sequence_length"),
        (
            AttentionDims { attn_mask: Some(&[2, 5]), ..d },
            ATTRS,
            "inconsistent q_sequence_length (between attn_mask and Q)",
        ),
        (
            AttentionDims { q: &[2, 3, 3, 8], ..d },
            ATTRS,
            "q_num_heads must be a multiple of kv_num_heads. This is required for grouped/multi-query and \
             multi-headed attention.",
        ),
        (
            AttentionDims { k: &[2, 2, 5, 1 << 31], q: &[2, 4, 3, 1 << 31], ..d },
            ATTRS,
            "narrowing_error",
        ),
        (AttentionDims { k: &[2, 1 << 31, 5, 8], ..d }, ATTRS, "narrowing_error"),
    ];
    for (dims, attrs, message) in cases {
        assert_refused(dims, attrs, message);
    }
}

#[test]
fn refuses_inconsistent_3d_heads_and_lengths() {
    let d = DIMS_3D;
    let a = ATTRS_3D;
    let cases: [(AttentionDims<'static>, AttentionAttributes, &str); 7] = [
        (d, ATTRS, "q_num_heads and kv_num_heads must be given for 3D inputs"),
        (
            d,
            AttentionAttributes { kv_num_heads: 0, ..a },
            "q_num_heads and kv_num_heads must be given for 3D inputs",
        ),
        (
            AttentionDims { q: &[2, 3, 30], ..d },
            a,
            "inconsistent q_hidden_size, it should be a multiple of q_num_heads",
        ),
        (
            AttentionDims { v: &[2, 5, 13], ..d },
            a,
            "inconsistent v_hidden_size, it should be a multiple of kv_num_heads",
        ),
        (
            AttentionDims { attn_mask: Some(&[4, 5]), ..d },
            a,
            "inconsistent q_sequence_length (between attn_mask and Q)",
        ),
        (
            AttentionDims { k: &[2, 5, 24], ..d },
            a,
            "inconsistent head_size (between Q and K): K.shape[2]=24 expected kv_num_heads * head_size = 2 * 8",
        ),
        (
            AttentionDims { v: &[2, 4, 12], ..d },
            a,
            "inconsistent kv_sequence_length (between K and V): K.shape[1]=5 V.shape[1]=4",
        ),
    ];
    for (dims, attrs, message) in cases {
        assert_refused(dims, attrs, message);
    }
}

#[test]
fn checks_nonpad_kv_seqlen() {
    let with = |dims: &'static [usize], values: &'static [i64]| AttentionDims {
        nonpad_kv_seqlen: Some((dims, values)),
        ..DIMS_4D
    };
    let (p, _) = run(&with(&[2], &[0, 5]), &ATTRS).unwrap();
    assert_eq!(p.nonpad_kv_seqlen, Some(&[0i64, 5][..]));
    assert_refused(with(&[2, 1], &[1, 1]), ATTRS, "nonpad_kv_seqlen must be a 1D tensor");
    assert_refused(
        with(&[3], &[1, 1, 1]),
        ATTRS,
        "nonpad_kv_seqlen must have shape [batch_size], got 3 vs batch_size=2",
    );
    assert_refused(
        AttentionDims {
            past_key: Some(&[2, 2, 4, 8]),
            past_value: Some(&[2, 2, 4, 6]),
            ..with(&[2], &[1, 1])
        },
        ATTRS,
        "nonpad_kv_seqlen should not be used together with past_key and past_value inputs",
    );
    assert_refused(with(&[2], &[1, 6]), ATTRS, "nonpad_kv_seqlen[1] = 6 is out of range [0, 5]");
    assert_refused(with(&[2], &[-1, 1]), ATTRS, "nonpad_kv_seqlen[0] = -1 is out of range [0, 5]");
}

#[test]
fn checks_the_mask_against_the_heads_batch_and_total() {
    let d = DIMS_4D;
    let cases: [(&'static [usize], &str); 3] = [
        (
            &[3, 4],
            "inconsistent total_sequence_length (between attn_mask and past_key and past_value)",
        ),
        (
            &[3, 3, 5],
            "attn_mask must be broadcastable to (batch_size, q_num_heads, q_sequence_length, total_sequence_length) \
             but is not compatible with q_num_heads",
        ),
        (
            &[3, 4, 3, 5],
            "attn_mask must be broadcastable to (batch_size, q_num_heads, q_sequence_length, total_sequence_length) \
             but is not compatible with batch_size",
        ),
    ];
    for (mask, message) in cases {
        assert_refused(AttentionDims { attn_mask: Some(mask), ..d }, ATTRS, message);
    }
}

#[test]
fn refuses_empty_lengths_heads_and_head_sizes() {
    let d = DIMS_4D;
    let cases: [(AttentionDims<'static>, &str); 6] = [
        (AttentionDims { q: &[2, 4, 0, 8], ..d }, "Q sequence length must be greater than 0"),
        (
            AttentionDims { k: &[2, 2, 0, 8], v: &[2, 2, 0, 6], ..d },
            "KV sequence length must be greater than 0",
        ),
        (
            AttentionDims { q: &[2, 4, 3, 0], k: &[2, 2, 5, 0], ..d },
            "Head size must be greater than 0",
        ),
        (AttentionDims { v: &[2, 2, 5, 0], ..d }, "V head size must be greater than 0"),
        (
            AttentionDims { q: &[2, 0, 3, 8], k: &[2, 0, 5, 8], v: &[2, 0, 5, 6], ..d },
            "KV number of heads must be greater than 0",
        ),
        (AttentionDims { q: &[2, 0, 3, 8], ..d }, "Q number of heads must be greater than 0"),
    ];
    for (dims, message) in cases {
        assert_refused(dims, ATTRS, message);
    }
}

#[test]
fn reads_the_modes_of_the_scores_output() {
    let modes = [
        (-1, QkMatMulOutputMode::None),
        (0, QkMatMulOutputMode::Qk),
        (1, QkMatMulOutputMode::PostSoftCap),
        (2, QkMatMulOutputMode::PostMaskBias),
        (3, QkMatMulOutputMode::PostSoftMax),
    ];
    for (value, mode) in modes {
        assert_eq!(QkMatMulOutputMode::from_attribute(value), Some(mode));
    }
    assert_eq!(QkMatMulOutputMode::from_attribute(4), None);
    assert_eq!(QkMatMulOutputMode::from_attribute(-2), None);
}
