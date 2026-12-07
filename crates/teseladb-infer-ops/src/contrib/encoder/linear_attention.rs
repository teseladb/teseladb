// Origin: eaa135ca7691c9d833a6b9bb0ec24360738ae7294ef2600917cce9cdd84aa711
// Origin: 3a23e6b0764d2625ffc3d8c2f28173f2c3764704bd47d1c7c73b3f02998587b4
// Origin: ef782eb654c13d6ec4bb1bb709f666fc4f6e95629077f3e89efb759f16e96d1c
//! LinearAttention of the original's own domain (026 T262, FR-117), from its kernel on the CPU
//! (`contrib_ops/cpu/bert/linear_attention.cc`) and the checks of `linear_attention_helper.h`: a recurrent state
//! `S` of `(d_k, d_v)` for each batch and head of the values, which each token decays (`gated`), updates with
//! `k ⊗ v` or with the delta `β (v − Sᵀk)` (`delta`), and reads with the query, `scale · Sᵀq`. The query, key and value
//! come packed as `(B, T, heads · d)`; the key may have fewer heads than the values (several heads of the values share
//! one of the key) and the query more (standard grouping) or fewer (inverse grouping). The present state is
//! `(B, H_kv, d_k, d_v)`; the original's CPU kernel takes no window of states (`state_window` 0). The products go
//! through `teseladb-infer-math` when `d_k · d_v` reaches 4096, as the original sends them to its products there, and
//! by loops below; the pairs of batch and head go over the job's threads. The kernel is that of float, the one type
//! the original registers.

use teseladb_infer::exec::parallel::TensorOpCost;
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};
use teseladb_infer_math::gemm::{Gemm, Transpose};
use teseladb_infer_math::platform::FloatKernel;

use teseladb_infer_math::inplace::{Region, StridedMut, split_regions};

use super::attention_cpu_base::{for_each_item, math_error};
use super::def;

/// The cost of one task, a batch and head of the values (`linear_attention.cc:476-477`): about `3 · d_k · d_v`
/// operations for each of the `L` tokens.
pub(super) fn task_cost(seq_len: usize, d_k: usize, d_v: usize) -> TensorOpCost {
    TensorOpCost::cycles(seq_len as f64 * (d_k * d_v) as f64 * 3.0)
}

const LINEAR_ATTENTION: &str = "LinearAttention";
const QUERY: usize = 0;
const KEY: usize = 1;
const VALUE: usize = 2;
const PAST_STATE: usize = 3;
const DECAY: usize = 4;
const BETA: usize = 5;
const PRESENT_STATE: usize = 1;
/// The original's `kMaxStateWindow` (`attention_common.h`): the schema caps the window of states at 8.
const MAX_STATE_WINDOW: i64 = 8;
/// The default of `chunk_size`, which the original keeps for a prefill by chunks it does not run yet.
const DEFAULT_CHUNK_SIZE: i64 = 64;
/// The size of the state from which the original sends the products to its matrix product.
const MATRIX_PRODUCT_STATE_SIZE: usize = 4096;

/// The rules of the update of the state, by the names of attribute `update_rule`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateRule {
    Linear,
    Gated,
    Delta,
    GatedDelta,
}

impl UpdateRule {
    const LINEAR: &'static str = "linear";
    const GATED: &'static str = "gated";
    const DELTA: &'static str = "delta";
    const GATED_DELTA: &'static str = "gated_delta";
    const ALL: [UpdateRule; 4] =
        [UpdateRule::Linear, UpdateRule::Gated, UpdateRule::Delta, UpdateRule::GatedDelta];

    fn parse(name: &[u8]) -> Option<UpdateRule> {
        Self::ALL.into_iter().find(|rule| rule.name().as_bytes() == name)
    }

    fn name(self) -> &'static str {
        match self {
            UpdateRule::Linear => Self::LINEAR,
            UpdateRule::Gated => Self::GATED,
            UpdateRule::Delta => Self::DELTA,
            UpdateRule::GatedDelta => Self::GATED_DELTA,
        }
    }

    fn needs_decay(self) -> bool {
        matches!(self, UpdateRule::Gated | UpdateRule::GatedDelta)
    }

    /// Whether the rule reads `β` and the state's retrieval of the key, `Sᵀk`.
    fn needs_beta(self) -> bool {
        matches!(self, UpdateRule::Delta | UpdateRule::GatedDelta)
    }
}

