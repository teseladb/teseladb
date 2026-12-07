// Origin: 1b25cc1e77b68781d8fe83c0d3fee954039abaa03d4b797dc136a1d4c9de31e7
// Origin: 42584eb43b522d0b7f1a52455c8fd6932db2444d32107b2fd3414dc4a578fcc2
// Origin: 570913dd1c699c4f8ee62bd85224f56800723118c2580b76b718eebfd03c513b
// Origin: 6e6361f450dab74611897e653c3b9453b5144ec1593fe5e96c7216f24c7fe9b0
//! MultiHeadAttention of the original's own domain (026 T262, FR-117), from its kernel on the CPU
//! (`contrib_ops/cpu/bert/multihead_attention.cc`) and the layout of its inputs (`attention_utils.cc`): the query, key
//! and value of `(B, S or L, D)` plus their part of the bias, laid out by head as `(B, N, S or L, H)`, then one of three
//! attentions. With no mask, bias of attention, past, present or scores asked for, and a known second-level cache, the
//! attention by blocks of `teseladb-infer-math` (the original's `MlasFlashAttention`), its blocks sized to the cache;
//! for one new token over a past shared with the present and a cache of beams, the attention of the beams
//! ([`super::attention_cpu_base::apply_attention_with_beams`]); else the attention of [`super::attention_cpu_base`].
//! A key and value of `(B, N, L, H)` (cross attention) go to the attention as they are, without bias.
//!
//! The original turns the attention by blocks and that of the beams off with two variables of its environment
//! (`ORT_DISABLE_FLASH_ATTENTION`, `ORT_DISABLE_DECODER_ATTENTION`); here they are the kernel's [`Options`], off when
//! the executor registers it. The original's environment reads the second-level cache from the system (sysconf,
//! sysfs or sysctl); here the program reads it and gives it to the run ([`KernelContext::l2_cache_size`]), else the
//! kernel takes that of the CPU's identification words ([`platform::cache::l2_cache_size`]). The kernel is
//! that of float, the one type the original registers; packed query, key and value of 5 dimensions are refused, as the
//! original's CPU kernel refuses them.

use std::ops::Range;
use teseladb_infer::exec::{
    KernelContext, KernelCreateFn, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};

use teseladb_infer::exec::parallel::{TensorOpCost, try_parallel_for};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};
use teseladb_infer_math::func::{self, FlashAttention};
use teseladb_infer_math::parallel::CallingThread;
use teseladb_infer_math::platform::{self, FloatKernel};

use super::attention_base::{AttentionBase, MaskType};
use super::attention_cpu_base::{
    AttentionBias, BeamInputs, BeamOutputs, Inputs, MaskIndex, Outputs, apply_attention,
    apply_attention_with_beams, math_error,
};
use super::def;
use super::multihead_attention_helper::{MhaInputs, MhaParameters, QkvFormat, check_inputs};
use crate::tensor::layout::strided_copy::strided_copy;

const MULTI_HEAD_ATTENTION: &str = "MultiHeadAttention";
const QUERY: usize = 0;
const KEY: usize = 1;
const VALUE: usize = 2;
const BIAS: usize = 3;
const KEY_PADDING_MASK: usize = 4;
const ATTENTION_BIAS: usize = 5;
const PAST_KEY: usize = 6;
const PAST_VALUE: usize = 7;
const PAST_SEQUENCE_LENGTH: usize = 8;
const CACHE_INDIRECTION: usize = 9;
const PRESENT_KEY: usize = 1;
const PRESENT_VALUE: usize = 2;
const OUTPUT_QK: usize = 3;
/// The bytes of a float, which the original's sizes of blocks count in.
const FLOAT_BYTES: usize = std::mem::size_of::<f32>();
/// The share of the second-level cache the blocks of keys and values take: a quarter of it for each of `K`, `V` and
/// their scores, the original's `l2_cache_size / (sizeof(float) * 4 * (H + H_v))`.
const L2_CACHE_SHARES: usize = 4;

