// Origin: 2555e7914a6734f7e918f099b739e93b79759e7f63bf3bb26804aba3ae7caa63
// Origin: 8018d1ce88101d6aa9e92b59ec1c1f31a13a747505bda2ca9d1f826ccd4b5ebd
// Origin: 19e1c35c83f66f23cdf4572487a20a12ab718493443191590b6090a5fb9d9fe0
//! Attention of the standard domain (026 T258, FR-117), opsets 23 and 24, from the original's kernel on the CPU
//! (`attention.cc`, `attention.h` and the softmax of `attention_softmax.h`). For each batch entry and query head the
//! scores are `scale · Q·Kᵀ` (the keys of the head's group when there are fewer key heads, the past keys before the
//! new ones when there is a past state), then the softcap, then the mask (a boolean mask turned into 0 and the lowest
//! float, a causal mask laid over it), then the valid key length of `nonpad_kv_seqlen` (opset 24), then the softmax;
//! a query row with no key left gives zeros. The output is the scores times `V`. The optional fourth output copies the
//! scores at the stage `qk_matmul_output_mode` names. The products are those of `teseladb-infer-math`, the softmax
//! its function; the work goes over the job's threads by head as the original's thread pool splits it.
//!
//! The kernel is that of float; the original's 16-bit one stays out with its type.

use std::borrow::Cow;

use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};
use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelDefBuilder, KernelError, KernelInfo, KernelRegistry,
    KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Tensor, TensorShape};
use teseladb_infer_math::func::{self, SoftmaxMode};
use teseladb_infer_math::gemm::{Gemm, Transpose};
use teseladb_infer_math::platform::FloatKernel;

use super::attention_helper::{
    AttentionAttributes, AttentionDims, AttentionParameters, QkMatMulOutputMode,
    compute_output_shape,
};

/// The original's `mask_filter_value<float>()`: the lowest float, which a masked score takes.
const MASK_FILTER_VALUE: f32 = f32::MIN;
/// The plain softmax.
const SOFTMAX: SoftmaxMode = SoftmaxMode { log: false, smooth: false, sink: 0.0 };
/// The first opset of the kernel, and the one where `nonpad_kv_seqlen` comes in.
const OPSET_23: i64 = 23;
const OPSET_24: i64 = 24;
/// The inputs and outputs, by position.
const INPUT_ATTN_MASK: usize = 3;
const INPUT_PAST_KEY: usize = 4;
const INPUT_PAST_VALUE: usize = 5;
const INPUT_NONPAD_KV_SEQLEN: usize = 6;
const OUTPUT_PRESENT_KEY: usize = 1;
const OUTPUT_PRESENT_VALUE: usize = 2;
const OUTPUT_QK: usize = 3;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

fn math_error(e: impl std::fmt::Display) -> KernelError {
    invalid(e.to_string())
}

/// The values of the mask as the node gives them.
#[derive(Clone, Copy, Debug)]
pub(super) enum MaskData<'a> {
    /// Added to the scores.
    Float(&'a [f32]),
    /// `true` keeps a key, `false` masks it.
    Bool(&'a [bool]),
}

/// The mask and its dimensions.
#[derive(Clone, Copy, Debug)]
pub(super) struct Mask<'a> {
    pub(super) data: MaskData<'a>,
    pub(super) dims: &'a [usize],
}

/// The inputs of [`apply_attention`].
#[derive(Clone, Copy, Debug)]
pub(super) struct Inputs<'a> {
    pub(super) q: &'a [f32],
    pub(super) k: &'a [f32],
    pub(super) v: &'a [f32],
    pub(super) mask: Option<Mask<'a>>,
    pub(super) past_key: Option<&'a [f32]>,
    pub(super) past_value: Option<&'a [f32]>,
}

