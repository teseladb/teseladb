// Origin: 7202d2334ed4aab62e2cfb98a6fa1bb3f82e3f7ba0e3cfed60109d996285b019
// Origin: 4a87f03b569024d75367d775577dde71841ad6c57d8a4228be469f9419650cf4
//! The attention of the CPU kernels, from the original's `AttentionCPUBase::ApplyAttention` (`attention_cpu_base.h`)
//! and its helpers (`attention_helper.h`): the scores `Q·Kᵀ` scaled, plus the mask and the attention bias, through a
//! softmax, times `V`. The past keys and values go before the new ones in the present state. The products are those of
//! `teseladb-infer-math` and the softmax its function; the work goes over the job's threads by head as the original's
//! thread pool splits it. [`apply_attention_with_beams`] is the original's `ApplyAttentionWithBeams`, which
//! MultiHeadAttention runs for one new token over a past shared with the present and a cache of beams.

use teseladb_infer::exec::parallel::{
    TensorOpCost, blocks, degree_of_parallelism, try_parallel_for_result,
};
use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer_math::func::{self, SoftmaxMode};
use teseladb_infer_math::gemm::{Gemm, Transpose, gemm_batch};
use teseladb_infer_math::inplace::{Region, StridedMut, split_regions};
use teseladb_infer_math::platform::FloatKernel;

use super::attention_base::AttentionBase;

/// The plain softmax.
const SOFTMAX: SoftmaxMode = SoftmaxMode { log: false, smooth: false, sink: 0.0 };

pub(crate) fn math_error(e: impl std::fmt::Display) -> KernelError {
    KernelError::Invalid(e.to_string())
}

/// Runs `f` on each chunk of `width` elements of `data` with its index, the chunks in stretches over the job's threads.
pub(crate) fn for_each_chunk(
    parallel: &dyn Parallel,
    data: &mut [f32],
    width: usize,
    f: &(dyn Fn(usize, &mut [f32]) -> Result<(), KernelError> + Sync),
) -> Result<(), KernelError> {
    if width == 0 || data.is_empty() {
        return Ok(());
    }
    let chunks = data.len() / width;
    let threads = parallel.degree_of_parallelism();
    if threads <= 1 || chunks <= 1 {
        return data.chunks_mut(width).enumerate().try_for_each(|(i, c)| f(i, c));
    }
    let per_task = chunks.div_ceil(threads);
    let mut results = vec![Ok(()); chunks.div_ceil(per_task)];
    let mut tasks: Vec<_> = data
        .chunks_mut(width * per_task)
        .zip(results.iter_mut())
        .enumerate()
        .map(|(task, (block, result))| {
            move || {
                *result = block
                    .chunks_mut(width)
                    .enumerate()
                    .try_for_each(|(i, c)| f(task * per_task + i, c));
            }
        })
        .collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
    drop(tasks);
    results.into_iter().collect()
}

/// How the chunks of a step split over the job's threads, as the original's step splits them.
pub(super) enum ChunkSplit {
    /// `TryParallelFor` over the chunks with the cost of one.
    Cost(TensorOpCost),
}

/// The work on one chunk: its index, the chunk and the matching chunk of the extra output.
pub(super) type ChunkWork<'a> =
    dyn Fn(usize, &mut [f32], Option<&mut [f32]>) -> Result<(), KernelError> + Sync + 'a;

/// Runs `f` on each chunk of `width` elements of `data` with its index and the matching chunk of `extra` when there
/// is one, the chunks split over the job's threads by `split`.
pub(super) fn for_each_chunk_split(
    parallel: &dyn Parallel,
    chunks: (&mut [f32], Option<&mut [f32]>),
    width: usize,
    split: &ChunkSplit,
    f: &ChunkWork<'_>,
) -> Result<(), KernelError> {
    for_each_chunk_split_widths(parallel, chunks, (width, width), split, f)
}