/// The settings the original reads from its environment and its system when it builds the kernel.
#[derive(Clone, Copy, Debug)]
pub(super) struct Options {
    /// The original's `ORT_DISABLE_FLASH_ATTENTION`: the attention by blocks off.
    pub(super) disable_flash: bool,
    /// The original's `ORT_DISABLE_DECODER_ATTENTION`: the attention of the beams off.
    pub(super) disable_decoder_attention: bool,
    /// The bytes of the second-level cache the kernel sizes its blocks to; 0 takes the one the run gives, else the
    /// one of the CPU's identification words. A size of 0 for all three turns the attention by blocks off.
    pub(super) l2_cache_size: usize,
}

impl Options {
    /// The settings of the kernel the executor registers: both attentions on and the cache of the machine.
    pub(super) fn detect() -> Options {
        Options { disable_flash: false, disable_decoder_attention: false, l2_cache_size: 0 }
    }

    /// The bytes of the second-level cache for the run of `ctx`.
    fn l2_cache_size(&self, ctx: &KernelContext<'_>) -> usize {
        self.l2_cache_size_given(ctx.l2_cache_size())
    }

    /// The bytes of the second-level cache for a run the executor gives `given` bytes (0 for none): the kernel's own,
    /// else `given`, else those of the CPU's identification words. The attention by blocks runs only when it is not 0.
    pub(super) fn l2_cache_size_given(&self, given: usize) -> usize {
        [self.l2_cache_size, given]
            .into_iter()
            .find(|&size| size > 0)
            .unwrap_or_else(platform::cache::l2_cache_size)
    }
}

/// The kernel of MultiHeadAttention.
struct MultiHeadAttention {
    base: AttentionBase,
    options: Options,
    kernel: FloatKernel,
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

fn shape(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(TensorError::from).map_err(KernelError::Tensor)
}

/// The original's `Transpose_BSNH_to_BNSH` (`attention_utils.cc:24-32`), its `SingleAxisTranspose` of axis 2 to
/// axis 1 (`framework/transpose_helper.cc:65-125`): per batch, rows of one float go through the transpose of the
/// math library with the pool, rows of two floats (no transpose of 8 bytes there) are moved on the calling thread,
/// and longer rows go through the strided copy with the pool.
fn transpose_bsnh_to_bnsh(
    parallel: &dyn Parallel,
    (b, n, s, h): (usize, usize, usize, usize),
    input: &[f32],
    out: &mut [f32],
) -> Result<(), KernelError> {
    let batch = s * n * h;
    match h {
        1 => input.chunks(batch).zip(out.chunks_mut(batch)).try_for_each(|(src, dst)| {
            func::transpose_threaded(parallel, src, dst, s, n).map_err(math_error)
        }),
        2 => {
            for (src, dst) in input.chunks(batch).zip(out.chunks_mut(batch)) {
                for (row, pair) in src.chunks(h).enumerate() {
                    let (s_i, head) = (row / n, row % n);
                    let at = (head * s + s_i) * h;
                    dst[at..at + h].copy_from_slice(pair);
                }
            }
            Ok(())
        }
        _ => {
            let dst_strides = [n * s * h, h, s * h, 1];
            let src_strides = [s * n * h, n * h, h, 1];
            strided_copy(parallel, out, &dst_strides, &[b, s, n, h], input, &src_strides);
            Ok(())
        }
    }
}

/// The original's `MaybeTransposeToBNSHAndAddBias` (`attention_utils.cc:191-219`): `input` of `(B, S, D)` or
/// `(B, S, N, H)` laid out as `(B, N, S, H)`, plus `bias[bias_offset..]` of `D` on each row when there is a bias.
/// Without a bias the input is transposed with no pool. With one, the rows get their bias with `TryParallelFor` over
/// the `B · S` rows at `{4D, 4D, D}` each (`AddBiasReshape`, `AddBiasTranspose`), into the output for one row and
/// into a buffer that is then transposed with the pool for more.
fn maybe_transpose_to_bnsh_and_add_bias(
    parallel: &dyn Parallel,
    (batch_size, num_heads, sequence_length, head_size): (usize, usize, usize, usize),
    input: &[f32],
    bias: Option<&[f32]>,
    bias_offset: usize,
) -> Result<Vec<f32>, KernelError> {
    let (b, n, s, h) = (batch_size, num_heads, sequence_length, head_size);
    let mut out = vec![0.0f32; b * n * s * h];
    if b == 0 || s == 0 {
        return Ok(out);
    }
    if input.len() != out.len() {
        return Err(invalid(format!(
            "MultiHeadAttention: an input of {} values does not hold ({b}, {s}, {n}, {h})",
            input.len()
        )));
    }
    if bias.is_some_and(|bias| bias.len() < bias_offset + n * h) {
        return Err(invalid("MultiHeadAttention: the bias is shorter than its parts"));
    }
    let Some(bias) = bias else {
        transpose_bsnh_to_bnsh(&CallingThread, (b, n, s, h), input, &mut out)?;
        return Ok(out);
    };
    let d = n * h;
    if d == 0 {
        return Ok(out);
    }
    let bias = &bias[bias_offset..bias_offset + d];
    let bytes = (d * FLOAT_BYTES) as f64;
    let cost = TensorOpCost { bytes_loaded: bytes, bytes_stored: bytes, compute_cycles: d as f64 };
    let add = |rows: Range<usize>, dest: &mut [f32]| {
        let src = &input[rows.start * d..rows.end * d];
        for (row, x) in dest.chunks_mut(d).zip(src.chunks(d)) {
            row.iter_mut().zip(bias.iter().zip(x)).for_each(|(o, (y, x))| *o = y + x);
        }
    };
    if s == 1 {
        try_parallel_for(parallel, &mut out, d, &cost, add);
        return Ok(out);
    }
    let mut with_bias = vec![0.0f32; b * s * d];
    try_parallel_for(parallel, &mut with_bias, d, &cost, add);
    transpose_bsnh_to_bnsh(parallel, (b, n, s, h), &with_bias, &mut out)?;
    Ok(out)
}

/// The tensors of a run, as the original's `Compute` reads them.
struct Run<'a> {
    inputs: MhaInputs<'a>,
    params: MhaParameters,
}

