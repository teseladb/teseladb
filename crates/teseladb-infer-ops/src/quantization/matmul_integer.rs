// Origin: 3d0ec0f01c3759f641eec26fb6ff8e4e3d21acc749d7b78ed64bf3bae6eb1e5b
// Origin: bcf07a4e066296a430b383a0c9bdd19d8957a7d99040907a877980818d52b394
//! MatMulInteger of the standard domain (026 T260, FR-117), from the original's `matmul_integer.cc` and the base it
//! shares with QLinearMatMul (`matmul_integer_base.h`): the shapes of the batched product from
//! [`MatMulComputeHelper`], then one quantized product `(A - za) · (B - zb)` of `teseladb-infer-math` per matrix of
//! the output, with the zero point of `B` for the tensor or per column. A weight `B` of two dimensions is packed once
//! before the first run (the original's `PrePack`), for the sign of `A` the node declares.
//!
//! The original's base also holds the dynamic quantization of its contrib operators with the kernels of an external
//! library (`USE_KLEIDIAI`), which a build without that library leaves out, as this one does; its reads of the zero
//! point, the scale and the bias of `B` as constants of the graph belong to that path, so the zero points are read at
//! each run.

use std::borrow::Cow;

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Tensor, TensorShape};
use teseladb_infer_math::qgemm::{
    PackedQuantB, QGemm, QuantB, QuantKernel, QuantOperand, ZeroPointB, qgemm_batch,
};

use super::common::{
    bytes, def, first_byte, invalid, is_b_quant_param_supported, is_scalar_or_1_element_vector,
    quant_param_offsets,
};
use crate::math::linalg::matmul_helper::MatMulComputeHelper;

const BYTES: &[DataType] = &[DataType::U8, DataType::I8];

/// The weight `B` packed before the first run, with its shape and sign.
pub(crate) struct PackedB {
    pub(crate) packed: PackedQuantB,
    pub(crate) shape: TensorShape,
    pub(crate) signed: bool,
}

/// The original's `MatMulIntegerBase`: the kernel of the quantized product and the weight `B` it packed.
pub(crate) struct MatMulIntegerBase {
    pub(crate) kernel: QuantKernel,
    /// Whether `A` is `i8`, from the node's declared type.
    pub(crate) a_signed: bool,
    pub(crate) b_index: usize,
    pub(crate) packed_b: Option<PackedB>,
    /// Whether the operator reads `B` transposed (the original's `IsBTransposed`, QGemm's `transB`).
    pub(crate) b_transposed: bool,
}

impl MatMulIntegerBase {
    pub(crate) fn new(info: &KernelInfo<'_>, b_index: usize) -> MatMulIntegerBase {
        MatMulIntegerBase {
            kernel: crate::cpu::quant_kernel(info),
            a_signed: info.input_type(0) == Some(DataType::I8),
            b_index,
            packed_b: None,
            b_transposed: false,
        }
    }

    /// The original's `PrePack`: a weight `B` of two dimensions packed for the product, transposed first when the
    /// operator reads it transposed. The packed weight keeps the shape of the input.
    pub(crate) fn pre_pack(
        &mut self,
        input: usize,
        weight: &Tensor<'_>,
    ) -> Result<bool, KernelError> {
        if input != self.b_index || weight.shape().rank() != 2 {
            return Ok(false);
        }
        let (rows, cols) = (weight.shape().dims()[0], weight.shape().dims()[1]);
        let signed = weight.dtype() == DataType::I8;
        let data = bytes(weight)?;
        let (k, n, data) = if self.b_transposed {
            (cols, rows, Cow::Owned(transpose_bytes(&data, rows, cols)))
        } else {
            (rows, cols, data)
        };
        let b = QuantOperand { data: &data, ld: n, signed };
        let packed = PackedQuantB::new(self.kernel, self.a_signed, n, k, b)
            .map_err(|e| invalid(e.to_string()))?;
        self.packed_b = Some(PackedB { packed, shape: *weight.shape(), signed });
        Ok(true)
    }