/// [`for_each_chunk_split`] with chunks of `extra_width` elements in the extra output.
pub(super) fn for_each_chunk_split_widths(
    parallel: &dyn Parallel,
    (data, extra): (&mut [f32], Option<&mut [f32]>),
    (width, extra_width): (usize, usize),
    split: &ChunkSplit,
    f: &ChunkWork<'_>,
) -> Result<(), KernelError> {
    if width == 0 || data.is_empty() {
        return Ok(());
    }
    let chunks = data.len() / width;
    let threads = degree_of_parallelism(parallel);
    let ranges = match split {
        ChunkSplit::Cost(cost) => blocks(chunks, cost, threads),
    };
    let run = |first: usize, block: &mut [f32], mut extra: Option<&mut [f32]>| {
        block.chunks_mut(width).enumerate().try_for_each(|(i, c)| {
            let e = extra.as_deref_mut().map(|e| &mut e[i * extra_width..(i + 1) * extra_width]);
            f(first + i, c, e)
        })
    };
    if ranges.len() <= 1 {
        return run(0, data, extra);
    }
    let mut results = vec![Ok(()); ranges.len()];
    let (mut rest, mut extra_rest) = (data, extra);
    let mut tasks = Vec::with_capacity(ranges.len());
    for (range, result) in ranges.into_iter().zip(results.iter_mut()) {
        let (block, tail) = std::mem::take(&mut rest).split_at_mut(range.len() * width);
        rest = tail;
        let mut extra_block = match extra_rest.take() {
            Some(e) => {
                let (head, tail) = e.split_at_mut(range.len() * extra_width);
                extra_rest = Some(tail);
                Some(head)
            }
            None => None,
        };
        tasks.push(move || *result = run(range.start, &mut *block, extra_block.take()));
    }
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
    drop(refs);
    drop(tasks);
    results.into_iter().collect()
}

/// Runs `f` on each item of `items` with its index, the items split over the job's threads by the cost of one as the
/// original's `TryParallelFor` splits its units; each block owns its items.
pub(super) fn for_each_item<T: Send>(
    parallel: &dyn Parallel,
    items: &mut [T],
    cost: &TensorOpCost,
    f: &(dyn Fn(usize, &mut T) -> Result<(), KernelError> + Sync),
) -> Result<(), KernelError> {
    try_parallel_for_result(parallel, items, 1, cost, |units, block| {
        block.iter_mut().enumerate().try_for_each(|(j, item)| f(units.start + j, item))
    })
}

/// The rows of each head `i` (batch by head) of an output `(B, S, N · H_v)` whose rows are `ld` apart: `S` rows of
/// `H_v` elements from `(batch · S) · ld + head · H_v`, written in place by the head's task as the original's
/// `ComputeVxAttentionScore` writes them (`attention_cpu_base.h:563-574`, `gqa_attention_base.h:1646-1651`).
///
/// # Errors
///
/// [`KernelError::Invalid`] when the output does not hold the rows.
pub(super) fn head_rows(
    output: &mut [f32],
    (bh, n, s, hv): (usize, usize, usize, usize),
    ld: usize,
) -> Result<Vec<StridedMut<'_, f32>>, KernelError> {
    let regions: Vec<Region> = (0..bh)
        .map(|i| Region { offset: (i / n * s) * ld + i % n * hv, rows: s, cols: hv, ld })
        .collect();
    split_regions(output, &regions).map_err(|e| KernelError::Invalid(format!("{e:?}")))
}

/// `rows` of `width` elements into the rows of `view`.
pub(super) fn copy_rows(rows: &[f32], width: usize, view: &mut StridedMut<'_, f32>) {
    // Rows of no elements leave `rows` empty and the view with nothing to write.
    for (j, row) in rows.chunks(width.max(1)).enumerate() {
        view.row_mut(j).copy_from_slice(row);
    }
}

/// The softmax of each row of `width` elements of `rows`, in place, split over the job's threads by the math
/// library as the original's `MlasComputeSoftmax` (`mlas/lib/compute.cpp:1063-1079`).
pub(super) fn softmax_threaded_in_place(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    rows: &mut [f32],
    width: usize,
) -> Result<(), KernelError> {
    if rows.is_empty() || width == 0 {
        return Ok(());
    }
    let input = rows.to_vec();
    func::softmax_threaded(parallel, kernel, &input, rows, width, SOFTMAX).map_err(math_error)
}

/// The softmax of each row of `width` elements of `rows`, in place.
pub(crate) fn softmax_in_place(
    kernel: FloatKernel,
    rows: &mut [f32],
    width: usize,
) -> Result<(), KernelError> {
    let input = rows.to_vec();
    func::softmax(kernel, &input, rows, width, SOFTMAX).map_err(math_error)
}