/// The kernel of LinearAttention.
struct LinearAttention {
    q_num_heads: usize,
    kv_num_heads: usize,
    update_rule: UpdateRule,
    scale: f32,
    kernel: FloatKernel,
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The original's `linear_attention_helper::ParseStateWindow`.
fn parse_state_window(info: &KernelInfo<'_>) -> Result<i64, KernelError> {
    let value = info.attr_int_or("state_window", 0)?;
    if !(0..=MAX_STATE_WINDOW).contains(&value) {
        return Err(invalid(format!(
            "state_window must be in [0, {MAX_STATE_WINDOW}], got {value}"
        )));
    }
    Ok(value)
}

/// The original's `linear_attention_helper::CheckInputs` with no window of states: the shape of the state,
/// `(B, H_kv, d_k, d_v)`, which `past_state` must have.
fn check_inputs(
    (batch_size, kv_num_heads, d_k, d_v): (usize, usize, usize, usize),
    past_state: Option<&Tensor<'_>>,
) -> Result<TensorShape, KernelError> {
    let state_shape = TensorShape::new(&[batch_size, kv_num_heads, d_k, d_v])
        .map_err(TensorError::from)
        .map_err(KernelError::Tensor)?;
    if let Some(past) = past_state.filter(|past| *past.shape() != state_shape) {
        return Err(invalid(format!(
            "Input 'past_state' is expected to have shape {:?}, got {:?}. LinearAttention uses (batch_size, \
             kv_num_heads, d_k, d_v) when the state_window attribute is absent or 0, and (state_window, batch_size, \
             kv_num_heads, d_k, d_v) otherwise.",
            state_shape.dims(),
            past.shape().dims()
        )));
    }
    Ok(state_shape)
}

/// The sizes of a run.
#[derive(Clone, Copy)]
struct Dims {
    seq_len: usize,
    d_k: usize,
    d_v: usize,
    n_k_heads: usize,
    /// The heads of the query each head of the values serves; 0 for the inverse grouping.
    heads_per_group: usize,
    /// The heads of the output written by each head of the values.
    out_heads_per_task: usize,
    output_hidden: usize,
    kv_per_k_head: usize,
}

/// The decay and `β` of a run, with how they are laid out.
#[derive(Clone, Copy)]
struct Gates<'a> {
    decay: Option<&'a [f32]>,
    decay_per_key_dim: bool,
    beta: Option<&'a [f32]>,
    beta_per_head: bool,
}

/// The query, key and value of a run.
#[derive(Clone, Copy)]
struct Qkv<'a> {
    q: &'a [f32],
    k: &'a [f32],
    v: &'a [f32],
}

/// `out[j] = Σ_i x[i] · S[i, j]` over the state `s` of `(d_k, d_v)`: by the matrix product or by loops, as the
/// original's `use_mlas`.
fn read_state(
    kernel: FloatKernel,
    use_product: bool,
    s: &[f32],
    x: &[f32],
    out: &mut [f32],
    (d_k, d_v): (usize, usize),
) -> Result<(), KernelError> {
    if use_product {
        return Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::No,
            m: 1,
            n: d_v,
            k: d_k,
            alpha: 1.0,
            a: x,
            lda: d_k,
            b: s,
            ldb: d_v,
            beta: 0.0,
        }
        .run(kernel, out, d_v)
        .map_err(math_error);
    }
    for (j, o) in out.iter_mut().enumerate() {
        let mut acc = 0.0f32;
        for (i, &xi) in x.iter().enumerate() {
            acc += s[i * d_v + j] * xi;
        }
        *o = acc;
    }
    Ok(())
}

/// `S += k ⊗ u` over the state `s` of `(d_k, d_v)`.
fn add_outer(
    kernel: FloatKernel,
    use_product: bool,
    s: &mut [f32],
    k: &[f32],
    u: &[f32],
    (d_k, d_v): (usize, usize),
) -> Result<(), KernelError> {
    if use_product {
        return Gemm {
            trans_a: Transpose::No,
            trans_b: Transpose::No,
            m: d_k,
            n: d_v,
            k: 1,
            alpha: 1.0,
            a: k,
            lda: 1,
            b: u,
            ldb: d_v,
            beta: 1.0,
        }
        .run(kernel, s, d_v)
        .map_err(math_error);
    }
    for (row, &ki) in s.chunks_mut(d_v).zip(k) {
        row.iter_mut().zip(u).for_each(|(x, &y)| *x += ki * y);
    }
    Ok(())
}

