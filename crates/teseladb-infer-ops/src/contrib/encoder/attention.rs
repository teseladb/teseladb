// Origin: 7d9b0131a6117765511c301d350264cc8a01e29627f49f93db24ff48cb642c4a
//! Attention of the original's own domain (026 T262, FR-117), from its kernel on the CPU (`contrib_ops/cpu/bert/
//! attention.cc`): `Q`, `K` and `V` of each head projected from the input with the packed weights and the bias, then
//! the attention of [`super::attention_cpu_base`] with the past state of `(2, B, N, P, H)` before the new keys and
//! values; output 1 is the present state of `(2, B, N, P + S, H)`. When the weights are a weight of the graph the
//! kernel reorders the columns of each head into the panels of the product before the first run, as the original's
//! `PrePack`. The kernel is that of float, the one type the original registers.

use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel,
};
use teseladb_infer::tensor::{DataType, Tensor, TensorError, TensorShape};
use teseladb_infer_math::gemm::{Gemm, PackedB, PackedGemm, Transpose};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::attention_base::{AttentionBase, MaskType, Parameters};
use super::attention_cpu_base::{
    AttentionBias, Inputs, MaskIndex, Outputs, apply_attention, math_error,
};
use super::{CONTRIB_VERSION, T};
use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};
use teseladb_infer_math::parallel::try_simple_parallel;

/// The input of the weights.
const WEIGHTS: usize = 1;
/// The output of the present state.
const PRESENT: usize = 1;

/// The kernel of Attention.
struct Attention {
    base: AttentionBase,
    /// The weights of Q, K and V reordered for each head, and the shape of the weights they come from.
    packed: Option<([Vec<PackedB>; 3], TensorShape)>,
    kernel: FloatKernel,
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

/// The Q, K and V of a run, `(B, N, S, H)`, `(B, N, S, H)` and `(B, N, S, H_v)`.
pub(crate) struct Projections {
    pub(crate) q: Vec<f32>,
    pub(crate) k: Vec<f32>,
    pub(crate) v: Vec<f32>,
}

impl Attention {
    /// The hidden sizes of Q, K and V the weights of `dims` hold, as the original's `PrePack` reads them; `None` when
    /// they do not divide into the heads.
    fn qkv_hidden_sizes(&self, dims: &[usize]) -> Option<[usize; 3]> {
        let n = self.base.num_heads;
        let sizes = if self.base.qkv_hidden_sizes.is_empty() {
            let hidden_size = dims[1] / 3;
            [hidden_size; 3]
        } else {
            let mut sizes = [0; 3];
            for (size, &v) in sizes.iter_mut().zip(&self.base.qkv_hidden_sizes) {
                *size = usize::try_from(v).ok()?;
            }
            sizes
        };
        sizes.iter().all(|&size| size > 0 && size % n == 0).then_some(sizes)
    }