/// The mask of a run: its values, its shape, and how the scores of the run read it.
pub(crate) struct MaskIndex<'a> {
    pub(crate) data: &'a [i32],
    pub(crate) dims: &'a [usize],
}

/// The attention bias of a run, `(B or 1, N or 1, S, T)`.
pub(crate) struct AttentionBias<'a> {
    pub(crate) data: &'a [f32],
    pub(crate) dims: &'a [usize],
}

/// The inputs of [`apply_attention`]: `Q` of `(B, N, S, H)`, `K` of `(B, N, L, H)` and `V` of `(B, N, L, H_v)`, and the
/// past keys and values of `(B, N, P, H)` and `(B, N, P, H_v)`.
pub(crate) struct Inputs<'a> {
    pub(crate) q: &'a [f32],
    pub(crate) k: &'a [f32],
    pub(crate) v: &'a [f32],
    pub(crate) mask_index: Option<MaskIndex<'a>>,
    pub(crate) past_key: Option<&'a [f32]>,
    pub(crate) past_value: Option<&'a [f32]>,
    pub(crate) attention_bias: Option<AttentionBias<'a>>,
    pub(crate) batch_size: usize,
    pub(crate) sequence_length: usize,
    pub(crate) kv_sequence_length: usize,
    pub(crate) past_sequence_length: usize,
    pub(crate) qk_head_size: usize,
    pub(crate) v_head_size: usize,
    pub(crate) v_hidden_size: usize,
}

/// The outputs of [`apply_attention`]: the output `(B, S, D_v)`, the present keys and values `(B, N, T, H)` and
/// `(B, N, T, H_v)`, and the scores before the softmax `(B, N, S, T)`, each when the node asks for it.
pub(crate) struct Outputs<'a> {
    pub(crate) output: &'a mut [f32],
    pub(crate) present_key: Option<&'a mut [f32]>,
    pub(crate) present_value: Option<&'a mut [f32]>,
    pub(crate) output_qk: Option<&'a mut [f32]>,
}

/// The original's `PreparePaddingMask`: a mask of `(B, T)` from a 1D mask or a 2D mask of the keys.
fn prepare_padding_mask(
    mask: &MaskIndex<'_>,
    mask_data: &mut [f32],
    batch_size: usize,
    all_sequence_length: usize,
    mask_filter_value: f32,
) {
    let is_raw_attention_mask = mask.dims.len() == 2;
    let has_mask_start_position = mask.dims.len() == 1 && mask.dims[0] == 2 * batch_size;
    for (b_i, p_mask) in mask_data.chunks_mut(all_sequence_length).take(batch_size).enumerate() {
        fill_batch_mask(
            mask,
            p_mask,
            b_i,
            batch_size,
            is_raw_attention_mask,
            has_mask_start_position,
            mask_filter_value,
        );
    }
}

/// The mask of the keys of batch `b_i` into `p_mask` of `T`: from the 2D mask, or from the end and start of the 1D
/// mask, clamped to `[0, T]`.
fn fill_batch_mask(
    mask: &MaskIndex<'_>,
    p_mask: &mut [f32],
    b_i: usize,
    batch_size: usize,
    is_raw_attention_mask: bool,
    has_mask_start_position: bool,
    mask_filter_value: f32,
) {
    let all = p_mask.len();
    if is_raw_attention_mask {
        let raw_mask = &mask.data[b_i * all..(b_i + 1) * all];
        for (p, &m) in p_mask.iter_mut().zip(raw_mask) {
            *p = if m > 0 { 0.0 } else { mask_filter_value };
        }
        return;
    }
    let clamp = |v: i32| usize::try_from(v.max(0)).unwrap_or(0).min(all);
    let end_position = clamp(mask.data[b_i]);
    p_mask[end_position..].fill(mask_filter_value);
    if has_mask_start_position {
        let start_position = clamp(mask.data[b_i + batch_size]);
        p_mask[..start_position].fill(mask_filter_value);
    }
}