impl LinearAttention {
    /// The original's `ProcessHead` for batch `b` and head of the values `h_kv`: the state `s` through every token,
    /// and the output of the task's heads into `out` of `(T, heads, d_v)`.
    fn process_head(
        &self,
        (s, out): (&mut [f32], &mut StridedMut<'_, f32>),
        x: Qkv<'_>,
        g: Gates<'_>,
        d: Dims,
        (b, h_kv): (usize, usize),
    ) -> Result<(), KernelError> {
        let (d_k, d_v, seq_len) = (d.d_k, d.d_v, d.seq_len);
        let (q_num, kv_num) = (self.q_num_heads, self.kv_num_heads);
        let h_k = h_kv / d.kv_per_k_head;
        let use_product = d_k * d_v >= MATRIX_PRODUCT_STATE_SIZE;
        let mut retrieved = vec![0.0f32; d_v];
        for t in 0..seq_len {
            let row = b * seq_len + t;
            let kt = &x.k[row * d.n_k_heads * d_k + h_k * d_k..][..d_k];
            let vt = &x.v[row * kv_num * d_v + h_kv * d_v..][..d_v];
            // Step 1: S *= exp(g_t).
            if let Some(decay) = g.decay {
                if g.decay_per_key_dim {
                    let gt = &decay[row * kv_num * d_k + h_kv * d_k..][..d_k];
                    for (s_row, &gi) in s.chunks_mut(d_v).zip(gt) {
                        let exp_g = gi.exp();
                        s_row.iter_mut().for_each(|x| *x *= exp_g);
                    }
                } else {
                    let exp_g = decay[row * kv_num + h_kv].exp();
                    s.iter_mut().for_each(|x| *x *= exp_g);
                }
            }
            // Step 2: retrieval = Sᵀ k_t.
            if self.update_rule.needs_beta() {
                read_state(self.kernel, use_product, s, kt, &mut retrieved, (d_k, d_v))?;
            }
            // Step 3: the update of the state.
            if let Some(beta) = g.beta {
                let bt = if g.beta_per_head { beta[row * kv_num + h_kv] } else { beta[row] };
                retrieved.iter_mut().zip(vt).for_each(|(r, &v)| *r = bt * (v - *r));
                add_outer(self.kernel, use_product, s, kt, &retrieved, (d_k, d_v))?;
            } else {
                add_outer(self.kernel, use_product, s, kt, vt, (d_k, d_v))?;
            }
            // Step 4: o_t = scale · q_tᵀ S for each head of the query of this group.
            let out_t = out.row_mut(t);
            for (g_i, ot) in out_t.chunks_mut(d_v).enumerate() {
                let h_q = if d.heads_per_group > 0 {
                    h_kv * d.heads_per_group + g_i
                } else {
                    h_kv * q_num / kv_num
                };
                let qt = &x.q[row * q_num * d_k + h_q * d_k..][..d_k];
                read_state(self.kernel, use_product, s, qt, ot, (d_k, d_v))?;
                if !use_product || self.scale != 1.0 {
                    ot.iter_mut().for_each(|o| *o *= self.scale);
                }
            }
        }
        Ok(())
    }
}

fn dims3<'a>(t: &'a Tensor<'_>, name: &str) -> Result<&'a [usize], KernelError> {
    let dims = t.shape().dims();
    if dims.len() != 3 {
        return Err(invalid(format!("{name} must be rank 3 (B, T, ...), got rank {}", dims.len())));
    }
    Ok(dims)
}

impl OpKernel for LinearAttention {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let query = ctx.input(QUERY).ok_or_else(|| invalid("query input is required"))?;
        let q_dims = query.shape().dims();
        if q_dims.len() != 3 {
            return Err(invalid(format!("query must be 3D [B, T, H*D], got {}D", q_dims.len())));
        }
        let (batch_size, seq_len, query_hidden) = (q_dims[0], q_dims[1], q_dims[2]);
        let (Some(key), Some(value)) = (ctx.input(KEY), ctx.input(VALUE)) else {
            return Err(invalid("key and value inputs are required"));
        };
        let (k_dims, v_dims) = (key.shape().dims(), value.shape().dims());
        if k_dims.len() != 3 || v_dims.len() != 3 {
            return Err(invalid("key and value must be 3D"));
        }
        if k_dims[0] != batch_size || v_dims[0] != batch_size {
            return Err(invalid("batch size mismatch"));
        }
        if k_dims[1] != seq_len || v_dims[1] != seq_len {
            return Err(invalid("sequence length mismatch"));
        }
        let (q_num, kv_num) = (self.q_num_heads, self.kv_num_heads);
        let d_k = query_hidden / q_num;
        if query_hidden != q_num * d_k {
            return Err(invalid("query hidden size must be divisible by q_num_heads"));
        }
        if d_k == 0 || k_dims[2] % d_k != 0 {
            return Err(invalid("key hidden size must be divisible by d_k"));
        }
        let n_k_heads = k_dims[2] / d_k;
        let d_v = v_dims[2] / kv_num;
        if v_dims[2] != kv_num * d_v {
            return Err(invalid("value hidden size must be divisible by kv_num_heads"));
        }
        let scale = if self.scale == 0.0 { 1.0 / (d_k as f32).sqrt() } else { self.scale };