/// What [`apply_attention`] gives: the output and, when asked for, the present state and the scores.
#[derive(Clone, Debug)]
pub(super) struct Results {
    pub(super) y: Vec<f32>,
    pub(super) present_key: Option<Vec<f32>>,
    pub(super) present_value: Option<Vec<f32>>,
    pub(super) output_qk: Option<Vec<f32>>,
}

/// The work on one head: its index, its chunk and the matching chunk of a second buffer when there is one.
type HeadWork<'a> =
    dyn Fn(usize, &mut [f32], Option<&mut [f32]>) -> Result<(), KernelError> + Sync + 'a;

/// Runs `f` on each head's chunk of `width` elements of `data`, with the matching chunk of `extra` when there is one,
/// the heads split over the job's threads as the original's `TryParallelFor` splits them with the cost `cost` of a
/// head (`llm/attention.cc:431,750`).
fn for_each_head(
    parallel: &dyn Parallel,
    (data, extra): (&mut [f32], Option<&mut [f32]>),
    width: usize,
    cost: &TensorOpCost,
    f: &HeadWork<'_>,
) -> Result<(), KernelError> {
    // The checks of the parameters make every size positive (`attention_helper.rs`): the width of a head is.
    let heads = data.len() / width;
    let extras: Vec<Option<&mut [f32]>> = match extra {
        Some(e) => e.chunks_mut(width).map(Some).collect(),
        None => (0..heads).map(|_| None).collect(),
    };
    let mut items: Vec<_> = data.chunks_mut(width).zip(extras).enumerate().collect();
    let ranges = blocks(heads, cost, degree_of_parallelism(parallel));
    if ranges.len() <= 1 {
        return items.into_iter().try_for_each(|(i, (d, e))| f(i, d, e));
    }
    let mut groups = Vec::with_capacity(ranges.len());
    for range in ranges {
        let rest = items.split_off(range.len().min(items.len()));
        groups.push(items);
        items = rest;
    }
    let mut results = vec![Ok(()); groups.len()];
    let mut tasks: Vec<_> = groups
        .into_iter()
        .zip(results.iter_mut())
        .map(|(mut group, result)| {
            move || {
                *result =
                    std::mem::take(&mut group).into_iter().try_for_each(|(i, (d, e))| f(i, d, e));
            }
        })
        .collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
    drop(refs);
    drop(tasks);
    results.into_iter().collect()
}

/// The original's `ConcatStateChunk`: the chunk of head `head_i` of batch entry `batch_i` of the present state, its
/// past part first and then the new keys or values, these read from the 3D layout when `transposed`.
fn concat_state_chunk(
    past: Option<&[f32]>,
    chunk: &[f32],
    present: &mut [f32],
    (past_chunk, input_chunk, present_chunk): (usize, usize, usize),
    num_heads: usize,
    head_size: usize,
    (batch_i, head_i): (usize, usize),
    transposed: bool,
) {
    let i = batch_i * num_heads + head_i % num_heads;
    let start = &mut present[i * present_chunk..(i + 1) * present_chunk];
    let (head, rest) = start.split_at_mut(if past.is_some() { past_chunk } else { 0 });
    if let Some(past) = past {
        head.copy_from_slice(&past[i * past_chunk..(i + 1) * past_chunk]);
    }
    if transposed {
        let base = head_i * head_size + input_chunk * num_heads * batch_i;
        let rows = input_chunk / head_size;
        for (j, dest) in rest.chunks_mut(head_size).take(rows).enumerate() {
            let from = base + j * num_heads * head_size;
            dest.copy_from_slice(&chunk[from..from + head_size]);
        }
    } else {
        let len = present_chunk - past_chunk;
        rest[..len].copy_from_slice(&chunk[input_chunk * i..input_chunk * i + len]);
    }
}