/// The original's `PrepareMask`: a mask of `(B, S, T)` from the mask of the node, with the causal mask merged in.
fn prepare_mask(
    mask: Option<&MaskIndex<'_>>,
    mask_data: &mut [f32],
    causal: bool,
    (batch_size, sequence_length, past_sequence_length): (usize, usize, usize),
    all_sequence_length: usize,
    mask_filter_value: f32,
) -> Result<(), KernelError> {
    let apply_causal = |p_mask: &mut [f32]| {
        for s_i in 0..sequence_length.saturating_sub(1) {
            let row = &mut p_mask[s_i * all_sequence_length..(s_i + 1) * all_sequence_length];
            row[past_sequence_length + s_i + 1..].fill(f32::MIN);
        }
    };
    let batch_mask = sequence_length * all_sequence_length;
    if let Some(mask) = mask {
        if mask.dims.len() == 4 {
            return Err(KernelError::Invalid(
                "4D mask in attention cpu kernel is not supported".into(),
            ));
        }
        if mask.dims.len() == 3 {
            for (p, &m) in mask_data.iter_mut().zip(mask.data) {
                *p = if m > 0 { 0.0 } else { mask_filter_value };
            }
            if causal {
                mask_data.chunks_mut(batch_mask).take(batch_size).for_each(&apply_causal);
            }
            return Ok(());
        }
    }
    let is_raw_attention_mask = mask.is_some_and(|m| m.dims.len() == 2);
    let has_mask_start_position =
        mask.is_some_and(|m| m.dims.len() == 1 && m.dims[0] == 2 * batch_size);
    for (b_i, p_mask) in mask_data.chunks_mut(batch_mask).take(batch_size).enumerate() {
        if let Some(mask) = mask {
            fill_batch_mask(
                mask,
                &mut p_mask[..all_sequence_length],
                b_i,
                batch_size,
                is_raw_attention_mask,
                has_mask_start_position,
                mask_filter_value,
            );
        }
        let (first, rest) = p_mask.split_at_mut(all_sequence_length);
        for row in rest.chunks_mut(all_sequence_length) {
            row.copy_from_slice(first);
        }
        if causal {
            apply_causal(p_mask);
        }
    }
    Ok(())
}

/// The original's `ConcatStateChunk` for every head: the past chunk of each head and then its new chunk, into the
/// present, which the products then read.
fn concat_state(
    past: Option<&[f32]>,
    chunk: &[f32],
    present: &mut [f32],
    past_chunk: usize,
    present_chunk: usize,
) {
    let new_chunk = present_chunk - past_chunk;
    // Heads of size zero have chunks of no values and an empty present, with no chunks to fill.
    for (i, out) in present.chunks_mut(present_chunk.max(1)).enumerate() {
        if let Some(past) = past {
            out[..past_chunk].copy_from_slice(&past[i * past_chunk..(i + 1) * past_chunk]);
        }
        out[past_chunk..].copy_from_slice(&chunk[i * new_chunk..(i + 1) * new_chunk]);
    }
}

/// The keys or values of every head with the past ones before them: into the present when the node asks for it, else
/// into a buffer of the run; the new ones as they are when there is neither past nor present.
fn with_past<'a>(
    new: &'a [f32],
    past: Option<&[f32]>,
    present: Option<&'a mut [f32]>,
    scratch: &'a mut Vec<f32>,
    (heads, past_length, total_length, head_size): (usize, usize, usize, usize),
) -> &'a [f32] {
    let (past_chunk, present_chunk) = (past_length * head_size, total_length * head_size);
    match present {
        Some(present) => {
            concat_state(past, new, present, past_chunk, present_chunk);
            present
        }
        None if past.is_some() => {
            scratch.resize(heads * present_chunk, 0.0);
            concat_state(past, new, scratch, past_chunk, present_chunk);
            scratch
        }
        None => new,
    }
}