    /// `Q`, `K` and `V` of every head: the bias, then plus the input times the weights of the head.
    fn project(
        &self,
        ctx: &KernelContext<'_>,
        params: &Parameters,
        input: &[f32],
        weights: Option<&[f32]>,
        bias: &[f32],
    ) -> Result<Projections, KernelError> {
        let (b, s, d_in, n) = (
            params.batch_size,
            params.sequence_length,
            params.input_hidden_size,
            self.base.num_heads,
        );
        let qkv_hidden_size = 2 * params.hidden_size + params.v_hidden_size;
        let head_sizes = [params.head_size, params.head_size, params.v_head_size];
        // `bert/attention.cc:253-262`: one `TryParallelFor` over the 3·B·N projections, Q, K and V of each head in turn,
        // each costing S·H·D_in; each projection writes its head of Q, K or V in place.
        let units = 3 * b * n;
        let unit_len = |i: usize| s * head_sizes[i % 3];
        let cost = TensorOpCost::cycles(s as f64 * params.head_size as f64 * d_in as f64);
        let ranges = blocks(units, &cost, degree_of_parallelism(ctx.parallel()));
        let project = |i: usize, dest: &mut [f32]| -> Result<(), KernelError> {
            // An empty sequence or a head of size zero has nothing to project.
            if dest.is_empty() {
                return Ok(());
            }
            let qkv_index = i % 3;
            let (batch_index, head_index) = ((i / 3) / n, (i / 3) % n);
            let head_size = head_sizes[qkv_index];
            let bias_offset = qkv_index * params.hidden_size + head_index * head_size;
            for row in dest.chunks_mut(head_size) {
                row.copy_from_slice(&bias[bias_offset..bias_offset + head_size]);
            }
            let a = &input[batch_index * s * d_in..(batch_index + 1) * s * d_in];
            match (&self.packed, weights) {
                (Some((packed, _)), _) => PackedGemm {
                    trans_a: Transpose::No,
                    m: s,
                    alpha: 1.0,
                    a,
                    lda: d_in,
                    b: &packed[qkv_index][head_index],
                    beta: 1.0,
                }
                .run(self.kernel, dest, head_size),
                (None, Some(weights)) => Gemm {
                    trans_a: Transpose::No,
                    trans_b: Transpose::No,
                    m: s,
                    n: head_size,
                    k: d_in,
                    alpha: 1.0,
                    a,
                    lda: d_in,
                    b: &weights[bias_offset..],
                    ldb: qkv_hidden_size,
                    beta: 1.0,
                }
                .run(self.kernel, dest, head_size),
                (None, None) => return Err(invalid("Attention: the weights are missing")),
            }
            .map_err(math_error)
        };
        let mut buffers = [
            vec![0.0f32; b * n * s * head_sizes[0]],
            vec![0.0f32; b * n * s * head_sizes[1]],
            vec![0.0f32; b * n * s * head_sizes[2]],
        ];
        {
            // Unit `i` writes its head of Q, K or V in place, as the original's projections write theirs; a head of an
            // empty sequence or of size zero is an empty slice.
            let [q, k, v] = &mut buffers;
            let mut rest: [&mut [f32]; 3] = [q, k, v];
            let mut dests: Vec<&mut [f32]> = (0..units)
                .map(|i| {
                    let (head, tail) = std::mem::take(&mut rest[i % 3]).split_at_mut(unit_len(i));
                    rest[i % 3] = tail;
                    head
                })
                .collect();
            let tasks: Vec<_> = ranges
                .into_iter()
                .rev()
                .map(|range| {
                    let mut block = dests.split_off(range.start);
                    move || {
                        for (i, dest) in range.clone().zip(block.iter_mut()) {
                            project(i, dest)?;
                        }
                        Ok::<(), KernelError>(())
                    }
                })
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            try_simple_parallel(ctx.parallel(), tasks)?;
        }
        let [q, k, v] = buffers;
        Ok(Projections { q, k, v })
    }
}

impl OpKernel for Attention {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let weights = if self.packed.is_some() { None } else { Some(ctx.required_input(WEIGHTS)?) };
        let bias = ctx.required_input(2)?;
        let mask_index = ctx.input(3);
        let past = ctx.input(4);
        let attention_bias = ctx.input(5);
        let weights_shape = match (&self.packed, weights) {
            (Some((_, shape)), _) => *shape,
            (None, Some(w)) => *w.shape(),
            (None, None) => return Err(invalid("Attention: the weights are missing")),
        };
        let params = self.base.check_inputs(
            input.shape(),
            &weights_shape,
            bias.shape(),
            mask_index,
            past,
            attention_bias,
        )?;
        if params.do_rotary {
            return Err(invalid(
                "Rotary embedding is not supported in Attention CPU kernel. Please fuse the model with MHA + \
                 RotaryEmbedding.",
            ));
        }
        let projections = self.project(
            ctx,
            &params,
            input.as_slice::<f32>()?,
            weights.map(Tensor::as_slice::<f32>).transpose()?,
            bias.as_slice::<f32>()?,
        )?;
        let states = States { mask_index, past, attention_bias };
        attend(&self.base, self.kernel, ctx, &params, &projections, &states)
    }

    /// The weights are of `T`, float, the one type the kernel is registered for.
    fn pre_pack(&mut self, input: usize, weights: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != WEIGHTS || weights.shape().rank() != 2 {
            return Ok(false);
        }
        let dims = weights.shape().dims();
        let given = &self.base.qkv_hidden_sizes;
        if !given.is_empty() {
            if given.len() != 3 {
                return Err(invalid("qkv_hidden_sizes attribute should have 3 elements"));
            }
            if given.iter().any(|&size| size <= 0) {
                return Err(invalid("qkv_hidden_sizes values should be positive"));
            }
        }
        let Some(sizes) = self.qkv_hidden_sizes(dims) else { return Ok(false) };
        let n = self.base.num_heads;
        let input_hidden_size = dims[0];
        let col_size = sizes.iter().try_fold(0usize, |acc, &size| acc.checked_add(size));
        if col_size != Some(dims[1]) {
            return Err(invalid(
                "Input 'weights' dimension 1 should have same length as sum of Q/K/V hidden sizes",
            ));
        }
        let col_size = dims[1];
        let data = weights.as_slice::<f32>()?;
        let mut packed: [Vec<PackedB>; 3] = Default::default();
        let mut start = 0;
        for (qkv_index, heads) in packed.iter_mut().enumerate() {
            let head_size = sizes[qkv_index] / n;
            for head in 0..n {
                let offset = start + head * head_size;
                heads.push(
                    PackedB::new(
                        Transpose::No,
                        head_size,
                        input_hidden_size,
                        &data[offset..],
                        col_size,
                    )
                    .map_err(math_error)?,
                );
            }
            start += sizes[qkv_index];
        }
        self.packed = Some((packed, *weights.shape()));
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.packed
            .as_ref()
            .map_or(0, |(heads, _)| heads.iter().flatten().map(PackedB::size_in_bytes).sum())
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        if let Some((heads, _)) = &self.packed {
            out.extend(heads.iter().flatten().map(PackedB::bytes));
        }
    }