    /// The bytes of the packed `B`.
    pub(crate) fn packed_bytes(&self) -> usize {
        self.packed_b.as_ref().map_or(0, |p| p.packed.size_in_bytes())
    }

    /// The buffers of the packed `B`, added to `out`.
    pub(crate) fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        out.extend(self.packed_b.iter().flat_map(|p| p.packed.buffers()));
    }

    /// The bytes of `B` once packed, the same with every kernel: the panels have one layout for all of them.
    pub(crate) fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        if input != self.b_index || weight.shape().rank() != 2 {
            return None;
        }
        let (rows, cols) = (weight.shape().dims()[0], weight.shape().dims()[1]);
        let (k, n) = if self.b_transposed { (cols, rows) } else { (rows, cols) };
        Some(PackedQuantB::bytes_for(n, k).unwrap_or(usize::MAX))
    }

    /// `B` of the run: the packed weight, or the input's bytes, with its shape and sign.
    pub(crate) fn b<'t>(
        &'t self,
        input: Option<&'t Tensor<'t>>,
    ) -> Result<(Option<Cow<'t, [u8]>>, &'t TensorShape, bool), KernelError> {
        match (&self.packed_b, input) {
            (Some(p), _) => Ok((None, &p.shape, p.signed)),
            (None, Some(b)) => Ok((Some(bytes(b)?), b.shape(), b.dtype() == DataType::I8)),
            (None, None) => Err(KernelError::MissingInput { index: self.b_index }),
        }
    }
}

/// The `rows × cols` matrix `data` transposed (the original's `TransPoseInputData`).
pub(crate) fn transpose_bytes(data: &[u8], rows: usize, cols: usize) -> Vec<u8> {
    let mut out = vec![0u8; data.len()];
    for r in 0..rows {
        for c in 0..cols {
            out[c * rows + r] = data[r * cols + c];
        }
    }
    out
}

/// One product of a batch: the offsets of its `A`, `B`, zero points of `B` and output.
pub(crate) struct Batch {
    pub(crate) a: usize,
    pub(crate) b: usize,
    pub(crate) b_zero_point: usize,
}

/// The original's `MlasGemmBatch` of the matrices `batch` of the output (`matmul_integer.cc:123`,
/// `quantize_linear_matmul.cc:172`): one quantized product per matrix, product `i` into the `i`-th `m × n` of `c`, the
/// batch split over the job's threads.
#[allow(clippy::too_many_arguments)]
pub(crate) fn gemm_batch(
    base: &MatMulIntegerBase,
    parallel: &dyn Parallel,
    (m, n, k): (usize, usize, usize),
    (a, a_signed, zero_point_a): (&[u8], bool, u8),
    (b_data, b_signed): (Option<&[u8]>, bool),
    (b_zero_points, per_column): (&[u8], bool),
    batch: &[Batch],
    c: &mut [i32],
) -> Result<(), KernelError> {
    let products = products(
        base,
        (m, n, k),
        (a, a_signed, zero_point_a),
        (b_data, b_signed),
        (b_zero_points, per_column),
        batch,
    )?;
    let outputs = c.chunks_mut((m * n).max(1)).take(batch.len()).collect();
    qgemm_batch(parallel, base.kernel, &products, outputs, n).map_err(|e| invalid(e.to_string()))
}