/// The original's `ApplyAttention`.
///
/// # Errors
///
/// [`KernelError::Invalid`] for a 4D mask, which the CPU kernel does not take.
pub(crate) fn apply_attention(
    base: &AttentionBase,
    kernel: FloatKernel,
    parallel: &dyn Parallel,
    a: &Inputs<'_>,
    o: Outputs<'_>,
) -> Result<(), KernelError> {
    let (b, s, l, p) =
        (a.batch_size, a.sequence_length, a.kv_sequence_length, a.past_sequence_length);
    let n = base.num_heads;
    let t = p + l;
    if t == 0 {
        o.output.fill(0.0);
        return Ok(());
    }
    let causal = base.is_unidirectional && s > 1;
    let mask = a.mask_index.as_ref();
    let padding_mask_only =
        mask.is_some_and(|m| !causal && (m.dims.len() == 1 || m.dims.len() == 2));
    let mut mask_data = Vec::new();
    let (mut mask_batch_stride, mut mask_seq_stride) = (0, 0);
    if mask.is_some() || causal {
        let mask_rows = if padding_mask_only { b } else { b * s };
        mask_data = vec![0.0f32; mask_rows * t];
        mask_batch_stride = if padding_mask_only { t } else { s * t };
        mask_seq_stride = if padding_mask_only { 0 } else { t };
        match mask {
            Some(m) if padding_mask_only => {
                prepare_padding_mask(m, &mut mask_data, b, t, base.mask_filter_value);
            }
            _ => prepare_mask(mask, &mut mask_data, causal, (b, s, p), t, base.mask_filter_value)?,
        }
    }
    let scale = if base.scale == 0.0 { 1.0 / (a.qk_head_size as f32).sqrt() } else { base.scale };
    let head_size = if a.qk_head_size == 0 { a.v_head_size } else { a.qk_head_size };
    let bh = b * n;

    // Step 1: probs(B, N, S, T) = scale · Q × Kᵀ, the keys with the past ones before them.
    let mut key_scratch = Vec::new();
    let keys = with_past(a.k, a.past_key, o.present_key, &mut key_scratch, (bh, p, t, head_size));
    let mut probs = vec![0.0f32; bh * s * t];
    // `bert/attention_cpu_base.h:363-368`: the products go to `MlasGemmBatch`, which splits them.
    let products: Vec<Gemm<'_, f32>> = (0..bh)
        .map(|i| Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::Yes,
            m: s,
            n: t,
            k: head_size,
            alpha: scale,
            a: &a.q[i * s * head_size..(i + 1) * s * head_size],
            lda: head_size,
            b: &keys[i * t * head_size..(i + 1) * t * head_size],
            ldb: head_size,
            beta: 0.0,
        })
        .collect();
    if s * t > 0 {
        let outputs = probs.chunks_mut(s * t).collect();
        gemm_batch(parallel, kernel, &products, outputs, t).map_err(math_error)?;
    }

    // Step 2: probs = softmax(probs + mask + attention bias), the scores before the softmax copied out when asked.
    if bh > 0 && s > 0 {
        if mask_data.is_empty() && a.attention_bias.is_none() && o.output_qk.is_none() {
            // `bert/attention_cpu_base.h:417-420`: the softmax of the math library over every row.
            softmax_threaded_in_place(parallel, kernel, &mut probs, t)?;
        } else {
            // `bert/attention_cpu_base.h:426-436`: one pass per row adds the mask and the bias, copies the scores
            // out when asked and takes the softmax, split by the cost of a row.
            let mask_data = &mask_data;
            let addends =
                usize::from(!mask_data.is_empty()) + usize::from(a.attention_bias.is_some());
            let row_bytes = (t * size_of::<f32>()) as f64;
            let row_cost = ChunkSplit::Cost(TensorOpCost {
                bytes_loaded: row_bytes * (1 + addends) as f64,
                bytes_stored: row_bytes * if o.output_qk.is_some() { 2.0 } else { 1.0 },
                compute_cycles: (t * (addends + 6)) as f64,
            });
            for_each_chunk_split(
                parallel,
                (&mut probs, o.output_qk),
                t,
                &row_cost,
                &|r, row, qk| {
                    let (s_i, bn) = (r % s, r / s);
                    let batch_index = bn / n;
                    if let Some(bias) = &a.attention_bias {
                        let head_index = bn % n;
                        let mut offset = 0;
                        if bias.dims[0] != 1 {
                            offset += batch_index * bias.dims[1] * s * t;
                        }
                        if bias.dims[1] != 1 {
                            offset += head_index * s * t;
                        }
                        offset += s_i * t;
                        row.iter_mut()
                            .zip(&bias.data[offset..offset + t])
                            .for_each(|(x, y)| *x += y);
                    }
                    if !mask_data.is_empty() {
                        let offset = batch_index * mask_batch_stride + s_i * mask_seq_stride;
                        row.iter_mut()
                            .zip(&mask_data[offset..offset + t])
                            .for_each(|(x, y)| *x += y);
                    }
                    if let Some(qk) = qk {
                        qk.copy_from_slice(row);
                    }
                    softmax_in_place(kernel, row, t)
                },
            )?;
        }
    }

    // Step 3: out(B, N, S, H_v) = probs × V, the values with the past ones before them; then to (B, S, N, H_v).
    let mut value_scratch = Vec::new();
    let o_has_present_value = o.present_value.is_some();
    let values = with_past(
        a.v,
        a.past_value,
        o.present_value,
        &mut value_scratch,
        (bh, p, t, a.v_head_size),
    );
    if bh == 0 || s == 0 {
        return Ok(());
    }
    let hv = a.v_head_size;
    let probs = &probs;
    // `bert/attention_cpu_base.h:518-538`: the cost of one head's product by V and of its copies.
    let f32_bytes = size_of::<f32>() as f64;
    let copy_value = if o_has_present_value { (t * hv) as f64 * f32_bytes } else { 0.0 };
    let copy_out = (s * hv) as f64 * f32_bytes;
    let step3 = TensorOpCost {
        bytes_loaded: ((s + hv) * t) as f64 * f32_bytes + copy_value + copy_out,
        bytes_stored: (s * hv) as f64 * f32_bytes + copy_value + copy_out,
        compute_cycles: (2 * s * hv * t) as f64,
    };
    // Each head's product goes to a buffer of its own and its rows into the output `(B, S, N · H_v)` in place,
    // inside the head's task (`bert/attention_cpu_base.h:563-574`).
    let mut heads = head_rows(o.output, (bh, n, s, hv), a.v_hidden_size)?;
    for_each_item(parallel, &mut heads, &step3, &|i, rows| {
        let mut product = vec![0.0f32; s * hv];
        Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::No,
            m: s,
            n: hv,
            k: t,
            alpha: 1.0,
            a: &probs[i * s * t..(i + 1) * s * t],
            lda: t,
            b: &values[i * t * hv..(i + 1) * t * hv],
            ldb: hv,
            beta: 0.0,
        }
        .run(kernel, &mut product, hv)
        .map_err(math_error)?;
        copy_rows(&product, hv, rows);
        Ok(())
    })
}