impl MultiHeadAttention {
    /// Whether the original takes the attention by blocks for this run.
    fn use_flash(&self, ctx: &KernelContext<'_>, r: &Run<'_>) -> bool {
        let p = &r.params;
        let i = &r.inputs;
        !self.options.disable_flash
            && !self.base.is_unidirectional
            && p.batch_size > 0
            && p.sequence_length > 0
            && p.total_sequence_length > 0
            && i.key_padding_mask.is_none()
            && i.attention_bias.is_none()
            && i.past_key.is_none()
            && i.past_value.is_none()
            && i.past_sequence_length.is_none()
            && i.cache_indirection.is_none()
            && ctx.output_type(PRESENT_KEY).is_none()
            && ctx.output_type(PRESENT_VALUE).is_none()
            && ctx.output_type(OUTPUT_QK).is_none()
            && self.options.l2_cache_size(ctx) > 0
    }

    /// Whether the original takes the attention of the beams (its `use_decoder_masked_multihead_attention`).
    fn use_beams(&self, r: &Run<'_>) -> Result<bool, KernelError> {
        let (Some(_), Some(past_seq_len)) =
            (r.inputs.cache_indirection, r.inputs.past_sequence_length)
        else {
            return Ok(false);
        };
        let p = &r.params;
        let past_seq_len = past_seq_len.as_slice::<i32>()?.first().copied();
        let self_attention = p.qkv_format == QkvFormat::QKVBsnh
            && p.past_present_share_buffer
            && p.past_sequence_length > 0;
        let cross_attention = p.qkv_format == QkvFormat::QKVBsnhBnshBnsh
            && r.inputs.past_key.is_none()
            && r.inputs.past_value.is_none()
            && past_seq_len != i32::try_from(p.past_sequence_length).ok();
        Ok(!self.options.disable_decoder_attention
            && (self_attention || cross_attention)
            && p.sequence_length == 1
            && p.head_size == p.v_head_size
            && matches!(p.mask_type, MaskType::KeyPadding2d | MaskType::None))
    }