/// The quantized products of the matrices `batch`, for [`gemm_batch`] or a batch with an output processor.
pub(crate) fn products<'a>(
    base: &'a MatMulIntegerBase,
    (m, n, k): (usize, usize, usize),
    (a, a_signed, zero_point_a): (&'a [u8], bool, u8),
    (b_data, b_signed): (Option<&'a [u8]>, bool),
    (b_zero_points, per_column): (&'a [u8], bool),
    batch: &[Batch],
) -> Result<Vec<QGemm<'a>>, KernelError> {
    batch
        .iter()
        .map(|at| {
            let b = match (&base.packed_b, b_data) {
                (Some(p), _) => QuantB::Packed(&p.packed),
                (None, Some(data)) => {
                    QuantB::Plain(QuantOperand { data: &data[at.b..], ld: n, signed: b_signed })
                }
                (None, None) => return Err(KernelError::MissingInput { index: base.b_index }),
            };
            let zero_point_b = if per_column {
                ZeroPointB::Column(&b_zero_points[at.b_zero_point..])
            } else {
                ZeroPointB::Tensor(b_zero_points[0])
            };
            let a = QuantOperand { data: &a[at.a..], ld: k, signed: a_signed };
            Ok(QGemm { m, n, k, a, zero_point_a, b, zero_point_b })
        })
        .collect()
}

/// The kernel of MatMulInteger.
struct MatMulInteger {
    base: MatMulIntegerBase,
}

const IN_B: usize = 1;

impl OpKernel for MatMulInteger {
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        self.base.pre_pack(input, weight)
    }

    fn packed_bytes(&self) -> usize {
        self.base.packed_bytes()
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        self.base.packed_buffers(out);
    }

    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        self.base.pre_pack_bound(input, weight)
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let b_input = if self.base.packed_b.is_some() { None } else { ctx.input(IN_B) };
        let (b_data, b_shape, b_signed) = self.base.b(b_input)?;
        let mut a_offset = 0u8;
        if let Some(z) = ctx.input(2) {
            if !is_scalar_or_1_element_vector(z) {
                return Err(invalid(
                    "MatmulInteger : input1 zero point must be a scalar or 1D tensor of size 1",
                ));
            }
            a_offset = first_byte(z)?;
        }
        let b_zero_point = ctx.input(3);
        let (b_offsets, per_column): (Cow<'_, [u8]>, bool) = match b_zero_point {
            Some(z) => {
                if !is_b_quant_param_supported(z.shape(), b_shape) {
                    return Err(invalid("MatmulInteger : B zero point is not valid"));
                }
                (bytes(z)?, !is_scalar_or_1_element_vector(z))
            }
            None => (Cow::Owned(vec![0]), false),
        };
        let helper =
            MatMulComputeHelper::compute(a.shape(), b_shape, (false, false), (false, false))?;
        let zp_offsets = match b_zero_point {
            Some(z) => quant_param_offsets(z.shape(), b_shape, helper.right_offsets(), helper.k())?,
            None => vec![0; helper.right_offsets().len()],
        };
        let a_bytes = bytes(a)?;
        let a_signed = a.dtype() == DataType::I8;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, helper.output_shape()?)?.as_mut_slice::<i32>()?;
        if y.is_empty() {
            return Ok(());
        }
        let (m, n, k) = (helper.m(), helper.n(), helper.k());
        let batch: Vec<Batch> = (0..helper.output_offsets().len())
            .map(|i| Batch {
                a: helper.left_offsets()[i],
                b: helper.right_offsets()[i],
                b_zero_point: zp_offsets[i],
            })
            .collect();
        // The output's matrices follow one another, as the original's `Y + helper.OutputOffsets()[i]` of `M · N`.
        if helper.output_offsets().iter().enumerate().any(|(i, &out)| out != i * m * n) {
            return Err(invalid("MatmulInteger : the output's matrices are not contiguous"));
        }
        gemm_batch(
            &self.base,
            parallel,
            (m, n, k),
            (&a_bytes, a_signed, a_offset),
            (b_data.as_deref(), b_signed),
            (&b_offsets, per_column),
            &batch,
            y,
        )
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (None, Some(self.base.kernel.name()))
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(MatMulInteger { base: MatMulIntegerBase::new(info, IN_B) }))
}

/// Registers the kernels of MatMulInteger: `A` of `u8` or `i8`, `B` of either.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for a in [DataType::U8, DataType::I8] {
        let constraints: [(&'static str, &[DataType]); 3] =
            [("T1", std::slice::from_ref(&a)), ("T2", BYTES), ("T3", &[DataType::I32])];
        registry.register(def("MatMulInteger", (10, None), &constraints), create)?;
    }
    Ok(())
}