/// The inputs of [`apply_attention_with_beams`]: `Q`, `K` and `V` of the new token, `(B, N, 1, H)` and
/// `(B, N, 1, H_v)`; the past keys and values `(B, N, M, H)` shared with the present, of which the first `P` positions
/// are filled; and the cache of beams `(B / W, W, M)`, the beam each past position of each sequence reads.
pub(crate) struct BeamInputs<'a> {
    pub(crate) q: &'a [f32],
    pub(crate) k: &'a [f32],
    pub(crate) v: &'a [f32],
    /// A mask of `(B, P + 1)`.
    pub(crate) mask_index: Option<&'a [i32]>,
    pub(crate) past_key: Option<&'a [f32]>,
    pub(crate) past_value: Option<&'a [f32]>,
    pub(crate) attention_bias: Option<&'a [f32]>,
    pub(crate) broadcast_attn_bias_dim_0: bool,
    pub(crate) broadcast_attn_bias_dim_1: bool,
    pub(crate) cache_indirection: &'a [i32],
    pub(crate) batch_size: usize,
    pub(crate) past_sequence_length: usize,
    pub(crate) max_sequence_length: usize,
    pub(crate) head_size: usize,
    pub(crate) v_head_size: usize,
    pub(crate) beam_width: usize,
}

/// The outputs of [`apply_attention_with_beams`]: the output `(B, 1, N·H_v)`, the present keys and values
/// `(B, N, M, H)` and `(B, N, M, H_v)` with the past already in them, and the scores before the softmax `(B, N, 1, T)`.
pub(crate) struct BeamOutputs<'a> {
    pub(crate) output: &'a mut [f32],
    pub(crate) present_key: &'a mut [f32],
    pub(crate) present_value: &'a mut [f32],
    pub(crate) output_qk: Option<&'a mut [f32]>,
}

fn beam_error(message: &str) -> KernelError {
    KernelError::Invalid(message.to_string())
}