    /// The attention by blocks into the output `(B, S, D_v)`, its blocks sized to the second-level cache.
    fn flash(
        &self,
        (parallel, l2_cache_size): (&dyn Parallel, usize),
        p: &MhaParameters,
        (q, k, v): (&[f32], &[f32], &[f32]),
        output: &mut [f32],
    ) -> Result<(), KernelError> {
        let (qk, hv) = (p.head_size, p.v_head_size);
        let kv_block_size = (l2_cache_size / (FLOAT_BYTES * L2_CACHE_SHARES * (qk + hv))).max(1);
        let q_block_size = kv_block_size.min(qk + hv).min(p.sequence_length);
        let args = FlashAttention {
            batch_size: p.batch_size,
            num_heads: self.base.num_heads,
            q_sequence_length: p.sequence_length,
            kv_sequence_length: p.kv_sequence_length,
            qk_head_size: qk,
            v_head_size: hv,
            q_block_size,
            kv_block_size: kv_block_size.min(p.kv_sequence_length),
            scale: if self.base.scale == 0.0 { 1.0 / (qk as f32).sqrt() } else { self.base.scale },
            query: q,
            key: k,
            value: v,
        };
        // `MlasFlashAttention(&args, tp)` with `thread_count = DegreeOfParallelism(tp)` (`multihead_attention.cc:250`).
        args.run_threaded(parallel, self.kernel, output).map_err(math_error)
    }

    /// The original's `ApplyAttention` of MultiHeadAttention: the past before the new keys and values only when the
    /// node asks for a present, as the original reads the length of the past only then.
    fn attention(
        &self,
        ctx: &mut KernelContext<'_>,
        r: &Run<'_>,
        (q, k, v): (&[f32], &[f32], &[f32]),
        output: &mut [f32],
    ) -> Result<(), KernelError> {
        let p = &r.params;
        if p.past_present_share_buffer {
            return self.shared_attention(ctx, r, (q, k, v), output);
        }
        let (b, n, s, l) =
            (p.batch_size, self.base.num_heads, p.sequence_length, p.kv_sequence_length);
        let (qk, hv) = (p.head_size, p.v_head_size);
        let wants_present_key = ctx.output_type(PRESENT_KEY).is_some();
        let wants_present_value = ctx.output_type(PRESENT_VALUE).is_some();
        let past = match (r.inputs.past_key, r.inputs.past_value) {
            (Some(k), Some(v)) if wants_present_key || wants_present_value => Some((k, v)),
            _ => None,
        };
        let past_length = past.map_or(0, |(k, _)| k.shape().dims()[2]);
        let t = past_length + l;
        let m = p.max_sequence_length;
        if (wants_present_key || wants_present_value) && m < t {
            return Err(invalid(format!(
                "MultiHeadAttention: a present of {m} positions cannot hold {t} past and new keys"
            )));
        }
        let mut present_key = vec![0.0f32; if wants_present_key { b * n * m * qk } else { 0 }];
        let mut present_value = vec![0.0f32; if wants_present_value { b * n * m * hv } else { 0 }];
        let mut output_qk =
            vec![0.0f32; if ctx.output_type(OUTPUT_QK).is_some() { b * n * s * t } else { 0 }];
        let mask = r.inputs.key_padding_mask;
        let attention_bias = r.inputs.attention_bias;
        let inputs = Inputs {
            q,
            k,
            v,
            mask_index: mask
                .map(|m| {
                    Ok::<_, KernelError>(MaskIndex {
                        data: m.as_slice::<i32>()?,
                        dims: m.shape().dims(),
                    })
                })
                .transpose()?,
            past_key: past.map(|(k, _)| k.as_slice::<f32>()).transpose()?,
            past_value: past.map(|(_, v)| v.as_slice::<f32>()).transpose()?,
            attention_bias: attention_bias
                .map(|t| {
                    Ok::<_, KernelError>(AttentionBias {
                        data: t.as_slice::<f32>()?,
                        dims: t.shape().dims(),
                    })
                })
                .transpose()?,
            batch_size: b,
            sequence_length: s,
            kv_sequence_length: l,
            past_sequence_length: past_length,
            qk_head_size: qk,
            v_head_size: hv,
            v_hidden_size: p.v_hidden_size,
        };
        let outputs = Outputs {
            output,
            present_key: present_key.get_mut(..b * n * t * qk).filter(|_| wants_present_key),
            present_value: present_value.get_mut(..b * n * t * hv).filter(|_| wants_present_value),
            output_qk: (!output_qk.is_empty()).then_some(&mut output_qk[..]),
        };
        apply_attention(&self.base, self.kernel, ctx.parallel(), &inputs, outputs)?;
        write_output(ctx, PRESENT_KEY, &[b, n, m, qk], &present_key)?;
        write_output(ctx, PRESENT_VALUE, &[b, n, m, hv], &present_value)?;
        write_output(ctx, OUTPUT_QK, &[b, n, s, p.total_sequence_length], &output_qk)
    }