/// The present state of keys or values `(B, N_kv, T, head size)`: each head's past and new rows.
fn present_state(
    p: &AttentionParameters<'_>,
    past: Option<&[f32]>,
    new: &[f32],
    head_size: usize,
) -> Vec<f32> {
    let past_chunk = p.past_sequence_length * head_size;
    let input_chunk = p.kv_sequence_length * head_size;
    let present_chunk = past_chunk + input_chunk;
    let mut present = vec![0.0f32; p.batch_size * p.kv_num_heads * present_chunk];
    for batch_i in 0..p.batch_size {
        for head_i in 0..p.kv_num_heads {
            concat_state_chunk(
                past,
                new,
                &mut present,
                (past_chunk, input_chunk, present_chunk),
                p.kv_num_heads,
                head_size,
                (batch_i, head_i),
                p.transpose_output,
            );
        }
    }
    present
}

/// The causal frontier of the original: whether the scores of query row `s` stop at key `past + s`.
fn is_causal(p: &AttentionParameters<'_>) -> bool {
    p.is_causal
        && if p.nonpad_kv_seqlen.is_some() {
            p.q_sequence_length > 1
        } else {
            !(p.q_sequence_length == 1 && p.past_sequence_length > 0)
        }
}

/// The mask the scores get, of `(mask batch, mask heads)` slices of `S × T`: the node's float mask as given, a
/// boolean one turned into 0 and the lowest float, with the causal mask laid over it when it is shared by the batch;
/// `None` when there is neither.
fn prepare_mask<'a>(
    p: &AttentionParameters<'_>,
    mask: Option<Mask<'a>>,
    causal: bool,
) -> (Option<Cow<'a, [f32]>>, usize, usize) {
    let dims = mask.map_or(&[][..], |m| m.dims);
    let mask_batch_size = if dims.len() < 4 { 1 } else { dims[0] };
    let mask_num_heads = match dims.len() {
        0..=2 => 1,
        3 => dims[0],
        _ => dims[1],
    };
    let (s, t) = (p.q_sequence_length, p.total_sequence_length);
    let shared_causal_overlay = causal && p.nonpad_kv_seqlen.is_none();
    let mut data: Cow<'a, [f32]> = match mask.map(|m| m.data) {
        None if !shared_causal_overlay => return (None, mask_batch_size, mask_num_heads),
        None => Cow::Owned(vec![0.0f32; s * t]),
        Some(MaskData::Bool(values)) => Cow::Owned(
            values.iter().map(|&keep| if keep { 0.0 } else { MASK_FILTER_VALUE }).collect(),
        ),
        Some(MaskData::Float(values)) => Cow::Borrowed(values),
    };
    if shared_causal_overlay {
        for slice in data.to_mut().chunks_mut(s * t) {
            for (row, scores) in slice.chunks_mut(t).enumerate() {
                let first = (p.past_sequence_length + row + 1).min(t);
                scores[first..].fill(MASK_FILTER_VALUE);
            }
        }
    }
    (Some(data), mask_batch_size, mask_num_heads)
}

/// Copies `scores` to the fourth output when the mode asks for this `stage`.
fn snapshot(
    out_qk: &mut Option<&mut [f32]>,
    mode: QkMatMulOutputMode,
    stage: QkMatMulOutputMode,
    scores: &[f32],
) {
    // The fourth output is there exactly when the mode names a stage.
    if let Some(out) = out_qk.as_deref_mut().filter(|_| mode == stage) {
        out.copy_from_slice(scores);
    }
}

/// Whether a value of the mask masks its key: the lowest float or minus infinity.
fn masks_key(value: f32) -> bool {
    value == MASK_FILTER_VALUE || (value.is_infinite() && value < 0.0)
}

