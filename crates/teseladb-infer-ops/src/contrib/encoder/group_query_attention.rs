// Origin: 70b49effee114f38cc6d8e1bd8c6b4ffbce3c7f0cb010e78f25304a47d0313b4
// Origin: b3bfdda1089da1ee9624ef96571ae8a774b90cf412452c16e8de8b2333628926
// Origin: 0946a0b71f1256f54edcff88605d39d0841a79310fee50eecebe279836446bf8
//! GroupQueryAttention of the original's own domain on the CPU (026 T262, FR-117), from its
//! `group_query_attention.cc`: the checks of the inputs and of the values of `seqlens_k`, the query, key and value
//! laid out by head (or packed in the query), the rotary embedding of the query and the key (`PackVIntoRotaryQKV`
//! of `rotary_helper.h` for the packed value), the windowed cache of `sliding_window_cache=1`, and then the attention
//! of [`GqaAttentionBase`]. The kernel registers float; the original's 16-bit kernel stays out with its type. The
//! quantized key-value cache (`k_quant_type`, `kv_cache_bit_width`) is checked as the original checks it; its kernels
//! (`qkv_quant.cpp`, `flashattn_qkv.cpp`) are left out of the import by `import/runtime-files.tsv`, so a node that
//! asks for it fails with that reason.
//!
//! The attention is the one by blocks ([`GqaAttentionBase::apply_attention_flash`]) when the original's condition
//! holds ([`FlashCondition`]: more than one key, no softcap, smooth softmax, head sink or scores written out, and
//! present caches), else the plain one. The original turns the attention by blocks off with a variable of its
//! environment (`ORT_GQA_DISABLE_FLASH_ATTENTION`) and reads the second-level cache from the system; here the
//! variable is the kernel's [`Options::disable_flash`], off when the executor registers it, and the cache is the one
//! the program gives the run ([`KernelContext::l2_cache_size`]), else the one of the CPU's identification words.

use teseladb_infer::exec::{
    KernelContext, KernelCreateFn, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};
use teseladb_infer_math::platform::{self, FloatKernel};

use super::def;
use super::gqa_attention_base::{
    AttentionInputs, AttentionOutputs, GqaAttentionBase, GqaBias, KvCaches, KvQuantizationType,
};
use super::group_query_attention_helper::{
    GqaAttributes, GqaInputs, GqaParameters, check_custom_attention_inputs, check_inputs,
    check_outputs,
};
use super::group_query_attention_window::{RowMove, move_kv_cache_rows, plan_windowed_kv_cache};
use super::rotary_embedding::{PositionIds, RotaryParameters, run_rotary_embedding};

const GROUP_QUERY_ATTENTION: &str = "GroupQueryAttention";
const QUERY: usize = 0;
const KEY: usize = 1;
const VALUE: usize = 2;
const PAST_KEY: usize = 3;
const PAST_VALUE: usize = 4;
const SEQLENS_K: usize = 5;
const TOTAL_SEQUENCE_LENGTH: usize = 6;
const COS_CACHE: usize = 7;
const SIN_CACHE: usize = 8;
const POSITION_IDS: usize = 9;
const ATTENTION_BIAS: usize = 10;
const HEAD_SINK: usize = 11;
const K_SCALE: usize = 12;
const V_SCALE: usize = 13;
const Q_NORM_WEIGHT: usize = 14;
const K_NORM_WEIGHT: usize = 15;
const OUTPUT: usize = 0;
const PRESENT_KEY: usize = 1;
const PRESENT_VALUE: usize = 2;
const OUTPUT_QK: usize = 3;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

fn shape(dims: &[usize]) -> Result<TensorShape, KernelError> {
    Ok(TensorShape::new(dims).map_err(TensorError::from)?)
}

fn floats<'a>(t: &'a Tensor<'_>) -> Result<&'a [f32], KernelError> {
    Ok(t.as_slice::<f32>()?)
}

/// The settings the original reads from its environment and its system when it builds the kernel.
#[derive(Clone, Copy, Debug)]
pub(super) struct Options {
    /// The original's `ORT_GQA_DISABLE_FLASH_ATTENTION`: the attention by blocks off.
    pub(super) disable_flash: bool,
    /// The bytes of the second-level cache the attention by blocks sizes its blocks to; 0 takes the one the run gives,
    /// else the one of the CPU's identification words.
    pub(super) l2_cache_size: usize,
}

