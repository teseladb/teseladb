// Origin: 58430c4ad3b891f35f11b979067a06e3e22ba07848168926db908f7099dec41f
// Origin: 4a87f03b569024d75367d775577dde71841ad6c57d8a4228be469f9419650cf4
// Origin: 1035066830747c8399529293a7e5a6df784c1cd26df86e3988ed31e0661afb85
//! The attention of GroupQueryAttention on the CPU (026 T262), from the original's `GQAAttentionBase`
//! (`gqa_attention_base.h`) of float: its attributes and `ApplyAttention`, which computes for each head of each
//! batch the scores `Q·Kᵀ` scaled against the keys of its key-value head (the past ones first, then the new ones,
//! copied into the present cache as `ConcatStateChunkGQA` of `attention_helper.h` does), the causal and local-window
//! masks, the softcap, the attention bias, the softmax (smooth, or with the head's sink), and then the probabilities
//! times the values. The products are those of `teseladb-infer-math` and the work goes over the job's threads by
//! head, as the original's thread pool splits it. Its `ApplyAttentionFlash` copies the caches the same way and then
//! runs the attention by blocks of `teseladb-infer-math` (`MlasFlashAttentionGQA`) over them, its blocks sized to the
//! second-level cache, the batches over the job's threads. The original's quantized cache (`ApplyAttentionQuantized`
//! and `ApplyAttentionQuantizedFlash`) stays out with its kernels.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};
use teseladb_infer::exec::{KernelError, KernelInfo, Parallel};
use teseladb_infer_math::func::{self, FlashAttentionGqa, GqaAttentionBias, SoftmaxMode};
use teseladb_infer_math::gemm::{Gemm, Transpose};
use teseladb_infer_math::inplace::StridedMut;
use teseladb_infer_math::platform::FloatKernel;

use super::attention_cpu_base::{ChunkSplit, for_each_chunk_split, head_rows, math_error};
use super::group_query_attention_helper::{GqaParameters, QK_OUTPUT_TYPES};

/// The fill of the present chunk of a key-value head (the original's `ConcatStateChunkGQA`).
type CacheFill<'a> = dyn Fn(usize, &mut [f32]) -> Result<(), KernelError> + Sync + 'a;
/// The work of a head on its item with the keys or values of its key-value head.
type HeadWork<'a, T> = dyn Fn(usize, T, &[f32]) -> Result<(), KernelError> + Sync + 'a;
/// A head's probabilities `(S, M)` and its scores `(S, T)` when the node writes them out.
type ProbsItem<'a> = (&'a mut [f32], Option<&'a mut [f32]>);