        let rule = self.update_rule;
        let (decay, beta) = (ctx.input(DECAY), ctx.input(BETA));
        if rule.needs_decay() && decay.is_none() {
            return Err(invalid(format!(
                "decay input is required for update_rule={}",
                rule.name()
            )));
        }
        if rule.needs_beta() && beta.is_none() {
            return Err(invalid(format!("beta input is required for update_rule={}", rule.name())));
        }
        let mut gates =
            Gates { decay: None, decay_per_key_dim: false, beta: None, beta_per_head: false };
        if let Some(decay) = decay {
            let dims = dims3(decay, "decay")?;
            if dims[0] != batch_size || dims[1] != seq_len {
                return Err(invalid(format!(
                    "decay dims 0/1 must match (B={batch_size}, T={seq_len}), got ({}, {})",
                    dims[0], dims[1]
                )));
            }
            if dims[2] == kv_num * d_k {
                gates.decay_per_key_dim = true;
            } else if dims[2] != kv_num {
                return Err(invalid("decay last dim must be H_kv or H_kv*d_k"));
            }
            gates.decay = Some(decay.as_slice::<f32>()?);
        }
        if let Some(beta) = beta {
            let dims = dims3(beta, "beta")?;
            if dims[0] != batch_size || dims[1] != seq_len {
                return Err(invalid(format!(
                    "beta dims 0/1 must match (B={batch_size}, T={seq_len}), got ({}, {})",
                    dims[0], dims[1]
                )));
            }
            if dims[2] == kv_num {
                gates.beta_per_head = true;
            } else if dims[2] != 1 {
                return Err(invalid("beta last dim must be H_kv or 1"));
            }
            gates.beta = Some(beta.as_slice::<f32>()?);
        }
        // The decay and β of a rule that does not read them are not used, as in the original.
        if !rule.needs_decay() {
            gates.decay = None;
        }
        if !rule.needs_beta() {
            gates.beta = None;
        }

        let past_state = ctx.input(PAST_STATE);
        let state_shape = check_inputs((batch_size, kv_num, d_k, d_v), past_state)?;
        let heads_per_group = if q_num >= kv_num {
            if q_num % kv_num != 0 {
                return Err(invalid("q_num_heads must be divisible by kv_num_heads"));
            }
            q_num / kv_num
        } else {
            if kv_num % q_num != 0 {
                return Err(invalid("kv_num_heads must be divisible by q_num_heads (inverse GQA)"));
            }
            0
        };
        if n_k_heads == 0 || kv_num % n_k_heads != 0 {
            return Err(invalid("kv_num_heads must be divisible by n_k_heads"));
        }
        let d = Dims {
            seq_len,
            d_k,
            d_v,
            n_k_heads,
            heads_per_group,
            out_heads_per_task: heads_per_group.max(1),
            output_hidden: q_num.max(kv_num) * d_v,
            kv_per_k_head: kv_num / n_k_heads,
        };
        let x = Qkv {
            q: query.as_slice::<f32>()?,
            k: key.as_slice::<f32>()?,
            v: value.as_slice::<f32>()?,
        };
        let kernel = LinearAttention { scale, ..*self };