/// The original's `ValidateCacheIndirectionValues`: every beam the first `P` positions of each sequence read is one of
/// the `W` beams.
fn validate_cache_indirection_values(a: &BeamInputs<'_>) -> Result<(), KernelError> {
    if a.beam_width == 0 || a.past_sequence_length == 0 {
        return Ok(());
    }
    for batch_beam_index in 0..a.batch_size {
        for position in 0..a.past_sequence_length {
            let at = batch_beam_index * a.max_sequence_length + position;
            let beam_index = *a
                .cache_indirection
                .get(at)
                .ok_or_else(|| beam_error("cache_indirection is shorter than its positions"))?;
            if usize::try_from(beam_index).map_or(true, |beam| beam >= a.beam_width) {
                return Err(KernelError::Invalid(format!(
                    "cache_indirection beam index out of range. Expected [0, {}), got {beam_index} at flattened \
                     batch_beam index {batch_beam_index}, sequence position {position}",
                    a.beam_width
                )));
            }
        }
    }
    Ok(())
}

/// The beam position `j` of sequence `batch_index` reads, as an offset into the past of `(B, N, M, size)` for head
/// `head_index`: the original's `beam_offset + beam_batch_offset + j · size`.
fn beam_past_offset(
    a: &BeamInputs<'_>,
    n: usize,
    (batch_index, head_index, j): (usize, usize, usize),
    size: usize,
) -> usize {
    let beam = a.cache_indirection[batch_index * a.max_sequence_length + j] as usize;
    let beam_batch_index = batch_index / a.beam_width;
    let beam_offset = beam * n * a.max_sequence_length * size;
    let beam_batch_offset =
        (beam_batch_index * a.beam_width * n + head_index) * a.max_sequence_length * size;
    beam_offset + beam_batch_offset + j * size
}

fn dot(x: &[f32], y: &[f32]) -> f32 {
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}

/// The original's `ComputeAttentionProbsWithBeams`: the scores of the new token against the past keys of the beams its
/// cache names and against its own key, scaled, plus the attention bias and the mask.
fn attention_probs_with_beams(
    base: &AttentionBase,
    parallel: &dyn Parallel,
    a: &BeamInputs<'_>,
    past_key: &[f32],
    probs: &mut [f32],
) -> Result<(), KernelError> {
    let (n, p, h) = (base.num_heads, a.past_sequence_length, a.head_size);
    let t = p + 1;
    let scale = if base.scale == 0.0 { 1.0 / (h as f32).sqrt() } else { base.scale };
    // `bert/attention_cpu_base.h:600-624`: the cost of one head's scores and of appending its key.
    let f32_bytes = size_of::<f32>() as f64;
    let probs_bytes = t as f64 * f32_bytes;
    let bias =
        if a.attention_bias.is_some() { (probs_bytes * 2.0, probs_bytes) } else { (0.0, 0.0) };
    let mask = if a.mask_index.is_some() { probs_bytes } else { 0.0 };
    let cost = ChunkSplit::Cost(TensorOpCost {
        bytes_loaded: (2 * h * t) as f64 * f32_bytes + bias.0 + h as f64,
        bytes_stored: (h * t) as f64 * f32_bytes + bias.1 + mask,
        compute_cycles: ((2 * h).saturating_sub(1) * t + h) as f64,
    });
    for_each_chunk_split(parallel, (probs, None), t, &cost, &|i, row, _| {
        let (batch_index, head_index) = (i / n, i % n);
        let beam_batch_index = batch_index / a.beam_width;
        // The bias is read by sequence (`beam_batch_index`), not by row, as the original's
        // `attn_bias_base_offset` (`bert/attention_cpu_base.h:628-632`): a bias of one row per sequence and beam
        // `(B·W, N, 1, T)` is read at row `r / W` here and at row `r` by the plain attention.
        let bias_base = ((if a.broadcast_attn_bias_dim_0 { 0 } else { beam_batch_index * n })
            + (if a.broadcast_attn_bias_dim_1 { 0 } else { head_index }))
            * t;
        let q_vec = &a.q[i * h..(i + 1) * h];
        let masked = |position: usize| {
            a.mask_index.is_some_and(|mask| mask[batch_index * t + position] == 0)
        };
        let mut finish = |position: usize, score: f32| {
            let mut score = score * scale;
            if let Some(bias) = a.attention_bias {
                score += bias[bias_base + position];
            }
            if masked(position) {
                score += base.mask_filter_value;
            }
            row[position] = score;
        };
        finish(p, dot(q_vec, &a.k[i * h..(i + 1) * h]));
        for j in 0..p {
            let offset = beam_past_offset(a, n, (batch_index, head_index, j), h);
            finish(j, dot(q_vec, &past_key[offset..offset + h]));
        }
        Ok(())
    })
}