impl Options {
    /// The settings of the kernel the executor registers: the attention by blocks on and the cache of the machine.
    pub(super) fn detect() -> Options {
        Options { disable_flash: false, l2_cache_size: 0 }
    }

    /// The bytes of the second-level cache for the run of `ctx`, 0 when none is known.
    fn l2_cache_size(&self, ctx: &KernelContext<'_>) -> usize {
        [self.l2_cache_size, ctx.l2_cache_size()]
            .into_iter()
            .find(|&size| size > 0)
            .unwrap_or_else(platform::cache::l2_cache_size)
    }
}

/// What the original's `Compute` looks at to take the attention by blocks for float.
#[derive(Clone, Copy, Debug)]
pub(super) struct FlashCondition {
    /// The kernel's [`Options::disable_flash`].
    pub(super) disable_flash: bool,
    /// The total sequence length of the run.
    pub(super) total_sequence_length: usize,
    /// The node's softcap, 0 for none.
    pub(super) softcap: f32,
    /// The node's smooth softmax.
    pub(super) use_smooth_softmax: bool,
    /// The run has a head sink.
    pub(super) has_head_sink: bool,
    /// The node writes the scores out.
    pub(super) has_output_qk: bool,
    /// The attention has present key and value caches.
    pub(super) has_present: bool,
}

impl FlashCondition {
    /// The original's `use_flash` of float: none of the features the attention by blocks lacks, and more than one key.
    pub(super) fn holds(&self) -> bool {
        !self.disable_flash
            && self.total_sequence_length > 1
            && self.softcap == 0.0
            && !self.use_smooth_softmax
            && !self.has_head_sink
            && !self.has_output_qk
            && self.has_present
    }
}

struct GroupQueryAttention {
    base: GqaAttentionBase,
    /// The window of `sliding_window_cache=1` (its `local_window_size`, positive), `None` without a windowed cache.
    sliding_window: Option<usize>,
    options: Options,
    kernel: FloatKernel,
}

/// The inputs of a run.
struct Inputs<'a> {
    query: &'a Tensor<'a>,
    key: Option<&'a Tensor<'a>>,
    value: Option<&'a Tensor<'a>>,
    past_key: Option<&'a Tensor<'a>>,
    past_value: Option<&'a Tensor<'a>>,
    seqlens_k: &'a Tensor<'a>,
    cos_cache: Option<&'a Tensor<'a>>,
    sin_cache: Option<&'a Tensor<'a>>,
    position_ids: Option<&'a Tensor<'a>>,
    attention_bias: Option<&'a Tensor<'a>>,
    head_sink: Option<&'a Tensor<'a>>,
}

/// The original's `MaybeTransposeToBNSH` without a bias: `(B, S, N · H)` laid out as `(B, N, S, H)`. The checks of
/// the inputs make every input hold at least `B · S · N · H` values: the head size is the query's hidden size over
/// its heads, rounded down, and the key and value hold exactly theirs.
fn transpose_to_bnsh(input: &[f32], (b, n, s, h): (usize, usize, usize, usize)) -> Vec<f32> {
    let mut out = vec![0.0f32; b * n * s * h];
    if out.is_empty() {
        return out;
    }
    for (i, head) in out.chunks_mut(s * h).enumerate() {
        let (batch_index, head_index) = (i / n, i % n);
        for (seq, row) in head.chunks_mut(h).enumerate() {
            let src = ((batch_index * s + seq) * n + head_index) * h;
            row.copy_from_slice(&input[src..src + row.len()]);
        }
    }
    out
}