        // Each task updates the state of its batch and head of the values in the present state, which starts as the
        // past one, and writes the output of its heads in place, as the original's tasks write through `state_data`
        // and `output_data` (`linear_attention.cc:481-504`).
        let state_len = d_k * d_v;
        let tasks = batch_size * kv_num;
        let parallel = ctx.parallel();
        let mut present = match ctx.output_type(PRESENT_STATE) {
            Some(_) => Some(Tensor::zeroed(DataType::F32, state_shape, ctx.memory())?),
            None => None,
        };
        let mut own_state = Vec::new();
        let state: &mut [f32] = match present.as_mut() {
            Some(t) => t.as_mut_slice::<f32>()?,
            None => {
                own_state.resize(tasks * state_len, 0.0);
                &mut own_state
            }
        };
        if let Some(past) = past_state {
            state.copy_from_slice(past.as_slice::<f32>()?);
        }
        let output_shape = TensorShape::new(&[batch_size, seq_len, d.output_hidden])
            .map_err(TensorError::from)
            .map_err(KernelError::Tensor)?;
        let output = ctx.required_output(0, output_shape)?.as_mut_slice::<f32>()?;
        let span = d.out_heads_per_task * d_v;
        let regions: Vec<Region> = (0..tasks)
            .map(|task| {
                let (b, h_kv) = (task / kv_num, task % kv_num);
                let first_head = if heads_per_group > 0 { h_kv * heads_per_group } else { h_kv };
                Region {
                    offset: b * seq_len * d.output_hidden + first_head * d_v,
                    rows: seq_len,
                    cols: span,
                    ld: d.output_hidden,
                }
            })
            .collect();
        let views = split_regions(output, &regions).map_err(|e| invalid(format!("{e:?}")))?;
        let mut items: Vec<_> = state.chunks_mut(state_len.max(1)).zip(views).collect();
        // `linear_attention.cc:474-504`: `TryParallelFor` over the tasks at `3 · L · d_k · d_v` cycles each.
        for_each_item(parallel, &mut items, &task_cost(seq_len, d_k, d_v), &|task, (s, out)| {
            kernel.process_head((s, out), x, gates, d, (task / kv_num, task % kv_num))
        })?;
        drop(items);
        if let Some(t) = present {
            ctx.set_output(PRESENT_STATE, t)?;
        }
        Ok(())
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    // The original's bound of 1.31.1: a head count is an int in [1, INT_MAX].
    let positive = |name: &str| -> Result<usize, KernelError> {
        let value = info.attr_int_or(name, 0)?;
        i32::try_from(value)
            .ok()
            .filter(|&v| v > 0)
            .map(|v| v as usize)
            .ok_or_else(|| invalid(format!("{name} must be an integer in [1, INT_MAX]")))
    };
    let q_num_heads = positive("q_num_heads")?;
    let kv_num_heads = positive("kv_num_heads")?;
    let update_rule =
        UpdateRule::parse(info.attr_string_or("update_rule", UpdateRule::GATED_DELTA.as_bytes())?)
            .ok_or_else(|| {
                invalid("update_rule must be one of: linear, gated, delta, gated_delta")
            })?;
    let scale = info.attr_float_or("scale", 0.0)?;
    // chunk_size is kept by the original for a prefill by chunks it does not run yet.
    let _chunk_size = info.attr_int_or("chunk_size", DEFAULT_CHUNK_SIZE)?;
    if parse_state_window(info)? != 0 {
        return Err(invalid(
            "CPU LinearAttention does not support state_window > 0 (CUDA EP only)",
        ));
    }
    Ok(Box::new(LinearAttention {
        q_num_heads,
        kv_num_heads,
        update_rule,
        scale,
        kernel: crate::cpu::float_kernel(info),
    }))
}

/// Registers the kernel of LinearAttention.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def(LINEAR_ATTENTION, &[DataType::F32]), create)
}