/// The original's `ComputeAttentionProbs`: the probabilities `(B, N_q, S, T)` and, when asked for, the scores at the
/// stage of the mode in `output_qk`. `present_key` holds the keys of each head with their past.
fn compute_attention_probs(
    kernel: FloatKernel,
    parallel: &dyn Parallel,
    p: &AttentionParameters<'_>,
    inputs: &Inputs<'_>,
    present_key: Option<&[f32]>,
    output_qk: Option<&mut [f32]>,
) -> Result<Vec<f32>, KernelError> {
    let (s, t, h) = (p.q_sequence_length, p.total_sequence_length, p.head_size);
    let (qn, kvn) = (p.q_num_heads, p.kv_num_heads);
    let causal = is_causal(p);
    let (mask, mask_batch_size, mask_num_heads) = prepare_mask(p, inputs.mask, causal);
    let mask = mask.as_deref();
    let st = s * t;
    let (q_chunk, k_chunk) = (s * h, p.kv_sequence_length * h);
    let present_chunk = t * h;
    let transposed_k = p.transpose_output && present_key.is_none();
    let mode = p.qk_matmul_output_mode;
    let softcap_active = p.softcap > 0.0;
    let mut probs = vec![0.0f32; p.batch_size * qn * st];
    // `llm/attention.cc:320-335`: the cost of one head's product of Q by K.
    let f32_bytes = size_of::<f32>() as f64;
    let copy_key = if present_key.is_some() { present_chunk as f64 * f32_bytes } else { 0.0 };
    let cost = TensorOpCost {
        bytes_loaded: ((s + t) * h) as f64 * f32_bytes + copy_key,
        bytes_stored: st as f64 * f32_bytes + copy_key,
        compute_cycles: (2 * h * st) as f64,
    };
    for_each_head(parallel, (&mut probs, output_qk), st, &cost, &|i, out, out_qk| {
        let (batch_i, head_i) = (i / qn, i % qn);
        let mask_slice = mask.map(|m| {
            let at = st * (head_i % mask_num_heads + (batch_i % mask_batch_size) * mask_num_heads);
            &m[at..at + st]
        });
        // The key head of a group of query heads.
        let head_ki = head_i * kvn / qn;
        let ki = batch_i * kvn + head_ki;
        let (k, ldb) = match present_key {
            Some(present) => (&present[ki * present_chunk..(ki + 1) * present_chunk], h),
            None if transposed_k => (&inputs.k[k_chunk * kvn * batch_i + head_ki * h..], h * kvn),
            None => (&inputs.k[k_chunk * ki..k_chunk * (ki + 1)], h),
        };
        let (q, lda) = if p.transpose_output {
            (&inputs.q[q_chunk * qn * batch_i + head_i * h..], h * qn)
        } else {
            (&inputs.q[q_chunk * i..q_chunk * (i + 1)], h)
        };
        let mut out_qk = out_qk;
        let snapshot_needs_pre_mask = out_qk.is_some()
            && matches!(mode, QkMatMulOutputMode::Qk | QkMatMulOutputMode::PostSoftCap);
        // Without a softcap the mask goes into the product as its `C`, as the original does.
        let fold_mask = mask_slice.is_some() && !softcap_active && !snapshot_needs_pre_mask;
        let beta = match mask_slice {
            Some(m) if fold_mask => {
                out.copy_from_slice(m);
                1.0
            }
            _ => 0.0,
        };
        Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::Yes,
            m: s,
            n: t,
            k: h,
            alpha: p.scale,
            a: q,
            lda,
            b: k,
            ldb,
            beta,
        }
        .run(kernel, out, t)
        .map_err(math_error)?;
        snapshot(&mut out_qk, mode, QkMatMulOutputMode::Qk, out);
        if softcap_active {
            // The original's `MlasComputeSoftcap` of float.
            out.iter_mut().for_each(|x| *x = (*x / p.softcap).tanh() * p.softcap);
        }
        snapshot(&mut out_qk, mode, QkMatMulOutputMode::PostSoftCap, out);
        if let Some(m) = mask_slice
            && !fold_mask
        {
            out.iter_mut().zip(m).for_each(|(x, y)| *x += y);
        }
        let first_masked = p.nonpad_kv_seqlen.map(|nonpad| {
            let valid = nonpad[batch_i];
            let rows: Vec<usize> = (0..s)
                .map(|row| {
                    let mut first = valid;
                    if causal {
                        let frontier = row as i64 + valid - s as i64 + 1;
                        first = first.min(frontier.max(0));
                    }
                    // In [0, T]: the helper checked each valid length.
                    let first = first as usize;
                    out[row * t + first..(row + 1) * t].fill(MASK_FILTER_VALUE);
                    first
                })
                .collect();
            rows
        });
        snapshot(&mut out_qk, mode, QkMatMulOutputMode::PostMaskBias, out);
        let guard = mask_slice.is_some() || first_masked.is_some();
        let fully_masked: Vec<bool> = if guard {
            (0..s)
                .map(|row| {
                    let frontier = first_masked.as_ref().map_or(t, |f| f[row]);
                    let has_unmasked_key = match mask_slice {
                        None => frontier > 0,
                        Some(m) => m[row * t..row * t + frontier].iter().any(|&x| !masks_key(x)),
                    };
                    !has_unmasked_key
                })
                .collect()
        } else {
            Vec::new()
        };
        let scores = out.to_vec();
        func::softmax(kernel, &scores, out, t, SOFTMAX).map_err(math_error)?;
        for (row, &masked) in fully_masked.iter().enumerate() {
            if masked {
                out[row * t..(row + 1) * t].fill(0.0);
            }
        }
        snapshot(&mut out_qk, mode, QkMatMulOutputMode::PostSoftMax, out);
        Ok(())
    })?;
    Ok(probs)
}