impl GroupQueryAttention {
    /// The original's checks of the quantization of the cache, before the other checks.
    fn check_quantization(&self, ctx: &KernelContext<'_>) -> Result<(), KernelError> {
        let base = &self.base;
        if !base.kv_quant_enabled {
            if base.kv_cache_bit_width != 0 {
                return Err(invalid(format!(
                    "kv_cache_bit_width must be 0 when quantization is disabled, got {}",
                    base.kv_cache_bit_width
                )));
            }
            return Ok(());
        }
        if base.k_quant_type != base.v_quant_type {
            return Err(invalid(
                "CPU GroupQueryAttention requires k_quant_type == v_quant_type, got different types",
            ));
        }
        if base.kv_cache_bit_width != 4 && base.kv_cache_bit_width != 8 {
            return Err(invalid(format!(
                "kv_cache_bit_width must be 4 or 8 when quantization is enabled, got {}",
                base.kv_cache_bit_width
            )));
        }
        let (Some(k_scale), Some(v_scale)) = (ctx.input(K_SCALE), ctx.input(V_SCALE)) else {
            let missing = if ctx.input(K_SCALE).is_none() { "k_scale" } else { "v_scale" };
            let kind = if missing == "k_scale" { "k_quant_type" } else { "v_quant_type" };
            return Err(invalid(format!("{missing} must be provided when {kind} is not NONE")));
        };
        if k_scale.dtype() != DataType::F32 {
            return Err(invalid("k_scale must be float tensor"));
        }
        if v_scale.dtype() != DataType::F32 {
            return Err(invalid("v_scale must be float tensor"));
        }
        Ok(())
    }

    /// The original's checks of the scales of a quantized cache, after those of the inputs.
    fn check_scales(&self, ctx: &KernelContext<'_>, head_size: usize) -> Result<(), KernelError> {
        if !self.base.kv_quant_enabled {
            return Ok(());
        }
        let expected = if self.base.k_quant_type == KvQuantizationType::PerChannel {
            self.base.kv_num_heads * head_size
        } else {
            1
        };
        for (index, name) in [(K_SCALE, "k_scale"), (V_SCALE, "v_scale")] {
            let size: usize = ctx.input(index).map_or(0, |t| t.shape().dims().iter().product());
            if size != expected {
                return Err(invalid(format!(
                    "{name} shape mismatch: expected {expected} elements, got {size}"
                )));
            }
        }
        Ok(())
    }
}

/// The original's checks of the values of `seqlens_k`, before they size the products. Its third one, that a decode
/// copies no more past rows (`seqlens_k + 1 - S`) than the past buffer holds, follows here from the first: a
/// non-windowed cache with new keys has `S` of them, and its present holds the past plus `S` rows (a dynamic cache)
/// or no more than the past (a static one), so `seqlens_k < present` leaves at most the past's rows to copy.
///
/// The totals of the batches (`seqlens_k + 1`) it gives are what the attention reads: no longer than the present
/// buffers of a non-windowed cache, and outside a first prompt no shorter than the sequence.
fn check_seqlens_k(p: &GqaParameters, seqlens_k: &[i32]) -> Result<Vec<usize>, KernelError> {
    let present = p.seqlen_present_kv_cache;
    let windowed = p.is_windowed_kv_cache;
    let total_of = |b: usize, k: i32| {
        // A windowed cache is shorter than the sequence it serves: its rows are bounded when the step is planned.
        let total = usize::try_from(k)
            .ok()
            .map(|k| k + 1)
            .filter(|&total| windowed || total <= present)
            .ok_or_else(|| {
                invalid(format!("seqlens_k[{b}] = {k} is out of range [0, {present})"))
            })?;
        if (windowed || !p.is_first_prompt) && total < p.sequence_length {
            return Err(invalid(format!(
                "seqlens_k[{b}] = {k} is too small for sequence_length {}",
                p.sequence_length
            )));
        }
        Ok(total)
    };
    seqlens_k.iter().take(p.batch_size).enumerate().map(|(b, &k)| total_of(b, k)).collect()
}

/// The query, key and value of a run laid out by head, the rotary embedding applied.
struct Laid {
    q: Vec<f32>,
    k: Option<Vec<f32>>,
    v: Option<Vec<f32>>,
}

impl GroupQueryAttention {
    /// The original's transposes and rotary embedding: the query, key and value `(B, N, S, H)`, or the three packed
    /// `(B, N + 2 N_kv, S, H)`.
    fn lay_out(
        &self,
        parallel: &dyn Parallel,
        x: &Inputs<'_>,
        p: &GqaParameters,
    ) -> Result<Laid, KernelError> {
        let (b, s, h) = (p.batch_size, p.sequence_length, p.head_size);
        let (n, kv_n) = (self.base.num_heads, self.base.kv_num_heads);
        let query = floats(x.query)?;
        let mut laid = if p.is_packed_qkv {
            Laid { q: transpose_to_bnsh(query, (b, n + 2 * kv_n, s, h)), k: None, v: None }
        } else {
            let l = p.kv_sequence_length;
            let key = x.key.map(floats).transpose()?.unwrap_or(&[]);
            let value = x.value.map(floats).transpose()?.unwrap_or(&[]);
            Laid {
                q: transpose_to_bnsh(query, (b, n, s, h)),
                k: Some(transpose_to_bnsh(key, (b, kv_n, l, h))),
                v: Some(transpose_to_bnsh(value, (b, kv_n, l, h))),
            }
        };
        if self.base.do_rotary {
            self.rotary(parallel, x, p, &mut laid)?;
        }
        Ok(laid)
    }