/// The original's `ApplyAttentionWithBeams`, for one new token (`S = 1`, `T = P + 1`).
///
/// # Errors
///
/// [`KernelError::Invalid`] for a beam of the cache outside `[0, W)`, as the original, and for a past that is missing
/// or does not hold its positions, which the original reads without a check.
pub(crate) fn apply_attention_with_beams(
    base: &AttentionBase,
    kernel: FloatKernel,
    parallel: &dyn Parallel,
    a: &BeamInputs<'_>,
    o: BeamOutputs<'_>,
) -> Result<(), KernelError> {
    validate_cache_indirection_values(a)?;
    let (n, p, m) = (base.num_heads, a.past_sequence_length, a.max_sequence_length);
    let (h, hv) = (a.head_size, a.v_head_size);
    let t = p + 1;
    let bh = a.batch_size * n;
    let (past_key, past_value) = match (a.past_key, a.past_value) {
        (Some(k), Some(v)) => (k, v),
        _ if p == 0 => (&[][..], &[][..]),
        _ => return Err(beam_error("the beams read a past that is not given")),
    };
    if t > m
        || a.beam_width == 0
        || o.present_key.len() < bh * m * h
        || o.present_value.len() < bh * m * hv
        || (p > 0 && (past_key.len() < bh * m * h || past_value.len() < bh * m * hv))
    {
        return Err(beam_error("the past and present of the beams do not hold their positions"));
    }

    // attention_probs(B, N, 1, T) = scale · Q × K'ᵀ + attention bias + mask, then the softmax.
    let mut probs = vec![0.0f32; bh * t];
    attention_probs_with_beams(base, parallel, a, past_key, &mut probs)?;
    // Append the current key to the present key (the past and the present share their buffer).
    for i in 0..bh {
        let at = (i * m + p) * h;
        o.present_key[at..at + h].copy_from_slice(&a.k[i * h..(i + 1) * h]);
    }
    if let Some(output_qk) = o.output_qk {
        output_qk.copy_from_slice(&probs);
    }
    // `bert/attention_cpu_base.h:695`: the softmax of the math library over the rows.
    softmax_threaded_in_place(parallel, kernel, &mut probs, t)?;

    // out(B, N, 1, H_v) = attention_probs(B, N, 1, T) × V(B, N, T, H_v), the past values of the cache's beams.
    let probs = &probs;
    // `bert/attention_cpu_base.h:716-725`: the cost of one head's product by V and of appending its value.
    let f32_bytes = size_of::<f32>() as f64;
    let cost = ChunkSplit::Cost(TensorOpCost {
        bytes_loaded: (3 * hv * t) as f64 * f32_bytes + hv as f64,
        bytes_stored: (2 * hv * t) as f64 * f32_bytes,
        compute_cycles: (2 * hv * t + hv) as f64,
    });
    for_each_chunk_split(parallel, (o.output, None), hv, &cost, &|i, out, _| {
        let (batch_index, head_index) = (i / n, i % n);
        let row = &probs[i * t..(i + 1) * t];
        for (x, &v) in out.iter_mut().zip(&a.v[i * hv..(i + 1) * hv]) {
            *x = row[p] * v;
        }
        for (j, &weight) in row.iter().enumerate().take(p) {
            let offset = beam_past_offset(a, n, (batch_index, head_index, j), hv);
            for (x, &v) in out.iter_mut().zip(&past_value[offset..offset + hv]) {
                *x += weight * v;
            }
        }
        Ok(())
    })?;
    // Append the current value to the present value.
    for i in 0..bh {
        let at = (i * m + p) * hv;
        o.present_value[at..at + hv].copy_from_slice(&a.v[i * hv..(i + 1) * hv]);
    }
    Ok(())
}