/// The original's `ComputeVxAttentionScore`: the output, `(B, N_q, S, H_v)` or in the 3D layout
/// `(B, S, N_q × H_v)`, from the probabilities and the values; `present_value` holds the values of each head with
/// their past.
fn compute_vx_attention_score(
    kernel: FloatKernel,
    parallel: &dyn Parallel,
    p: &AttentionParameters<'_>,
    probs: &[f32],
    v: &[f32],
    present_value: Option<&[f32]>,
) -> Result<Vec<f32>, KernelError> {
    let (s, t, hv) = (p.q_sequence_length, p.total_sequence_length, p.v_head_size);
    let (qn, kvn) = (p.q_num_heads, p.kv_num_heads);
    let v_chunk = p.kv_sequence_length * hv;
    let present_chunk = t * hv;
    let transposed_v = p.transpose_output && present_value.is_none();
    let mut heads = vec![0.0f32; p.batch_size * qn * s * hv];
    // `llm/attention.cc:722-733`: the cost of one head's product by V and of its copy into the output.
    let f32_bytes = size_of::<f32>() as f64;
    let copy = (s * hv) as f64 * f32_bytes;
    let cost = TensorOpCost {
        bytes_loaded: ((s + hv) * t) as f64 * f32_bytes + copy,
        bytes_stored: (s * hv) as f64 * f32_bytes + copy,
        compute_cycles: (2 * s * hv * t) as f64,
    };
    for_each_head(parallel, (&mut heads, None), s * hv, &cost, &|i, out, _| {
        let (batch_i, head_i) = (i / qn, i % qn);
        let head_vi = head_i * kvn / qn;
        let vi = batch_i * kvn + head_vi;
        let (values, ldb) = match present_value {
            Some(present) => (&present[vi * present_chunk..(vi + 1) * present_chunk], hv),
            None if transposed_v => (&v[v_chunk * kvn * batch_i + head_vi * hv..], hv * kvn),
            None => (&v[v_chunk * vi..v_chunk * (vi + 1)], hv),
        };
        Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::No,
            m: s,
            n: hv,
            k: t,
            alpha: 1.0,
            a: &probs[i * s * t..(i + 1) * s * t],
            lda: t,
            b: values,
            ldb,
            beta: 0.0,
        }
        .run(kernel, out, hv)
        .map_err(math_error)
    })?;
    if !p.transpose_output {
        return Ok(heads);
    }
    // The 3D layout: the heads of a token side by side, as the original's product writes them with `ldc = N_q · H_v`.
    let mut y = vec![0.0f32; heads.len()];
    for (i, head) in heads.chunks(s * hv).enumerate() {
        let (batch_i, head_i) = (i / qn, i % qn);
        for (row, values) in head.chunks(hv).enumerate() {
            let at = ((batch_i * s + row) * qn + head_i) * hv;
            y[at..at + hv].copy_from_slice(values);
        }
    }
    Ok(y)
}