    /// The positions of the rotary embedding: the given ones, 0 for a first prompt, or those after the past of each
    /// batch.
    fn positions(x: &Inputs<'_>, p: &GqaParameters) -> Result<Vec<i64>, KernelError> {
        if let Some(position_ids) = x.position_ids {
            return Ok(position_ids.as_slice::<i64>()?.to_vec());
        }
        if p.is_first_prompt {
            return Ok(vec![0]);
        }
        let seqlens = x.seqlens_k.as_slice::<i32>()?;
        let s = p.sequence_length as i64;
        let mut ids = Vec::with_capacity(p.batch_size * p.sequence_length);
        // The positions after each batch's past: `past + i` for the `S` new tokens, all below the total.
        for &k in seqlens.iter().take(p.batch_size) {
            let total = i64::from(k) + 1;
            ids.extend(total - s..total);
        }
        Ok(ids)
    }

    /// The original's rotary embedding of the query and of the key (none for shared KV), the packed value copied.
    fn rotary(
        &self,
        parallel: &dyn Parallel,
        x: &Inputs<'_>,
        p: &GqaParameters,
        laid: &mut Laid,
    ) -> Result<(), KernelError> {
        let (Some(cos_cache), Some(sin_cache)) = (x.cos_cache, x.sin_cache) else {
            return Err(invalid("cos_cache and sin_cache must be provided when do_rotary is true"));
        };
        let (cos, sin) = (floats(cos_cache)?, floats(sin_cache)?);
        let (s, h) = (p.sequence_length, p.head_size);
        let (n, kv_n) = (self.base.num_heads, self.base.kv_num_heads);
        let heads = if p.is_packed_qkv { n + 2 * kv_n } else { n };
        let mut rp = RotaryParameters {
            batch_size: p.batch_size,
            sequence_length: s,
            head_size: h,
            rotary_embedding_dim: p.rotary_dim,
            num_heads: n,
            max_sequence_length: cos_cache.shape().dims()[0],
            head_stride: s * h,
            seq_stride: h,
            batch_stride: heads * s * h,
            position_ids_format: if p.is_first_prompt {
                PositionIds::Offset
            } else {
                PositionIds::PerToken
            },
        };
        let positions = Self::positions(x, p)?;
        let interleaved = self.base.rotary_interleaved;
        // The original's `RunRotaryEmbedding` with the operator's pool (`group_query_attention.cc`).
        let kernel = (self.kernel, parallel);
        if p.is_packed_qkv {
            let mut rotated = vec![0.0f32; laid.q.len()];
            run_rotary_embedding(
                kernel,
                &rp,
                &laid.q,
                &positions,
                cos,
                sin,
                &mut rotated,
                interleaved,
            )?;
            let k_at = n * s * h;
            rp.num_heads = kv_n;
            run_rotary_embedding(
                kernel,
                &rp,
                &laid.q[k_at..],
                &positions,
                cos,
                sin,
                &mut rotated[k_at..],
                interleaved,
            )?;
            // PackVIntoRotaryQKV: the value heads of each batch as they are.
            let v_at = (n + kv_n) * s * h;
            for batch in 0..p.batch_size {
                let at = batch * rp.batch_stride + v_at;
                rotated[at..at + kv_n * s * h].copy_from_slice(&laid.q[at..at + kv_n * s * h]);
            }
            laid.q = rotated;
            return Ok(());
        }
        let mut q_rotary = vec![0.0f32; laid.q.len()];
        run_rotary_embedding(
            kernel,
            &rp,
            &laid.q,
            &positions,
            cos,
            sin,
            &mut q_rotary,
            interleaved,
        )?;
        laid.q = q_rotary;
        // A separate key is always laid out here; shared KV (no new keys) rotates none.
        if p.kv_sequence_length > 0 {
            rp.num_heads = kv_n;
            rp.batch_stride = kv_n * rp.head_stride;
            for k in laid.k.iter_mut() {
                let mut k_rotary = vec![0.0f32; k.len()];
                run_rotary_embedding(
                    kernel,
                    &rp,
                    k,
                    &positions,
                    cos,
                    sin,
                    &mut k_rotary,
                    interleaved,
                )?;
                *k = k_rotary;
            }
        }
        Ok(())
    }
}

