// Origin: 23144b6da0aeff30a98454a03eafd059f0d6db1d6be186153c6ba68d0b76928e
//! QAttention (026 T266, FR-117), from the original's kernel on the CPU (`attention_quant.cc`): `Q`, `K` and `V` of
//! each head are the quantized product of the `u8` input and the weights of the head (`u8` or `i8`), each sum scaled
//! by the input's scale times the weight's (for the tensor or per column) plus the bias, then the attention of the
//! float Attention (`encoder::attention::attend`, the original's `AttentionCPUBase::ApplyAttention`). When the
//! weights are a weight of the graph the kernel packs the columns of each head before the first run, as the
//! original's `PrePack`.

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel};
use teseladb_infer::tensor::{DataType, Tensor, TensorShape};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::{
    OutputScale, PackedQuantB, QGemm, QuantB, QuantKernel, QuantOperand, ZeroPointB,
    scale_bias_output,
};

use super::common::{first, invalid, is_scalar_or_1_element_vector};
use crate::contrib::encoder::attention::{Projections, States, attend};
use crate::contrib::encoder::attention_base::{AttentionBase, Parameters};
use crate::contrib::encoder::attention_cpu_base::for_each_chunk;
use crate::quantization::common::bytes;

const IN_INPUT: usize = 0;
const IN_WEIGHTS: usize = 1;
const IN_BIAS: usize = 2;
const IN_INPUT_SCALE: usize = 3;
const IN_WEIGHT_SCALE: usize = 4;
const IN_MASK_INDEX: usize = 5;
const IN_INPUT_ZERO_POINT: usize = 6;
const IN_WEIGHT_ZERO_POINT: usize = 7;
const IN_PAST: usize = 8;

/// The weights packed before the first run: one packed matrix per head of Q, K and V in that order, with the shape
/// of the weights.
struct PackedWeights {
    heads: Vec<PackedQuantB>,
    shape: TensorShape,
}

/// The kernel of QAttention.
struct QAttention {
    base: AttentionBase,
    packed: Option<PackedWeights>,
    quant_kernel: QuantKernel,
    kernel: FloatKernel,
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QAttention {
        base: AttentionBase::new(info, true)?,
        packed: None,
        quant_kernel: crate::cpu::quant_kernel(info),
        kernel: crate::cpu::float_kernel(info),
    }))
}

/// The weights of a run: packed, or the input's bytes and sign.
enum Weights<'a> {
    Packed(&'a [PackedQuantB]),
    Plain(&'a [u8], bool),
}

/// The scales and zero points of the weights, already multiplied by the input's scale, and the zero point of the input.
struct Quant<'a> {
    input_zero_point: u8,
    scales: &'a [f32],
    scale_per_column: bool,
    zero_points: &'a [u8],
    zero_point_per_column: bool,
}

impl QAttention {
    /// The original's per-column checks: a weight scale or zero point that is not a scalar holds one value per column.
    fn check_per_column(
        t: &Tensor<'_>,
        what: &str,
        hidden_size_x3: usize,
    ) -> Result<bool, KernelError> {
        if is_scalar_or_1_element_vector(t) {
            return Ok(false);
        }
        let dims = t.shape().dims();
        if dims.len() != 1 || dims[0] != hidden_size_x3 {
            return Err(invalid(format!(
                "Input '{what}' must be a scalar or a 1D tensor of size 3 * hidden_size (= {hidden_size_x3}), got \
                 shape {dims:?}"
            )));
        }
        Ok(true)
    }

    /// `Q`, `K` and `V` of every head: the quantized products scaled, plus the bias.
    fn project(
        &self,
        ctx: &KernelContext<'_>,
        params: &Parameters,
        input: &[u8],
        weights: &Weights<'_>,
        bias: &[f32],
        quant: &Quant<'_>,
    ) -> Result<Projections, KernelError> {
        let (b, s, d) = (params.batch_size, params.sequence_length, params.input_hidden_size);
        let (n, hidden_size, head_size) =
            (self.base.num_heads, params.hidden_size, params.head_size);
        let mut buffers = [
            vec![0.0f32; b * n * s * head_size],
            vec![0.0f32; b * n * s * head_size],
            vec![0.0f32; b * n * s * head_size],
        ];
        for (qkv_index, buffer) in buffers.iter_mut().enumerate() {
            for_each_chunk(ctx.parallel(), buffer, s * head_size, &|i, dest| {
                let (batch_index, head_index) = (i / n, i % n);
                let weights_offset = qkv_index * hidden_size + head_index * head_size;
                let b_operand = match *weights {
                    Weights::Packed(heads) => QuantB::Packed(&heads[weights_offset / head_size]),
                    Weights::Plain(data, signed) => QuantB::Plain(QuantOperand {
                        data: &data[weights_offset..],
                        ld: 3 * hidden_size,
                        signed,
                    }),
                };
                let zero_point_b = if quant.zero_point_per_column {
                    ZeroPointB::Column(&quant.zero_points[weights_offset..])
                } else {
                    ZeroPointB::Tensor(quant.zero_points[0])
                };
                let a = QuantOperand { data: &input[batch_index * s * d..], ld: d, signed: false };
                let mut sums = vec![0i32; s * head_size];
                QGemm {
                    m: s,
                    n: head_size,
                    k: d,
                    a,
                    zero_point_a: quant.input_zero_point,
                    b: b_operand,
                    zero_point_b,
                }
                .run(self.quant_kernel, &mut sums, head_size)
                .map_err(|e| invalid(e.to_string()))?;
                let scale = if quant.scale_per_column {
                    OutputScale::Column(&quant.scales[weights_offset..])
                } else {
                    OutputScale::Tensor(quant.scales[0])
                };
                let bias = &bias[weights_offset..weights_offset + head_size];
                scale_bias_output(
                    &sums,
                    head_size,
                    [s, head_size],
                    scale,
                    Some(bias),
                    dest,
                    head_size,
                )
                .map_err(|e| invalid(e.to_string()))
            })?;
        }
        let [q, k, v] = buffers;
        Ok(Projections { q, k, v })
    }
}