/// The original's `AttentionBase::ApplyAttention`: the output and, as the node asks for them, the present keys and
/// values and the scores.
pub(super) fn apply_attention(
    kernel: FloatKernel,
    parallel: &dyn Parallel,
    p: &AttentionParameters<'_>,
    inputs: &Inputs<'_>,
    (wants_present_key, wants_present_value): (bool, bool),
) -> Result<Results, KernelError> {
    if inputs.past_key.is_some() && !wants_present_key {
        return Err(invalid(
            "The implementation does not support past_key provided and present_key being null.",
        ));
    }
    if inputs.past_value.is_some() && !wants_present_value {
        return Err(invalid(
            "The implementation does not support past_value provided and present_value being null.",
        ));
    }
    let present_key =
        wants_present_key.then(|| present_state(p, inputs.past_key, inputs.k, p.head_size));
    let mut output_qk = (p.qk_matmul_output_mode != QkMatMulOutputMode::None).then(|| {
        vec![0.0f32; p.batch_size * p.q_num_heads * p.q_sequence_length * p.total_sequence_length]
    });
    let probs = compute_attention_probs(
        kernel,
        parallel,
        p,
        inputs,
        present_key.as_deref(),
        output_qk.as_deref_mut(),
    )?;
    let present_value =
        wants_present_value.then(|| present_state(p, inputs.past_value, inputs.v, p.v_head_size));
    let y = compute_vx_attention_score(
        kernel,
        parallel,
        p,
        &probs,
        inputs.v,
        present_value.as_deref(),
    )?;
    Ok(Results { y, present_key, present_value, output_qk })
}

/// The kernel: the operator's attributes.
struct Attention {
    is_causal: bool,
    kv_num_heads: usize,
    q_num_heads: usize,
    qk_matmul_output_mode: QkMatMulOutputMode,
    scale: f32,
    softcap: f32,
    kernel: FloatKernel,
}

/// A number of heads; a negative one counts as not given, as the original's 4D path reads it.
fn heads_attr(info: &KernelInfo<'_>, name: &str) -> Result<usize, KernelError> {
    Ok(usize::try_from(info.attr_int_or(name, 0)?).unwrap_or(0))
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let mode = info.attr_int_or("qk_matmul_output_mode", 0)?;
    let has_output_qk = info.node().outputs.get(OUTPUT_QK).is_some_and(Option::is_some);
    let qk_matmul_output_mode = if has_output_qk {
        QkMatMulOutputMode::from_attribute(mode)
    } else {
        Some(QkMatMulOutputMode::None)
    }
    .ok_or_else(|| invalid("qk_matmul_output_mode must be -1 (absent), 0, 1, 2, or 3."))?;
    let scale = info.attr_float_or("scale", f32::NAN)?;
    if !(scale > 0.0 || scale.is_nan()) {
        return Err(invalid("scale must be greater than 0 if specified"));
    }
    Ok(Box::new(Attention {
        is_causal: info.attr_int_or("is_causal", 0)? == 1,
        kv_num_heads: heads_attr(info, "kv_num_heads")?,
        q_num_heads: heads_attr(info, "q_num_heads")?,
        qk_matmul_output_mode,
        scale,
        softcap: info.attr_float_or("softcap", 0.0)?,
        kernel: crate::cpu::float_kernel(info),
    }))
}

fn shape(dims: &[usize]) -> Result<TensorShape, KernelError> {
    TensorShape::new(dims).map_err(math_error)
}