    /// The original's `ApplyAttention` over a shared past and present buffer of `M` positions: the first `P` rows
    /// of each head are the past, the new keys and values follow them, and the rows past `P + L` keep the buffer's
    /// values, as the present is the past's own memory in the original.
    fn shared_attention(
        &self,
        ctx: &mut KernelContext<'_>,
        r: &Run<'_>,
        (q, k, v): (&[f32], &[f32], &[f32]),
        output: &mut [f32],
    ) -> Result<(), KernelError> {
        let p = &r.params;
        let (b, n, s, l) =
            (p.batch_size, self.base.num_heads, p.sequence_length, p.kv_sequence_length);
        let (qk, hv) = (p.head_size, p.v_head_size);
        let (past, m) = (p.past_sequence_length, p.max_sequence_length);
        let t = past + l;
        let (Some(past_key), Some(past_value)) = (r.inputs.past_key, r.inputs.past_value) else {
            return Err(invalid(
                "Input 'past_key' and 'past_value' are expected for a shared buffer",
            ));
        };
        let (past_key, past_value) = (past_key.as_slice::<f32>()?, past_value.as_slice::<f32>()?);
        let leading_key = leading_rows(past_key, b * n, (m, past), qk);
        let leading_value = leading_rows(past_value, b * n, (m, past), hv);
        let mut present_key = vec![0.0f32; b * n * t * qk];
        let mut present_value = vec![0.0f32; b * n * t * hv];
        let mut output_qk =
            vec![0.0f32; if ctx.output_type(OUTPUT_QK).is_some() { b * n * s * t } else { 0 }];
        let inputs = Inputs {
            q,
            k,
            v,
            mask_index: r
                .inputs
                .key_padding_mask
                .map(|m| {
                    Ok::<_, KernelError>(MaskIndex {
                        data: m.as_slice::<i32>()?,
                        dims: m.shape().dims(),
                    })
                })
                .transpose()?,
            past_key: Some(&leading_key),
            past_value: Some(&leading_value),
            attention_bias: r
                .inputs
                .attention_bias
                .map(|t| {
                    Ok::<_, KernelError>(AttentionBias {
                        data: t.as_slice::<f32>()?,
                        dims: t.shape().dims(),
                    })
                })
                .transpose()?,
            batch_size: b,
            sequence_length: s,
            kv_sequence_length: l,
            past_sequence_length: past,
            qk_head_size: qk,
            v_head_size: hv,
            v_hidden_size: p.v_hidden_size,
        };
        let outputs = Outputs {
            output,
            present_key: Some(&mut present_key),
            present_value: Some(&mut present_value),
            output_qk: (!output_qk.is_empty()).then_some(&mut output_qk[..]),
        };
        apply_attention(&self.base, self.kernel, ctx.parallel(), &inputs, outputs)?;
        let present_key = overwrite_leading_rows(past_key, &present_key, b * n, (m, t), qk);
        let present_value = overwrite_leading_rows(past_value, &present_value, b * n, (m, t), hv);
        write_output(ctx, PRESENT_KEY, &[b, n, m, qk], &present_key)?;
        write_output(ctx, PRESENT_VALUE, &[b, n, m, hv], &present_value)?;
        write_output(ctx, OUTPUT_QK, &[b, n, s, p.total_sequence_length], &output_qk)
    }