/// The bytes of a float, which the original's sizes of blocks count in.
const FLOAT_BYTES: usize = std::mem::size_of::<f32>();
/// The share of the second-level cache the blocks of keys and values take, the original's
/// `l2_cache_size / (sizeof(float) * 4 * (head_size + head_size))`.
const L2_CACHE_SHARES: usize = 4;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `KVQuantizationType` (`attention_common.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KvQuantizationType {
    None,
    PerTensor,
    PerChannel,
}

/// The names of [`KvQuantizationType`], as the attributes give them.
const KV_QUANT_NONE: &str = "NONE";
const KV_QUANT_PER_TENSOR: &str = "PER_TENSOR";
const KV_QUANT_PER_CHANNEL: &str = "PER_CHANNEL";

/// The original's `StringToKVQuantizationType`: the name in any case.
fn kv_quantization_type(name: &[u8]) -> Result<KvQuantizationType, KernelError> {
    let upper = String::from_utf8_lossy(name).to_ascii_uppercase();
    match upper.as_str() {
        KV_QUANT_NONE => Ok(KvQuantizationType::None),
        KV_QUANT_PER_TENSOR => Ok(KvQuantizationType::PerTensor),
        KV_QUANT_PER_CHANNEL => Ok(KvQuantizationType::PerChannel),
        _ => Err(invalid(format!(
            "Invalid KV quantization type: '{upper}'. Valid values are: NONE, PER_TENSOR, PER_CHANNEL."
        ))),
    }
}

/// The original's `GQAAttentionBase`: the attributes of the operator.
#[derive(Clone, Copy, Debug)]
pub(super) struct GqaAttentionBase {
    pub(super) num_heads: usize,
    pub(super) kv_num_heads: usize,
    pub(super) scale: f32,
    pub(super) softcap: f32,
    pub(super) do_rotary: bool,
    pub(super) rotary_interleaved: bool,
    /// The local window, negative for none.
    pub(super) local_window_size: i64,
    pub(super) qk_output: i64,
    pub(super) use_smooth_softmax: bool,
    pub(super) k_quant_type: KvQuantizationType,
    pub(super) v_quant_type: KvQuantizationType,
    pub(super) kv_cache_bit_width: i64,
    pub(super) kv_quant_enabled: bool,
}

/// A positive count attribute, as the original's `ORT_ENFORCE(... > 0)`.
fn positive_attr(info: &KernelInfo<'_>, name: &str) -> Result<usize, KernelError> {
    let value = info.attr_int(name)?;
    usize::try_from(value).ok().filter(|&v| v > 0).ok_or_else(|| {
        invalid(format!("GroupQueryAttention: {name} must be positive, got {value}"))
    })
}

impl GqaAttentionBase {
    /// The attributes of the node; `has_local` reads `local_window_size`.
    pub(super) fn new(
        info: &KernelInfo<'_>,
        has_local: bool,
    ) -> Result<GqaAttentionBase, KernelError> {
        let k_quant_type = kv_quantization_type(info.attr_string_or("k_quant_type", b"NONE")?)?;
        let v_quant_type = kv_quantization_type(info.attr_string_or("v_quant_type", b"NONE")?)?;
        Ok(GqaAttentionBase {
            num_heads: positive_attr(info, "num_heads")?,
            kv_num_heads: positive_attr(info, "kv_num_heads")?,
            scale: info.attr_float_or("scale", 0.0)?,
            softcap: info.attr_float_or("softcap", 0.0)?,
            do_rotary: info.attr_int_or("do_rotary", 0)? == 1,
            rotary_interleaved: info.attr_int_or("rotary_interleaved", 0)? == 1,
            local_window_size: if has_local {
                info.attr_int_or("local_window_size", -1)?
            } else {
                -1
            },
            qk_output: info.attr_int_or("qk_output", QK_OUTPUT_TYPES[0])?,
            use_smooth_softmax: info.attr_int_or("smooth_softmax", 0)? == 1,
            k_quant_type,
            v_quant_type,
            kv_cache_bit_width: info.attr_int_or("kv_cache_bit_width", 0)?,
            kv_quant_enabled: k_quant_type != KvQuantizationType::None,
        })
    }
}

/// The key-value caches of a run: the present ones the attention writes, and the past ones it reads first.
pub(super) struct KvCaches<'a> {
    /// The past keys and values `(B, N_kv, P, H)`; `None` when there is no past or when the present caches hold it
    /// already (the original's past and present sharing one buffer).
    pub(super) past: Option<(&'a [f32], &'a [f32])>,
    /// Whether the run has a past, in its own buffers or in the present ones.
    pub(super) has_past: bool,
    /// The sequence length `P` of the past buffers.
    pub(super) past_buffer_sequence_length: usize,
    /// The present keys and values `(B, N_kv, M, H)`.
    pub(super) present_key: &'a mut [f32],
    pub(super) present_value: &'a mut [f32],
    /// The sequence length `M` of the present buffers.
    pub(super) present_buffer_sequence_length: usize,
}

/// The attention bias `(B or 1, N or 1, S, T)`.
pub(super) struct GqaBias<'a> {
    pub(super) data: &'a [f32],
    pub(super) dims: &'a [usize],
}

/// The inputs of [`GqaAttentionBase::apply_attention`]: `Q` `(B, N, S, H)` and the new `K` and `V`
/// `(B, N_kv, L, H)`, or the three packed in `Q` `(B, N + 2 N_kv, S, H)`.
pub(super) struct AttentionInputs<'a> {
    pub(super) q: &'a [f32],
    pub(super) k: Option<&'a [f32]>,
    pub(super) v: Option<&'a [f32]>,
    pub(super) head_sink: Option<&'a [f32]>,
    pub(super) attention_bias: Option<GqaBias<'a>>,
    /// The total sequence length of each batch less one.
    pub(super) seqlens_k: &'a [i32],
}

/// The outputs of [`GqaAttentionBase::apply_attention`]: `(B, S, N · H)`, and the scores `(B, N, S, T)` when the
/// node asks for them.
pub(super) struct AttentionOutputs<'a> {
    pub(super) output: &'a mut [f32],
    pub(super) output_qk: Option<&'a mut [f32]>,
}

/// What every step of one run shares.
struct Run<'a> {
    kernel: FloatKernel,
    p: &'a GqaParameters,
    seqlens_k: &'a [i32],
    /// Whether the run has a past.
    has_past: bool,
    /// The sequence length `M` of the present buffers.
    present_buffer: usize,
}

impl Run<'_> {
    /// The total sequence length of batch `b`.
    fn total_seqlen(&self, b: usize) -> Result<usize, KernelError> {
        let k = self.seqlens_k[b];
        usize::try_from(k)
            .map(|k| k + 1)
            .map_err(|_| invalid(format!("GroupQueryAttention: seqlens_k[{b}] = {k} is negative")))
    }

    /// The past rows batch `b` copies and the offset of its causal mask, as the original's `ComputeAttentionProbs`
    /// derives them (they differ in a shared-KV prompt, which copies the whole past and masks from 0).
    fn past_lengths(&self, b: usize) -> Result<(usize, usize), KernelError> {
        let (p, total_seqlen) = (self.p, self.total_seqlen(b)?);
        let past_of = |total: usize| {
            total.checked_sub(p.sequence_length).ok_or_else(|| {
                invalid("GroupQueryAttention: seqlens_k is smaller than the sequence")
            })
        };
        Ok(if !self.has_past {
            (0, 0)
        } else if p.kv_sequence_length == 0 {
            (total_seqlen, if p.is_first_prompt { 0 } else { past_of(total_seqlen)? })
        } else if p.is_first_prompt {
            (0, 0)
        } else {
            let past = past_of(total_seqlen)?;
            (past, past)
        })
    }

    /// The offset in the packed `Q` of batch `b` (0 unpacked).
    fn packed_batch_stride(&self) -> usize {
        let p = self.p;
        if p.is_packed_qkv {
            (p.num_heads + 2 * p.kv_num_heads) * p.sequence_length * p.head_size
        } else {
            0
        }
    }

    /// The original's `ConcatStateChunkGQA` of key-value head `i` (batch by head) into its `chunk` of the present: the
    /// first past rows of `past[i]` (unless the present holds the past already) and then the `L` new rows, which
    /// start at `new_offset` of each batch in a packed `Q`.
    fn concat_chunk(
        &self,
        i: usize,
        past: Option<&[f32]>,
        past_buffer: usize,
        (new, new_offset): (&[f32], usize),
        chunk: &mut [f32],
    ) -> Result<(), KernelError> {
        let p = self.p;
        let (h, l) = (p.head_size, p.kv_sequence_length);
        let out_of_range =
            || invalid("GroupQueryAttention: the key-value caches are shorter than the run reads");
        let batch_index = i / p.kv_num_heads;
        let past_chunk = self.past_lengths(batch_index)?.0 * h;
        if let Some(past) = past {
            let from = i * past_buffer * h;
            let src = past.get(from..from + past_chunk).ok_or_else(out_of_range)?;
            chunk.get_mut(..past_chunk).ok_or_else(out_of_range)?.copy_from_slice(src);
        }
        let start = if p.is_packed_qkv {
            self.packed_batch_stride() * batch_index + new_offset + l * h * (i % p.kv_num_heads)
        } else {
            l * h * i
        };
        let src = new.get(start..start + l * h).ok_or_else(out_of_range)?;
        let dest = chunk.get_mut(past_chunk..past_chunk + l * h).ok_or_else(out_of_range)?;
        dest.copy_from_slice(src);
        Ok(())
    }
}

/// The original's `MlasComputeSoftcap` of float: `cap · tanh(x / cap)`.
fn softcap_in_place(scores: &mut [f32], cap: f32) {
    for x in scores {
        *x = (*x / cap).tanh() * cap;
    }
}

/// When the original writes the scores of a head out (`QKOutputType`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum QkOutput {
    None,
    BeforeSoftmax,
    AfterSoftmax,
}

impl GqaAttentionBase {
    fn qk_output_kind(&self) -> QkOutput {
        match self.qk_output {
            1 => QkOutput::BeforeSoftmax,
            2 => QkOutput::AfterSoftmax,
            _ => QkOutput::None,
        }
    }

    /// The original's `ApplyAttention` of float: `output` `(B, S, N · H)`, the present caches, and the scores of
    /// each head `(B, N, S, T)` when `output_qk` is given.
    pub(super) fn apply_attention(
        &self,
        (kernel, parallel): (FloatKernel, &dyn Parallel),
        p: &GqaParameters,
        a: &AttentionInputs<'_>,
        caches: KvCaches<'_>,
        outputs: AttentionOutputs<'_>,
    ) -> Result<(), KernelError> {
        let AttentionOutputs { output, output_qk } = outputs;
        let (s, h) = (p.sequence_length, p.head_size);
        let past_buffer = caches.past_buffer_sequence_length;
        // Shared KV: the total sequence must fit in the past buffer.
        if p.kv_sequence_length == 0 && p.total_sequence_length > past_buffer {
            return Err(invalid(format!(
                "total_seqlen ({}) exceeds past buffer size ({past_buffer}) in shared KV mode",
                p.total_sequence_length
            )));
        }
        let run = Run {
            kernel,
            p,
            seqlens_k: a.seqlens_k,
            has_past: caches.has_past,
            present_buffer: caches.present_buffer_sequence_length,
        };
        let (new_k, new_v, k_offset, v_offset) = if p.is_packed_qkv {
            (a.q, a.q, p.num_heads * s * h, (p.num_heads + p.kv_num_heads) * s * h)
        } else {
            (a.k.unwrap_or(&[]), a.v.unwrap_or(&[]), 0, 0)
        };
        let (past_k, past_v) = (caches.past.map(|(k, _)| k), caches.past.map(|(_, v)| v));
        let mut probs = vec![0.0f32; p.batch_size * self.num_heads * s * run.present_buffer];
        let key_fill = |kv: usize, chunk: &mut [f32]| {
            run.concat_chunk(kv, past_k, past_buffer, (new_k, k_offset), chunk)
        };
        let keys = (&mut *caches.present_key, &key_fill as &CacheFill<'_>);
        self.compute_attention_probs(&run, parallel, a, keys, &mut probs, output_qk)?;
        let value_fill = |kv: usize, chunk: &mut [f32]| {
            run.concat_chunk(kv, past_v, past_buffer, (new_v, v_offset), chunk)
        };
        let values = (&mut *caches.present_value, &value_fill as &CacheFill<'_>);
        self.compute_vx_attention_score(&run, parallel, &probs, values, output)
    }

    /// Runs `f` on each head `i` (batch by head) with its item and the keys or values of its key-value head
    /// `i / factor`, the heads split over the job's threads by `cost`, as the original's heads that call
    /// `ConcatStateChunkGQA` inside their task (`gqa_attention_base.h:1413-1417, 1637-1641`). The present chunk of a
    /// key-value head belongs to the block that holds its first head, which fills it with `fill` before its heads read
    /// it; a head of a later block fills a buffer of its own with the same values, where the original's heads write
    /// the same chunk again.
    fn for_each_head_with_cache<T: Send>(
        &self,
        parallel: &dyn Parallel,
        mut items: Vec<T>,
        (cache, width, fill): (&mut [f32], usize, &CacheFill<'_>),
        cost: &TensorOpCost,
        f: &HeadWork<'_, T>,
    ) -> Result<(), KernelError> {
        let factor = (self.num_heads / self.kv_num_heads.max(1)).max(1);
        let heads = items.len();
        let ranges = blocks(heads, cost, degree_of_parallelism(parallel));
        let kv_heads = cache.len().checked_div(width).unwrap_or(0);
        let mut rest = cache;
        let mut work = Vec::with_capacity(ranges.len());
        let mut drained = items.drain(..);
        for range in ranges {
            let owned = range.start.div_ceil(factor).min(kv_heads)
                ..range.end.div_ceil(factor).min(kv_heads);
            let (mine, tail) = std::mem::take(&mut rest).split_at_mut(owned.len() * width);
            rest = tail;
            let list: Vec<(usize, T)> = range.clone().zip(drained.by_ref()).collect();
            work.push((list, owned, mine));
        }
        drop(drained);
        let run_block =
            |(list, owned, mine): &mut (Vec<(usize, T)>, std::ops::Range<usize>, &mut [f32])| {
                let mut scratch: Option<(usize, Vec<f32>)> = None;
                for (i, item) in list.drain(..) {
                    let kv = i / factor;
                    if owned.contains(&kv) {
                        let chunk = &mut mine[(kv - owned.start) * width..][..width];
                        if i % factor == 0 {
                            fill(kv, chunk)?;
                        }
                        f(i, item, chunk)?;
                    } else {
                        if scratch.as_ref().is_none_or(|(at, _)| *at != kv) {
                            let mut own = vec![0.0f32; width];
                            fill(kv, &mut own)?;
                            scratch = Some((kv, own));
                        }
                        let own = scratch.as_ref().map_or(&[][..], |(_, own)| &own[..]);
                        f(i, item, own)?;
                    }
                }
                Ok(())
            };
        if work.len() <= 1 {
            return work.iter_mut().try_for_each(run_block);
        }
        let mut results: Vec<Result<(), KernelError>> = work.iter().map(|_| Ok(())).collect();
        let mut tasks: Vec<_> = work
            .iter_mut()
            .zip(results.iter_mut())
            .map(|(block, result)| move || *result = run_block(block))
            .collect();
        let mut refs: Vec<&mut (dyn FnMut() + Send)> =
            tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
        parallel.run(&mut refs);
        drop(refs);
        drop(tasks);
        results.into_iter().collect()
    }

    /// The original's `ApplyAttentionFlash`: the new keys and values copied into the present caches as
    /// [`GqaAttentionBase::apply_attention`] copies them, then the attention by blocks of `teseladb-infer-math`
    /// (`MlasFlashAttentionGQA`) over those caches into `output` `(B, S, N · H)`, its blocks sized to the second-level
    /// cache of `l2_cache_size` bytes. When every batch has the same total sequence and a common past, one call serves
    /// them all, and a decode with fewer heads than threads splits its keys into chunks; otherwise each batch runs with
    /// its own past.
    pub(super) fn apply_attention_flash(
        &self,
        (kernel, parallel, l2_cache_size): (FloatKernel, &dyn Parallel, usize),
        p: &GqaParameters,
        a: &AttentionInputs<'_>,
        caches: KvCaches<'_>,
        output: &mut [f32],
    ) -> Result<(), KernelError> {
        let (b, s, h, n) = (p.batch_size, p.sequence_length, p.head_size, self.num_heads);
        let past_buffer = caches.past_buffer_sequence_length;
        if p.kv_sequence_length == 0 && p.total_sequence_length > past_buffer {
            return Err(invalid(format!(
                "total_seqlen ({}) exceeds past buffer size ({past_buffer}) in shared KV mode",
                p.total_sequence_length
            )));
        }
        let run = Run {
            kernel,
            p,
            seqlens_k: a.seqlens_k,
            has_past: caches.has_past,
            present_buffer: caches.present_buffer_sequence_length,
        };
        let (new_k, new_v, k_offset, v_offset) = if p.is_packed_qkv {
            (a.q, a.q, n * s * h, (n + p.kv_num_heads) * s * h)
        } else {
            (a.k.unwrap_or(&[]), a.v.unwrap_or(&[]), 0, 0)
        };
        let (past_k, past_v) = (caches.past.map(|(k, _)| k), caches.past.map(|(_, v)| v));
        // `gqa_attention_base.h:1058-1111`: `TryParallelFor` over the key-value heads of every batch, each unit
        // copying its keys and its values.
        let past_rows = if caches.has_past { past_buffer } else { 0 };
        let split = ChunkSplit::Cost(concat_cost(p, past_rows, run.present_buffer));
        for_each_chunk_split(
            parallel,
            (caches.present_key, Some(caches.present_value)),
            run.present_buffer * h,
            &split,
            &|i, key, value| {
                run.concat_chunk(i, past_k, past_buffer, (new_k, k_offset), key)?;
                match value {
                    Some(value) => {
                        run.concat_chunk(i, past_v, past_buffer, (new_v, v_offset), value)
                    }
                    None => Ok(()),
                }
            },
        )?;
        let (present_key, present_value): (&[f32], &[f32]) =
            (caches.present_key, caches.present_value);
        if output.is_empty() {
            return Ok(());
        }
        let totals = (0..b).map(|i| run.total_seqlen(i)).collect::<Result<Vec<_>, _>>()?;
        let (Some(&max_total), Some(&min_total)) = (totals.iter().max(), totals.iter().min())
        else {
            return Ok(());
        };
        let kv_block = (l2_cache_size / (FLOAT_BYTES * L2_CACHE_SHARES * (h + h))).max(1);
        let q_block = kv_block.min(2 * h).min(s);
        let is_prompt = p.is_first_prompt;
        // The kernel takes one past for every batch: ragged lengths and a shared cache run batch by batch.
        let common_past_seqlen = if max_total != min_total {
            None
        } else if !caches.has_past || is_prompt {
            Some(0)
        } else if p.kv_sequence_length == 0 {
            None
        } else {
            Some(max_total.checked_sub(s).ok_or_else(|| {
                invalid("GroupQueryAttention: seqlens_k is smaller than the sequence")
            })?)
        };
        let kv_block = kv_block.min(max_total);
        let thread_count = parallel.degree_of_parallelism().max(1);
        let kv_chunk_count = max_total.div_ceil(kv_block);
        let scale = if self.scale == 0.0 { 1.0 / (h as f32).sqrt() } else { self.scale };
        let packed_batch_stride = run.packed_batch_stride();
        let q_batch_stride = if p.is_packed_qkv { packed_batch_stride } else { n * s * h };
        let bias = a.attention_bias.as_ref().map(|bias| GqaAttentionBias {
            data: bias.data,
            seqlen_stride: bias.dims[3],
            broadcast_batch: bias.dims[0] == 1,
            broadcast_head: bias.dims[1] == 1,
        });
        let args = FlashAttentionGqa {
            batch_size: b,
            num_heads: n,
            kv_num_heads: self.kv_num_heads,
            sequence_length: s,
            total_seqlen: max_total,
            head_size: h,
            past_seqlen: common_past_seqlen.unwrap_or(0),
            local_window_size: usize::try_from(self.local_window_size).ok(),
            seqlen_present_kv: run.present_buffer,
            q_block_size: q_block,
            kv_block_size: kv_block,
            scale,
            query: a.q,
            q_batch_stride,
            k_cache: present_key,
            v_cache: present_value,
            attention_bias: bias,
            flash_decoding: s == 1 && b * n < thread_count && kv_chunk_count > 1,
        };
        let batch_len = s * p.hidden_size;
        if common_past_seqlen.is_some() {
            return args.run_threaded(parallel, kernel, output).map_err(math_error);
        }
        // Batch by batch, each with its own total sequence and past and its tasks split over the threads, as the
        // original's fallback (`gqa_attention_base.h:1232-1287`).
        let cache_len = self.kv_num_heads * run.present_buffer * h;
        output.chunks_mut(batch_len).enumerate().try_for_each(|(batch, out)| {
            let total = totals[batch];
            let past = if !caches.has_past || is_prompt { 0 } else { total.saturating_sub(s) };
            let one = FlashAttentionGqa {
                batch_size: 1,
                total_seqlen: total,
                past_seqlen: past,
                kv_block_size: kv_block.min(total),
                query: &a.q[batch * q_batch_stride..],
                q_batch_stride: n * s * h,
                k_cache: &present_key[batch * cache_len..(batch + 1) * cache_len],
                v_cache: &present_value[batch * cache_len..(batch + 1) * cache_len],
                attention_bias: bias.map(|bias| {
                    let mut data = bias.data;
                    if !bias.broadcast_batch {
                        let head_extent = if bias.broadcast_head { 1 } else { n };
                        data = &data[batch * head_extent * s * bias.seqlen_stride..];
                    }
                    GqaAttentionBias { data, broadcast_batch: true, ..bias }
                }),
                flash_decoding: false,
                ..args
            };
            one.run_threaded(parallel, kernel, out).map_err(math_error)
        })
    }

    /// The original's `ComputeAttentionProbs` of float: the softmax of the scores of each head into `probs`
    /// `(B, N, S, M)`, each row over the total sequence of its batch.
    fn compute_attention_probs(
        &self,
        run: &Run<'_>,
        parallel: &dyn Parallel,
        a: &AttentionInputs<'_>,
        (present_key, fill): (&mut [f32], &CacheFill<'_>),
        probs: &mut [f32],
        output_qk: Option<&mut [f32]>,
    ) -> Result<(), KernelError> {
        let (s, h, m) = (run.p.sequence_length, run.p.head_size, run.present_buffer);
        // `bert/gqa_attention_base.h:1338-1417`: `TryParallelFor` over the heads with the cost of one, each copying
        // the keys of its key-value head into the present; with the scores written out each head also writes its
        // `(S, T)` of them.
        let qk_len = s * run.p.total_sequence_length;
        if s * m == 0 {
            return Ok(());
        }
        let items: Vec<ProbsItem<'_>> = match output_qk {
            Some(qk) if qk_len > 0 => {
                probs.chunks_mut(s * m).zip(qk.chunks_mut(qk_len).map(Some)).collect()
            }
            _ => probs.chunks_mut(s * m).map(|out| (out, None)).collect(),
        };
        self.for_each_head_with_cache(
            parallel,
            items,
            (present_key, m * h, fill),
            &probs_cost(s, h, m),
            &|i, (out, qk), keys| self.head_probs(run, a, keys, i, out, qk),
        )
    }

    /// The probabilities of head `i` (batch by head) into `out` `(S, M)`, and its scores into `qk` `(S, T)` when
    /// the node asks for them.
    fn head_probs(
        &self,
        run: &Run<'_>,
        a: &AttentionInputs<'_>,
        keys: &[f32],
        i: usize,
        out: &mut [f32],
        qk: Option<&mut [f32]>,
    ) -> Result<(), KernelError> {
        let p = run.p;
        let (s, h, m) = (p.sequence_length, p.head_size, run.present_buffer);
        let alpha = if self.scale == 0.0 { 1.0 / (h as f32).sqrt() } else { self.scale };
        let qk_kind = if qk.is_some() { self.qk_output_kind() } else { QkOutput::None };
        let (batch_index, head_index) = (i / self.num_heads, i % self.num_heads);
        let total_seqlen = run.total_seqlen(batch_index)?;
        let causal_past_seqlen = run.past_lengths(batch_index)?.1;
        let k = &keys[..total_seqlen * h];
        let q_start = if p.is_packed_qkv {
            run.packed_batch_stride() * batch_index + s * h * head_index
        } else {
            s * h * i
        };
        Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::Yes,
            m: s,
            n: total_seqlen,
            k: h,
            alpha,
            a: &a.q[q_start..q_start + s * h],
            lda: h,
            b: k,
            ldb: h,
            beta: 0.0,
        }
        .run(run.kernel, out, m)
        .map_err(math_error)?;
        let t = p.total_sequence_length;
        let mut qk = qk;
        for (seq, row) in out.chunks_mut(m).enumerate() {
            let bias = a.attention_bias.as_ref().map(|bias| {
                let bt = bias.dims[3];
                let mut offset = seq * bt;
                if bias.dims[0] != 1 {
                    offset += batch_index * bias.dims[1] * s * bt;
                }
                if bias.dims[1] != 1 {
                    offset += head_index * s * bt;
                }
                &bias.data[offset..offset + bt]
            });
            let sink = a.head_sink.map(|sink| sink[head_index]);
            let qk_row = qk.as_deref_mut().map(|qk| &mut qk[seq * t..(seq + 1) * t]);
            let row_run =
                RowRun { causal_length: causal_past_seqlen + seq + 1, total_seqlen, bias, sink };
            self.softmax_row(run.kernel, &mut row[..total_seqlen], &row_run, qk_kind, qk_row)?;
        }
        Ok(())
    }

    /// One row of scores of [`GqaAttentionBase::compute_attention_probs`]: the local window, the softcap, the bias,
    /// the causal zeros and the softmax, with the scores written out before or after the softmax when asked.
    fn softmax_row(
        &self,
        kernel: FloatKernel,
        row: &mut [f32],
        r: &RowRun<'_>,
        qk_kind: QkOutput,
        qk_row: Option<&mut [f32]>,
    ) -> Result<(), KernelError> {
        // A right-padded prompt has positions past its total sequence: their window stops there.
        let effective_causal_length = r.causal_length.min(r.total_seqlen);
        let window = usize::try_from(self.local_window_size).ok();
        let (start, width) = match window {
            Some(w) if effective_causal_length > w => (effective_causal_length - w, w),
            _ => (0, effective_causal_length),
        };
        row[..start].fill(0.0);
        if self.softcap > 0.0 {
            softcap_in_place(&mut row[start..start + width], self.softcap);
        }
        if let Some(bias) = r.bias {
            row[start..start + width]
                .iter_mut()
                .zip(&bias[start..start + width])
                .for_each(|(x, y)| *x += y);
        }
        row[effective_causal_length..r.total_seqlen].fill(0.0);
        let mut qk_row = qk_row;
        if qk_kind == QkOutput::BeforeSoftmax
            && let Some(dest) = qk_row.as_deref_mut()
        {
            copy_scores(row, dest);
        }
        let mode = if self.use_smooth_softmax || r.sink.is_some() {
            SoftmaxMode { log: false, smooth: true, sink: r.sink.unwrap_or(0.0) }
        } else {
            SoftmaxMode { log: false, smooth: false, sink: 0.0 }
        };
        let window_input = row[start..start + width].to_vec();
        func::softmax(kernel, &window_input, &mut row[start..start + width], width, mode)
            .map_err(math_error)?;
        if qk_kind == QkOutput::AfterSoftmax
            && let Some(dest) = qk_row
        {
            copy_scores(row, dest);
        }
        Ok(())
    }

    /// The original's `ComputeVxAttentionScore` of float: `output` `(B, S, N · H)` from the probabilities times the
    /// values of each head's key-value head.
    fn compute_vx_attention_score(
        &self,
        run: &Run<'_>,
        parallel: &dyn Parallel,
        probs: &[f32],
        (present_value, fill): (&mut [f32], &CacheFill<'_>),
        output: &mut [f32],
    ) -> Result<(), KernelError> {
        let p = run.p;
        let (s, h, m, n) = (p.sequence_length, p.head_size, run.present_buffer, self.num_heads);
        if s * h == 0 {
            return Ok(());
        }
        // `bert/gqa_attention_base.h:1586-1651`: `TryParallelFor` over the heads with the cost of one, each copying
        // the values of its key-value head into the present and writing its product into the output `(B, S, N · H)`
        // in place.
        let heads = head_rows(output, (p.batch_size * n, n, s, h), p.hidden_size)?;
        self.for_each_head_with_cache(
            parallel,
            heads,
            (present_value, m * h, fill),
            &vx_cost(s, h, m),
            &|i, rows: StridedMut<'_, f32>, values| {
                let total_seqlen = run.total_seqlen(i / n)?;
                Gemm {
                    trans_a: Transpose::No,
                    trans_b: Transpose::No,
                    m: s,
                    n: h,
                    k: total_seqlen,
                    alpha: 1.0,
                    a: &probs[i * s * m..(i + 1) * s * m],
                    lda: m,
                    b: &values[..total_seqlen * h],
                    ldb: h,
                    beta: 0.0,
                }
                .run_strided(run.kernel, rows)
                .map_err(math_error)
            },
        )
    }
}

/// One row of the scores of a head.
struct RowRun<'a> {
    /// The causal length of the row: its past offset plus its position plus one.
    causal_length: usize,
    /// The total sequence of its batch.
    total_seqlen: usize,
    /// Its row of the attention bias.
    bias: Option<&'a [f32]>,
    /// The sink of its head.
    sink: Option<f32>,
}

/// The original's `WriteOutputQKHeadChunk`: the row's scores over the total sequence of the run.
fn copy_scores(row: &[f32], dest: &mut [f32]) {
    let len = dest.len().min(row.len());
    dest[..len].copy_from_slice(&row[..len]);
}

/// The bytes of an `f32`.
const F32_BYTES: f64 = 4.0;

/// The cost of the scores of one head (`bert/gqa_attention_base.h:1338-1354`): `2·S·H·M` cycles; Q, K and the scores
/// read, the scores written twice, and the head's keys copied into the present ones.
pub(super) fn probs_cost(s: usize, h: usize, m: usize) -> TensorOpCost {
    let (s, h, m) = (s as f64, h as f64, m as f64);
    let probs = s * m * F32_BYTES;
    let key = m * h * F32_BYTES;
    TensorOpCost {
        compute_cycles: 2.0 * s * h * m,
        bytes_loaded: (s + m) * h * F32_BYTES + probs + key,
        bytes_stored: probs + probs + key,
    }
}

/// The cost of copying one key-value head into the present caches before the attention by blocks
/// (`bert/gqa_attention_base.h:1060-1064`): `L·H` cycles, the past buffer's and the new rows read, the present
/// buffer's rows written.
pub(super) fn concat_cost(
    p: &GqaParameters,
    past_rows: usize,
    present_rows: usize,
) -> TensorOpCost {
    let (l, h) = (p.kv_sequence_length as f64, p.head_size as f64);
    TensorOpCost {
        compute_cycles: l * h,
        bytes_loaded: (past_rows as f64 * h + l * h) * F32_BYTES,
        bytes_stored: present_rows as f64 * h * F32_BYTES,
    }
}

/// The cost of the output of one head (`bert/gqa_attention_base.h:1589-1605`): `2·S·H·M` cycles; the probabilities
/// and the values read, the output written, the head's values copied into the present ones and the output's rows
/// moved to their place.
pub(super) fn vx_cost(s: usize, h: usize, m: usize) -> TensorOpCost {
    let (s, h, m) = (s as f64, h as f64, m as f64);
    let value = m * h * F32_BYTES;
    let moved = s * h * F32_BYTES;
    TensorOpCost {
        compute_cycles: 2.0 * s * h * m,
        bytes_loaded: (s + h) * m * F32_BYTES + value + moved,
        bytes_stored: s * h * F32_BYTES + value + moved,
    }
}