/// The mask input as floats or booleans.
fn mask_of<'a>(t: &'a Tensor<'a>) -> Result<Mask<'a>, KernelError> {
    let data = match t.dtype() {
        DataType::Bool => MaskData::Bool(t.as_slice::<bool>()?),
        _ => MaskData::Float(t.as_slice::<f32>()?),
    };
    Ok(Mask { data, dims: t.shape().dims() })
}

/// Writes `values` into output `index` of `dims` when the node produces it.
fn write_output(
    ctx: &mut KernelContext<'_>,
    index: usize,
    dims: &[usize],
    values: Option<&[f32]>,
) -> Result<(), KernelError> {
    if let (Some(values), Some(out)) = (values, ctx.output(index, shape(dims)?)?) {
        out.as_mut_slice::<f32>()?.copy_from_slice(values);
    }
    Ok(())
}

impl OpKernel for Attention {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let (q, k, v) = (ctx.required_input(0)?, ctx.required_input(1)?, ctx.required_input(2)?);
        let attn_mask = ctx.input(INPUT_ATTN_MASK);
        let past_key = ctx.input(INPUT_PAST_KEY);
        let past_value = ctx.input(INPUT_PAST_VALUE);
        let nonpad = ctx.input(INPUT_NONPAD_KV_SEQLEN);
        let nonpad_values = nonpad.map(|t| t.as_slice::<i64>()).transpose()?;
        let dims = AttentionDims {
            q: q.shape().dims(),
            k: k.shape().dims(),
            v: v.shape().dims(),
            attn_mask: attn_mask.map(|t| t.shape().dims()),
            past_key: past_key.map(|t| t.shape().dims()),
            past_value: past_value.map(|t| t.shape().dims()),
            nonpad_kv_seqlen: nonpad
                .zip(nonpad_values)
                .map(|(t, values)| (t.shape().dims(), values)),
        };
        let attributes = AttentionAttributes {
            is_causal: self.is_causal,
            softcap: self.softcap,
            qk_matmul_output_mode: self.qk_matmul_output_mode,
            kv_num_heads: self.kv_num_heads,
            q_num_heads: self.q_num_heads,
            scale: self.scale,
        };
        let (p, shapes) = compute_output_shape(&dims, &attributes)?;
        let inputs = Inputs {
            q: q.as_slice::<f32>()?,
            k: k.as_slice::<f32>()?,
            v: v.as_slice::<f32>()?,
            mask: attn_mask.map(mask_of).transpose()?,
            past_key: past_key.map(|t| t.as_slice::<f32>()).transpose()?,
            past_value: past_value.map(|t| t.as_slice::<f32>()).transpose()?,
        };
        let wants = (
            ctx.output_type(OUTPUT_PRESENT_KEY).is_some(),
            ctx.output_type(OUTPUT_PRESENT_VALUE).is_some(),
        );
        let results = apply_attention(self.kernel, ctx.parallel(), &p, &inputs, wants)?;
        ctx.required_output(0, shape(&shapes.y)?)?
            .as_mut_slice::<f32>()?
            .copy_from_slice(&results.y);
        write_output(ctx, OUTPUT_PRESENT_KEY, &shapes.present_key, results.present_key.as_deref())?;
        write_output(
            ctx,
            OUTPUT_PRESENT_VALUE,
            &shapes.present_value,
            results.present_value.as_deref(),
        )?;
        write_output(ctx, OUTPUT_QK, &shapes.output_qk, results.output_qk.as_deref())
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// Registers the kernels of Attention: opset 23 alone and opset 24 on, float, the mask boolean or float.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let def = |builder: KernelDefBuilder| {
        builder
            .type_constraint("T1", &[DataType::F32])
            .type_constraint("T2", &[DataType::F32])
            .type_constraint("U", &[DataType::Bool, DataType::F32])
            .build()
    };
    registry.register(
        def(KernelDef::builder("Attention").since_versions(OPSET_23, OPSET_23)),
        create,
    )?;
    registry.register(def(KernelDef::builder("Attention").since_version(OPSET_24)), create)
}