/// The buffers of the attention of a windowed cache, as the original redirects the past and present tensors.
struct Windowed {
    plan: super::group_query_attention_window::WindowedPlan,
    capacity: usize,
    /// The staging caches of a step that needs them.
    staged: Option<(Vec<f32>, Vec<f32>)>,
}

impl GroupQueryAttention {
    /// The original's switch to cache-relative coordinates: the plan of the step, the resident rows moved to where
    /// the attention reads them, and the parameters of the attention.
    fn plan_window(
        &self,
        window: usize,
        p: &mut GqaParameters,
        seqlens_k: &[i32],
        past: (&[f32], &[f32]),
        present: (&mut [f32], &mut [f32]),
    ) -> Windowed {
        let capacity = p.kv_cache_capacity;
        let plan =
            plan_windowed_kv_cache(&seqlens_k[..p.batch_size], p.sequence_length, capacity, window);
        let kv_n = self.base.kv_num_heads;
        let seed = RowMove {
            kv_num_heads: kv_n,
            src_capacity: capacity,
            dst_capacity: plan.staged_capacity,
            row: p.head_size,
            write_back: false,
        };
        let staged = if plan.use_staging {
            let len = p.batch_size * kv_n * plan.staged_capacity * p.head_size;
            let (mut k, mut v) = (vec![0.0f32; len], vec![0.0f32; len]);
            move_kv_cache_rows(Some(past.0), &mut k, &plan.steps, &seed);
            move_kv_cache_rows(Some(past.1), &mut v, &plan.steps, &seed);
            Some((k, v))
        } else {
            // Compact in place: the window moves to the front of the real cache, which then holds the past.
            move_kv_cache_rows(Some(past.0), present.0, &plan.steps, &seed);
            move_kv_cache_rows(Some(past.1), present.1, &plan.steps, &seed);
            None
        };
        p.is_first_prompt = false;
        p.is_subsequent_prompt = false;
        p.seqlen_past_kv_cache = plan.staged_capacity;
        p.seqlen_present_kv_cache = plan.staged_capacity;
        p.kv_cache_capacity = plan.staged_capacity;
        p.total_sequence_length =
            plan.cache_seqlens_k.iter().copied().max().map_or(0, |k| k as usize + 1);
        Windowed { plan, capacity, staged }
    }
}

/// What a run computes with: the kernel, the job's threads and the second-level cache.
struct Exec<'a> {
    kernel: FloatKernel,
    parallel: &'a dyn Parallel,
    l2_cache_size: usize,
}

impl GroupQueryAttention {
    /// The original's `run_attention` of float: the attention by blocks when [`FlashCondition`] holds, else the
    /// plain attention. `has_present` tells whether the attention has present caches to read.
    fn attend(
        &self,
        exec: &Exec<'_>,
        has_present: bool,
        p: &GqaParameters,
        a: &AttentionInputs<'_>,
        caches: KvCaches<'_>,
        outputs: AttentionOutputs<'_>,
    ) -> Result<(), KernelError> {
        let base = &self.base;
        let flash = FlashCondition {
            disable_flash: self.options.disable_flash,
            total_sequence_length: p.total_sequence_length,
            softcap: base.softcap,
            use_smooth_softmax: base.use_smooth_softmax,
            has_head_sink: a.head_sink.is_some(),
            has_output_qk: outputs.output_qk.is_some(),
            has_present,
        };
        if flash.holds() {
            let exec = (exec.kernel, exec.parallel, exec.l2_cache_size);
            return base.apply_attention_flash(exec, p, a, caches, outputs.output);
        }
        base.apply_attention((exec.kernel, exec.parallel), p, a, caches, outputs)
    }
}

/// The values of a tensor written into output `index` of `dims`, when the node produces it.
fn write_output(
    ctx: &mut KernelContext<'_>,
    index: usize,
    dims: &[usize],
    values: &[f32],
) -> Result<(), KernelError> {
    if let Some(out) = ctx.output(index, shape(dims)?)? {
        let out = out.as_mut_slice::<f32>()?;
        let len = out.len().min(values.len());
        out[..len].copy_from_slice(&values[..len]);
    }
    Ok(())
}