    /// The original's `ApplyAttentionWithBeams`, the past copied into the present first as the original does for its
    /// tester, which cannot give the node one buffer for both.
    fn beams(
        &self,
        ctx: &mut KernelContext<'_>,
        r: &Run<'_>,
        (q, k, v): (&[f32], &[f32], &[f32]),
        output: &mut [f32],
    ) -> Result<(), KernelError> {
        let p = &r.params;
        let (b, n, m) = (p.batch_size, self.base.num_heads, p.max_sequence_length);
        let (qk, hv) = (p.head_size, p.v_head_size);
        let past_key = r.inputs.past_key.map(Tensor::as_slice::<f32>).transpose()?;
        let past_value = r.inputs.past_value.map(Tensor::as_slice::<f32>).transpose()?;
        let mut present_key = vec![0.0f32; b * n * m * qk];
        let mut present_value = vec![0.0f32; b * n * m * hv];
        if let Some(past) = past_key.filter(|past| past.len() == present_key.len()) {
            present_key.copy_from_slice(past);
        }
        if let Some(past) = past_value.filter(|past| past.len() == present_value.len()) {
            present_value.copy_from_slice(past);
        }
        let past_seq_len =
            r.inputs.past_sequence_length.map(Tensor::as_slice::<i32>).transpose()?;
        let past_sequence_length = past_seq_len
            .and_then(|v| v.first())
            .and_then(|&v| usize::try_from(v).ok())
            .ok_or_else(|| invalid("past_sequence_length must be non-negative"))?;
        let t = past_sequence_length + 1;
        let mut output_qk =
            vec![0.0f32; if ctx.output_type(OUTPUT_QK).is_some() { b * n * t } else { 0 }];
        let inputs = BeamInputs {
            q,
            k,
            v,
            mask_index: r.inputs.key_padding_mask.map(Tensor::as_slice::<i32>).transpose()?,
            past_key,
            past_value,
            attention_bias: r.inputs.attention_bias.map(Tensor::as_slice::<f32>).transpose()?,
            broadcast_attn_bias_dim_0: p.broadcast_attn_bias_dim_0,
            broadcast_attn_bias_dim_1: p.broadcast_attn_bias_dim_1,
            cache_indirection: r
                .inputs
                .cache_indirection
                .map(Tensor::as_slice::<i32>)
                .transpose()?
                .unwrap_or_default(),
            batch_size: b,
            past_sequence_length,
            max_sequence_length: m,
            head_size: qk,
            v_head_size: hv,
            beam_width: p.beam_width,
        };
        let outputs = BeamOutputs {
            output,
            present_key: &mut present_key,
            present_value: &mut present_value,
            output_qk: (!output_qk.is_empty()).then_some(&mut output_qk[..]),
        };
        apply_attention_with_beams(&self.base, self.kernel, ctx.parallel(), &inputs, outputs)?;
        write_output(ctx, PRESENT_KEY, &[b, n, m, qk], &present_key)?;
        write_output(ctx, PRESENT_VALUE, &[b, n, m, hv], &present_value)?;
        write_output(ctx, OUTPUT_QK, &[b, n, 1, t], &output_qk)
    }
}

/// The first `rows` rows of each of `heads` blocks of `capacity` rows of `size` values.
fn leading_rows(
    buffer: &[f32],
    heads: usize,
    (capacity, rows): (usize, usize),
    size: usize,
) -> Vec<f32> {
    buffer
        .chunks_exact(capacity * size)
        .take(heads)
        .flat_map(|head| &head[..rows * size])
        .copied()
        .collect()
}

/// A copy of `buffer` of `heads` blocks of `capacity` rows whose first `rows` rows of each block are those of
/// `leading`, which holds `rows` rows per block.
fn overwrite_leading_rows(
    buffer: &[f32],
    leading: &[f32],
    heads: usize,
    (capacity, rows): (usize, usize),
    size: usize,
) -> Vec<f32> {
    let mut out = buffer.to_vec();
    if rows * size == 0 {
        return out;
    }
    for (block, head) in
        out.chunks_exact_mut(capacity * size).zip(leading.chunks_exact(rows * size)).take(heads)
    {
        block[..rows * size].copy_from_slice(head);
    }
    out
}

/// Writes `values` into output `index` of shape `dims` when the node asks for it.
fn write_output(
    ctx: &mut KernelContext<'_>,
    index: usize,
    dims: &[usize],
    values: &[f32],
) -> Result<(), KernelError> {
    if ctx.output_type(index).is_none() {
        return Ok(());
    }
    if let Some(out) = ctx.output(index, shape(dims)?)? {
        let out = out.as_mut_slice::<f32>()?;
        let len = out.len().min(values.len());
        out[..len].copy_from_slice(&values[..len]);
    }
    Ok(())
}