    /// The panels of each head have one layout with every kernel.
    fn pre_pack_bound(&self, input: usize, weights: &Tensor<'_>) -> Option<usize> {
        if input != WEIGHTS || weights.shape().rank() != 2 {
            return None;
        }
        let dims = weights.shape().dims();
        let sizes = self.qkv_hidden_sizes(dims)?;
        if dims[1] != sizes.iter().sum::<usize>() {
            return None;
        }
        let n = self.base.num_heads;
        let bytes = sizes.iter().try_fold(0usize, |acc, &size| {
            let head = PackedB::bytes_for(size / n, dims[0])?;
            acc.checked_add(head.checked_mul(n)?)
        });
        Some(bytes.unwrap_or(usize::MAX))
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// The inputs of a run besides the projections: the mask, the past state and the attention bias.
#[derive(Clone, Copy)]
pub(crate) struct States<'a> {
    pub(crate) mask_index: Option<&'a Tensor<'a>>,
    pub(crate) past: Option<&'a Tensor<'a>>,
    pub(crate) attention_bias: Option<&'a Tensor<'a>>,
}

/// The original's `ApplyAttention` of `AttentionCPUBase` from the projected `Q`, `K` and `V`, with the past state of
/// `(2, B, N, P, H)` before the new keys and values: output 0 and, when the node has it, the present state of output 1.
/// QAttention runs it after its quantized projection.
pub(crate) fn attend(
    base: &AttentionBase,
    kernel: FloatKernel,
    ctx: &mut KernelContext<'_>,
    params: &Parameters,
    projections: &Projections,
    states: &States<'_>,
) -> Result<(), KernelError> {
    let States { mask_index, past, attention_bias } = *states;
    let (b, s, n, hv) =
        (params.batch_size, params.sequence_length, base.num_heads, params.v_head_size);
    let p = params.past_sequence_length;
    let mut output = vec![0.0f32; b * s * params.v_hidden_size];
    let present_dims = [2, b, n, s + p, hv];
    let wants_present = ctx.output_type(PRESENT).is_some();
    if past.is_some() && !wants_present {
        return Err(invalid("Expect to have present state output when past state input is given"));
    }
    let mut present =
        if wants_present { vec![0.0f32; 2 * b * n * (s + p) * hv] } else { Vec::new() };
    let half = present.len() / 2;
    let (present_key, present_value) = present.split_at_mut(half);
    let past_data = past.map(Tensor::as_slice::<f32>).transpose()?;
    let (past_key, past_value) = match past_data {
        Some(past) => {
            let (k, v) = past.split_at(past.len() / 2);
            (Some(k), Some(v))
        }
        None => (None, None),
    };
    let mask = match params.mask_type {
        MaskType::None => None,
        _ => mask_index,
    };
    let inputs = Inputs {
        q: &projections.q,
        k: &projections.k,
        v: &projections.v,
        mask_index: mask
            .map(|m| {
                Ok::<_, KernelError>(MaskIndex {
                    data: m.as_slice::<i32>()?,
                    dims: m.shape().dims(),
                })
            })
            .transpose()?,
        past_key,
        past_value,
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
        kv_sequence_length: s,
        past_sequence_length: p,
        qk_head_size: params.head_size,
        v_head_size: hv,
        v_hidden_size: params.v_hidden_size,
    };
    let outputs = Outputs {
        output: &mut output,
        present_key: wants_present.then_some(present_key),
        present_value: wants_present.then_some(present_value),
        output_qk: None,
    };
    apply_attention(base, kernel, ctx.parallel(), &inputs, outputs)?;
    let output_shape = TensorShape::new(&[b, s, params.v_hidden_size])
        .map_err(TensorError::from)
        .map_err(KernelError::Tensor)?;
    ctx.required_output(0, output_shape)?.as_mut_slice::<f32>()?.copy_from_slice(&output);
    if wants_present {
        let shape = TensorShape::new(&present_dims)
            .map_err(TensorError::from)
            .map_err(KernelError::Tensor)?;
        ctx.required_output(PRESENT, shape)?.as_mut_slice::<f32>()?.copy_from_slice(&present);
    }
    Ok(())
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Attention {
        base: AttentionBase::new(info, false)?,
        packed: None,
        kernel: crate::cpu::float_kernel(info),
    }))
}

/// Registers the kernel of Attention.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let def = KernelDef::builder("Attention")
        .domain(ONNX_DOMAIN_CONTRIB)
        .since_version(CONTRIB_VERSION)
        .type_constraint(T, &[DataType::F32])
        .build();
    registry.register(def, create)
}