impl OpKernel for GroupQueryAttention {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        self.check_quantization(ctx)?;
        // The fused normalization of the query and key heads is not part of the CPU kernel.
        if ctx.input(Q_NORM_WEIGHT).is_some() || ctx.input(K_NORM_WEIGHT).is_some() {
            return Err(invalid(
                "GroupQueryAttention (CPU): q_norm_weight / k_norm_weight inputs are not supported. The per-head \
                 Q/K RMS normalization prologue is implemented only on the CUDA and WebGPU EPs.",
            ));
        }
        let x = Inputs {
            query: ctx.required_input(QUERY)?,
            key: ctx.input(KEY),
            value: ctx.input(VALUE),
            past_key: ctx.input(PAST_KEY),
            past_value: ctx.input(PAST_VALUE),
            seqlens_k: ctx.required_input(SEQLENS_K)?,
            cos_cache: ctx.input(COS_CACHE),
            sin_cache: ctx.input(SIN_CACHE),
            position_ids: ctx.input(POSITION_IDS),
            attention_bias: ctx.input(ATTENTION_BIAS),
            head_sink: ctx.input(HEAD_SINK),
        };
        let base = &self.base;
        let attributes = GqaAttributes {
            num_heads: base.num_heads,
            kv_num_heads: base.kv_num_heads,
            kv_cache_bit_width: usize::try_from(base.kv_cache_bit_width).unwrap_or(usize::MAX),
            sliding_window_cache: self.sliding_window.is_some(),
            local_window_size: base.local_window_size,
        };
        let gqa_inputs = GqaInputs {
            query: x.query,
            key: x.key,
            value: x.value,
            past_key: x.past_key,
            past_value: x.past_value,
            cos_cache: x.cos_cache,
            sin_cache: x.sin_cache,
            seqlens_k: x.seqlens_k,
            total_seqlen: ctx.required_input(TOTAL_SEQUENCE_LENGTH)?,
        };
        let mut p = check_inputs(&gqa_inputs, &attributes)?;
        check_custom_attention_inputs(x.position_ids, x.attention_bias, x.head_sink, &p)?;
        self.check_scales(ctx, p.head_size)?;
        let seqlens_k = x.seqlens_k.as_slice::<i32>()?;
        let totals = check_seqlens_k(&p, seqlens_k)?;

        let (b, s, h, kv_n) = (p.batch_size, p.sequence_length, p.head_size, base.kv_num_heads);
        let present_len = p.seqlen_present_kv_cache;
        let output_dims = [b, s, p.hidden_size];
        let present_dims = [b, kv_n, present_len, h];
        let qk_dims = [b, base.num_heads, s, p.total_sequence_length];
        let has_output_qk = ctx.output_type(OUTPUT_QK).is_some();
        check_outputs(has_output_qk, base.qk_output)?;
        if p.is_windowed_kv_cache && has_output_qk {
            return Err(invalid(
                "GroupQueryAttention (CPU): qk_output is not implemented with sliding_window_cache=1.",
            ));
        }
        if base.kv_quant_enabled {
            return Err(invalid(
                "GroupQueryAttention (CPU): a quantized KV cache needs the quantized KV kernels, which this build \
                 leaves out",
            ));
        }

        let laid = self.lay_out(ctx.parallel(), &x, &p)?;
        let past = match (x.past_key, x.past_value) {
            (Some(k), Some(v)) => Some((floats(k)?, floats(v)?)),
            _ => None,
        };
        let mut present_key = vec![0.0f32; b * kv_n * present_len * h];
        let mut present_value = vec![0.0f32; present_key.len()];
        let mut output = vec![0.0f32; b * s * p.hidden_size];
        let mut output_qk = has_output_qk.then(|| vec![0.0f32; qk_dims.iter().product()]);
        let bias_dims = x.attention_bias.map(|t| t.shape().dims().to_vec());
        let attention_bias = match (x.attention_bias, &bias_dims) {
            (Some(t), Some(dims)) => Some(GqaBias { data: floats(t)?, dims }),
            _ => None,
        };
        let head_sink = x.head_sink.map(floats).transpose()?;
        let has_present =
            ctx.output_type(PRESENT_KEY).is_some() && ctx.output_type(PRESENT_VALUE).is_some();
        let l2_cache_size =
            if self.options.disable_flash { 0 } else { self.options.l2_cache_size(ctx) };
        let exec = Exec { kernel: self.kernel, parallel: ctx.parallel(), l2_cache_size };