impl OpKernel for MultiHeadAttention {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let inputs = MhaInputs {
            query: ctx.required_input(QUERY)?,
            key: ctx.input(KEY),
            value: ctx.input(VALUE),
            bias: ctx.input(BIAS),
            key_padding_mask: ctx.input(KEY_PADDING_MASK),
            attention_bias: ctx.input(ATTENTION_BIAS),
            past_key: ctx.input(PAST_KEY),
            past_value: ctx.input(PAST_VALUE),
            past_sequence_length: ctx.input(PAST_SEQUENCE_LENGTH),
            cache_indirection: ctx.input(CACHE_INDIRECTION),
        };
        if inputs.query.shape().rank() == 5 {
            return Err(invalid("Packed QKV of shape (B, L, N, 3, H) not implemented for CPU"));
        }
        if inputs.key.is_some_and(|key| key.shape().rank() == 5) {
            return Err(invalid("Packed KV not implemented for CPU"));
        }
        let past_present_share_buffer =
            inputs.past_key.is_some() && inputs.past_sequence_length.is_some();
        let params = check_inputs(&inputs, self.base.num_heads, past_present_share_buffer)?;
        if params.past_present_share_buffer
            && (ctx.output_type(PRESENT_KEY).is_none() || ctx.output_type(PRESENT_VALUE).is_none())
        {
            return Err(invalid(
                "Shared past/present buffer requires both present_key and present_value outputs.",
            ));
        }
        let r = Run { inputs, params };
        let p = &r.params;
        let (b, n, s, l) =
            (p.batch_size, self.base.num_heads, p.sequence_length, p.kv_sequence_length);
        let mut output = vec![0.0f32; b * s * p.v_hidden_size];
        let bias = r.inputs.bias.map(Tensor::as_slice::<f32>).transpose()?;
        let parallel = ctx.parallel();
        let query = r.inputs.query.as_slice::<f32>()?;
        let q =
            maybe_transpose_to_bnsh_and_add_bias(parallel, (b, n, s, p.head_size), query, bias, 0)?;

        if p.qkv_format == QkvFormat::QKVBsnhBnshBnsh {
            // For cross attention with k and v in BNSH format, the bias of the key and the value is taken as zeros.
            let (Some(key), Some(value)) = (r.inputs.key, r.inputs.value) else {
                return Err(invalid("Input 'key' and 'value' are expected for cross attention"));
            };
            let kv = (q.as_slice(), key.as_slice::<f32>()?, value.as_slice::<f32>()?);
            self.attention(ctx, &r, kv, &mut output)?;
        } else {
            let (Some(key), Some(value)) = (r.inputs.key, r.inputs.value) else {
                return Err(invalid("Packed QKV of shape (B, L, N, 3, H) not implemented for CPU"));
            };
            let k_offset = p.hidden_size;
            let v_offset = 2 * p.hidden_size;
            let k = maybe_transpose_to_bnsh_and_add_bias(
                parallel,
                (b, n, l, p.head_size),
                key.as_slice::<f32>()?,
                bias,
                k_offset,
            )?;
            let v = maybe_transpose_to_bnsh_and_add_bias(
                parallel,
                (b, n, l, p.v_head_size),
                value.as_slice::<f32>()?,
                bias,
                v_offset,
            )?;
            let qkv = (q.as_slice(), k.as_slice(), v.as_slice());
            if self.use_flash(ctx, &r) {
                let l2_cache_size = self.options.l2_cache_size(ctx);
                self.flash((parallel, l2_cache_size), p, qkv, &mut output)?;
            } else if self.use_beams(&r)? {
                self.beams(ctx, &r, qkv, &mut output)?;
            } else {
                self.attention(ctx, &r, qkv, &mut output)?;
            }
        }
        ctx.required_output(0, shape(&[b, s, p.v_hidden_size])?)?
            .as_mut_slice::<f32>()?
            .copy_from_slice(&output);
        Ok(())
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// The kernel with `options`, which the tests set as the original's tests set its environment.
pub(super) fn create_with(
    info: &KernelInfo<'_>,
    options: Options,
) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(MultiHeadAttention {
        base: AttentionBase::new(info, false)?,
        options,
        kernel: crate::cpu::float_kernel(info),
    }))
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with(info, Options::detect())
}

/// Registers the kernel of MultiHeadAttention built by `create`.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register_with(
    registry: &mut KernelRegistry,
    create: KernelCreateFn,
) -> Result<(), KernelRegistryError> {
    registry.register(def(MULTI_HEAD_ATTENTION, &[DataType::F32]), create)
}

/// Registers the kernel of MultiHeadAttention.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    register_with(registry, create)
}