impl OpKernel for QAttention {
    fn pre_pack(&mut self, input: usize, weights: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != IN_WEIGHTS || weights.shape().rank() != 2 {
            return Ok(false);
        }
        let dims = weights.shape().dims();
        let (input_hidden_size, hidden_size_x3) = (dims[0], dims[1]);
        let hidden_size = hidden_size_x3 / 3;
        let n = self.base.num_heads;
        // Weights of an unexpected shape stay unpacked.
        if hidden_size == 0 || hidden_size % n != 0 || hidden_size_x3 != 3 * hidden_size {
            return Ok(false);
        }
        let head_size = hidden_size / n;
        let signed = weights.dtype() == DataType::I8;
        let data = bytes(weights)?;
        let heads = (0..3 * n)
            .map(|i| {
                let b = QuantOperand { data: &data[i * head_size..], ld: hidden_size_x3, signed };
                PackedQuantB::new(self.quant_kernel, false, head_size, input_hidden_size, b)
                    .map_err(|e| invalid(e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.packed = Some(PackedWeights { heads, shape: *weights.shape() });
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.packed.as_ref().map_or(0, |p| p.heads.iter().map(PackedQuantB::size_in_bytes).sum())
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        if let Some(p) = &self.packed {
            out.extend(p.heads.iter().flat_map(PackedQuantB::buffers));
        }
    }

    /// The weights of each head of Q, K and V packed, the same with every kernel: the panels have one layout for all
    /// of them.
    fn pre_pack_bound(&self, input: usize, weights: &Tensor<'_>) -> Option<usize> {
        if input != IN_WEIGHTS || weights.shape().rank() != 2 {
            return None;
        }
        let dims = weights.shape().dims();
        let (input_hidden_size, hidden_size_x3) = (dims[0], dims[1]);
        let hidden_size = hidden_size_x3 / 3;
        let n = self.base.num_heads;
        if hidden_size == 0 || hidden_size % n != 0 || hidden_size_x3 != 3 * hidden_size {
            return None;
        }
        let head = PackedQuantB::bytes_for(hidden_size / n, input_hidden_size);
        Some(head.and_then(|h| h.checked_mul(3 * n)).unwrap_or(usize::MAX))
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), Some(self.quant_kernel.name()))
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(IN_INPUT)?;
        let weights =
            if self.packed.is_some() { None } else { Some(ctx.required_input(IN_WEIGHTS)?) };
        let bias = ctx.required_input(IN_BIAS)?;
        let input_scale = ctx.required_input(IN_INPUT_SCALE)?;
        let weight_scale = ctx.required_input(IN_WEIGHT_SCALE)?;
        let mask_index = ctx.input(IN_MASK_INDEX);
        let input_zero_point = ctx.input(IN_INPUT_ZERO_POINT);
        let weight_zero_point = ctx.input(IN_WEIGHT_ZERO_POINT);
        let past = ctx.input(IN_PAST);
        let weights_shape = match (&self.packed, weights) {
            (Some(p), _) => p.shape,
            (None, Some(w)) => *w.shape(),
            (None, None) => return Err(KernelError::MissingInput { index: IN_WEIGHTS }),
        };
        let params = self.base.check_inputs(
            input.shape(),
            &weights_shape,
            bias.shape(),
            mask_index,
            past,
            None,
        )?;
        if !is_scalar_or_1_element_vector(input_scale) {
            return Err(invalid("input scale must be a scalar or 1D tensor of size 1"));
        }
        let input_scale = first::<f32>(input_scale)?;
        let input_zero_point = match input_zero_point {
            None => 0,
            Some(z) if is_scalar_or_1_element_vector(z) => bytes(z)?[0],
            Some(_) => {
                return Err(invalid("input zero point must be a scalar or 1D tensor of size 1."));
            }
        };
        let hidden_size_x3 = weights_shape.dims()[1];
        let scale_per_column =
            Self::check_per_column(weight_scale, "weight_scale", hidden_size_x3)?;
        let (zero_points, zero_point_per_column) = match weight_zero_point {
            Some(z) => {
                let per_column = Self::check_per_column(z, "weight_zero_point", hidden_size_x3)?;
                (bytes(z)?.into_owned(), per_column)
            }
            None => (vec![0], false),
        };
        let scales: Vec<f32> =
            weight_scale.as_slice::<f32>()?.iter().map(|&s| s * input_scale).collect();
        let quant = Quant {
            input_zero_point,
            scales: &scales,
            scale_per_column,
            zero_points: &zero_points,
            zero_point_per_column,
        };
        let input_bytes = bytes(input)?;
        let plain;
        let weights = match (&self.packed, weights) {
            (Some(p), _) => Weights::Packed(&p.heads),
            (None, Some(w)) => {
                plain = bytes(w)?;
                Weights::Plain(&plain, w.dtype() == DataType::I8)
            }
            (None, None) => return Err(KernelError::MissingInput { index: IN_WEIGHTS }),
        };
        let projections =
            self.project(ctx, &params, &input_bytes, &weights, bias.as_slice::<f32>()?, &quant)?;
        let states = States { mask_index, past, attention_bias: None };
        attend(&self.base, self.kernel, ctx, &params, &projections, &states)
    }
}