        // A windowed cache always has its past: the checks of the inputs refuse one without it.
        if let Some((window_size, past)) = self.sliding_window.zip(past) {
            let mut window = self.plan_window(
                window_size,
                &mut p,
                seqlens_k,
                past,
                (&mut present_key, &mut present_value),
            );
            // The plan's totals are its resident rows plus the step's, so they hold the sequence and fit in the
            // capacity the attention runs against.
            let cache_totals: Vec<usize> =
                window.plan.cache_seqlens_k.iter().map(|&k| k as usize + 1).collect();
            let a = AttentionInputs {
                q: &laid.q,
                k: laid.k.as_deref(),
                v: laid.v.as_deref(),
                head_sink,
                attention_bias,
                totals: &cache_totals,
            };
            let outputs = AttentionOutputs { output: &mut output, output_qk: None };
            let staged_capacity = window.plan.staged_capacity;
            match window.staged.as_mut() {
                Some((k, v)) => {
                    let caches = KvCaches {
                        past: None,
                        has_past: true,
                        past_buffer_sequence_length: staged_capacity,
                        present_key: k,
                        present_value: v,
                        present_buffer_sequence_length: staged_capacity,
                    };
                    self.attend(&exec, true, &p, &a, caches, outputs)?;
                    // Keep only the entries the window can still reach.
                    let back = RowMove {
                        kv_num_heads: kv_n,
                        src_capacity: staged_capacity,
                        dst_capacity: window.capacity,
                        row: h,
                        write_back: true,
                    };
                    move_kv_cache_rows(Some(k), &mut present_key, &window.plan.steps, &back);
                    move_kv_cache_rows(Some(v), &mut present_value, &window.plan.steps, &back);
                }
                None => {
                    let caches = KvCaches {
                        past: None,
                        has_past: true,
                        past_buffer_sequence_length: staged_capacity,
                        present_key: &mut present_key,
                        present_value: &mut present_value,
                        present_buffer_sequence_length: staged_capacity,
                    };
                    self.attend(&exec, has_present, &p, &a, caches, outputs)?;
                }
            }
        } else {
            let a = AttentionInputs {
                q: &laid.q,
                k: laid.k.as_deref(),
                v: laid.v.as_deref(),
                head_sink,
                attention_bias,
                totals: &totals,
            };
            let caches = KvCaches {
                past,
                has_past: past.is_some(),
                past_buffer_sequence_length: p.seqlen_past_kv_cache,
                present_key: &mut present_key,
                present_value: &mut present_value,
                present_buffer_sequence_length: present_len,
            };
            let outputs =
                AttentionOutputs { output: &mut output, output_qk: output_qk.as_deref_mut() };
            self.attend(&exec, has_present, &p, &a, caches, outputs)?;
        }
        write_output(ctx, OUTPUT, &output_dims, &output)?;
        write_output(ctx, PRESENT_KEY, &present_dims, &present_key)?;
        write_output(ctx, PRESENT_VALUE, &present_dims, &present_value)?;
        if let Some(qk) = &output_qk {
            write_output(ctx, OUTPUT_QK, &qk_dims, qk)?;
        }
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
    let base = GqaAttentionBase::new(info)?;
    let sliding_window = if info.attr_int_or("sliding_window_cache", 0)? == 1 {
        let window = usize::try_from(base.local_window_size).ok().filter(|&w| w > 0);
        Some(window.ok_or_else(|| {
            invalid(
                "GroupQueryAttention (CPU): sliding_window_cache=1 requires local_window_size > 0.",
            )
        })?)
    } else {
        None
    };
    Ok(Box::new(GroupQueryAttention {
        base,
        sliding_window,
        options,
        kernel: crate::cpu::float_kernel(info),
    }))
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with(info, Options::detect())
}

/// Registers the kernel of GroupQueryAttention built by `create`.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register_with(
    registry: &mut KernelRegistry,
    create: KernelCreateFn,
) -> Result<(), KernelRegistryError> {
    registry.register(def(GROUP_QUERY_ATTENTION, &[DataType::F32]), create)
}

/// Registers the kernel of GroupQueryAttention.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    register_with(registry, create)
}
