// Origin: 9d9430b5aff66cfd785a0d0f02c9b092dea95a5f74a446ab168c5c67a74f24ab
// Origin: 33e7429923d400a992f24b9c12d8fc7aa66e4159e34ff8fae250655dac4e25c9
//! QLinearMatMul of the standard domain (026 T260, FR-117), from the original's `quantize_linear_matmul.cc` and
//! `.h`: the checks of the scales and zero points, the batched quantized product of [`super::matmul_integer`] (with
//! its packed weight `B`) split over the job's threads, and each share's 32-bit sums requantized by the share's own
//! task into its rows and columns of the output with the scale `a_scale · b_scale / y_scale`, for the tensor or per
//! column, and the output's zero point (the original's `MLAS_QGEMM_REQUANT_OUTPUT_PROCESSOR`, that is
//! `MlasRequantizeOutput`, called inside `MlasGemmBatch`).

use std::borrow::Cow;
use std::ops::Range;

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::inplace::StridedMut;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::{QGemm, QGemmError, qgemm_batch_with};
use teseladb_infer_math::quant::{QuantByte, Requant, RequantScale, Window, requantize_output};

use super::common::{
    bytes, def, first_byte, invalid, is_b_quant_param_supported, is_scalar_or_1_element_vector,
    quant_param_offsets,
};
use super::matmul_integer::{Batch, MatMulIntegerBase, products};
use crate::math::linalg::matmul_helper::MatMulComputeHelper;

const IN_A: usize = 0;
const IN_A_SCALE: usize = 1;
const IN_A_ZERO_POINT: usize = 2;
const IN_B: usize = 3;
const IN_B_SCALE: usize = 4;
const IN_B_ZERO_POINT: usize = 5;
const IN_Y_SCALE: usize = 6;
const IN_Y_ZERO_POINT: usize = 7;

/// The kernel of QLinearMatMul.
struct QLinearMatMul {
    base: MatMulIntegerBase,
    float_kernel: FloatKernel,
}

fn enforce(condition: bool, message: &str) -> Result<(), KernelError> {
    if condition { Ok(()) } else { Err(invalid(message)) }
}

/// What the requantization of each share reads: the scales, the offset of each product's scales and the output's zero
/// point.
type RequantParams<'a> = (&'a [f32], &'a [usize], i32);

impl QLinearMatMul {
    /// The batched product with the original's `MLAS_QGEMM_REQUANT_OUTPUT_PROCESSOR` (`quantize_linear_matmul.cc:162`):
    /// each share requantizes its own sums into its rows and columns of the output, on its own thread.
    fn run<T: QuantByte + Element + Send>(
        &self,
        parallel: &dyn Parallel,
        (products, sums, n): (&[QGemm<'_>], &mut [i32], usize),
        y: &mut Tensor<'_>,
        (scales, scale_offsets, zero_point): RequantParams<'_>,
    ) -> Result<(), KernelError> {
        let len = sums.len() / products.len().max(1);
        let outputs = sums.chunks_mut(len.max(1)).take(products.len()).collect();
        let processed =
            y.as_mut_slice::<T>()?.chunks_mut(len.max(1)).take(products.len()).collect();
        let kernel = self.float_kernel;
        let process = |index: usize,
                       columns: Range<usize>,
                       sums: &mut StridedMut<'_, i32>,
                       out: &mut StridedMut<'_, T>| {
            let scale = if scales.len() > 1 {
                RequantScale::PerColumn(&scales[scale_offsets[index] + columns.start..])
            } else {
                RequantScale::PerTensor(scales[0])
            };
            let requant = Requant { bias: None, scale, zero_point };
            let window = Window { start_m: 0, start_n: 0, count_m: 1, count_n: columns.len() };
            for row in 0..sums.rows() {
                let ld = columns.len();
                requantize_output(
                    kernel,
                    sums.row(row),
                    ld,
                    out.row_mut(row),
                    ld,
                    &requant,
                    window,
                )
                .map_err(|_| QGemmError::ShortC)?;
            }
            Ok(())
        };
        qgemm_batch_with(
            parallel,
            self.base.kernel,
            (products, outputs, n),
            (processed, n),
            &process,
        )
        .map_err(|e| invalid(e.to_string()))
    }
}

impl OpKernel for QLinearMatMul {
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
        let a = ctx.required_input(IN_A)?;
        let b_input = if self.base.packed_b.is_some() { None } else { ctx.input(IN_B) };
        let (b_data, b_shape, b_signed) = self.base.b(b_input)?;
        let a_offset = ctx.required_input(IN_A_ZERO_POINT)?;
        let b_offset = ctx.required_input(IN_B_ZERO_POINT)?;
        let y_offset = ctx.required_input(IN_Y_ZERO_POINT)?;
        enforce(
            is_scalar_or_1_element_vector(a_offset),
            "QLinearMatmul : input zero point must be a scalar or 1D tensor of size 1",
        )?;
        enforce(
            is_b_quant_param_supported(b_offset.shape(), b_shape),
            "QLinearMatmul : weight zero point must be a scalar, 1D tensor of size 1, or last to second dimension \
             is 1",
        )?;
        enforce(
            is_scalar_or_1_element_vector(y_offset),
            "QLinearMatmul : result zero point must be a scalar or 1D tensor of size 1",
        )?;
        let a_scale = ctx.required_input(IN_A_SCALE)?;
        let b_scale = ctx.required_input(IN_B_SCALE)?;
        let y_scale = ctx.required_input(IN_Y_SCALE)?;
        enforce(
            is_scalar_or_1_element_vector(a_scale),
            "QLinearMatmul : input scale must be a scalar or 1D tensor of size 1",
        )?;
        enforce(
            is_b_quant_param_supported(b_scale.shape(), b_shape),
            "QLinearMatmul : weight scale must be a scalar, 1D tensor of size 1, or last to second dimension is 1",
        )?;
        enforce(
            is_scalar_or_1_element_vector(y_scale),
            "QLinearMatmul : result scale must be a scalar or 1D tensor of size 1",
        )?;
        let helper =
            MatMulComputeHelper::compute(a.shape(), b_shape, (false, false), (false, false))?;
        let (right, k) = (helper.right_offsets(), helper.k());
        let zp_offsets = quant_param_offsets(b_offset.shape(), b_shape, right, k)?;
        let scale_offsets = quant_param_offsets(b_scale.shape(), b_shape, right, k)?;
        let a_scale = a_scale.as_slice::<f32>()?[0];
        let y_scale = y_scale.as_slice::<f32>()?[0];
        let output_scales: Vec<f32> =
            b_scale.as_slice::<f32>()?.iter().map(|&b| a_scale * b / y_scale).collect();
        let output_offset = match y_offset.dtype() {
            DataType::I8 => i32::from(y_offset.as_slice::<i8>()?[0]),
            _ => i32::from(y_offset.as_slice::<u8>()?[0]),
        };
        let a_bytes = bytes(a)?;
        let a_signed = a.dtype() == DataType::I8;
        let zero_point_a = first_byte(a_offset)?;
        let b_zero_points: Cow<'_, [u8]> = bytes(b_offset)?;
        let per_column = !is_scalar_or_1_element_vector(b_offset);
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, helper.output_shape()?)?;
        if y.is_empty() {
            return Ok(());
        }
        let (m, n) = (helper.m(), helper.n());
        // The output's matrices follow one another, as the original's `Y + helper.OutputOffsets()[i]` of `M · N`.
        if helper.output_offsets().iter().enumerate().any(|(i, &out)| out != i * m * n) {
            return Err(invalid("QLinearMatmul : the output's matrices are not contiguous"));
        }
        let mut sums = vec![0i32; m * n * helper.output_offsets().len()];
        let batch: Vec<Batch> = (0..helper.output_offsets().len())
            .map(|i| Batch {
                a: helper.left_offsets()[i],
                b: right[i],
                b_zero_point: zp_offsets[i],
            })
            .collect();
        let products = products(
            &self.base,
            (m, n, k),
            (&a_bytes, a_signed, zero_point_a),
            (b_data.as_deref(), b_signed),
            (&b_zero_points, per_column),
            &batch,
        )?;
        let params = (&output_scales[..], &scale_offsets[..], output_offset);
        let product = (&products[..], &mut sums[..], n);
        match y.dtype() {
            DataType::I8 => self.run::<i8>(parallel, product, y, params),
            _ => self.run::<u8>(parallel, product, y, params),
        }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.float_kernel.name()), Some(self.base.kernel.name()))
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QLinearMatMul {
        base: MatMulIntegerBase::new(info, IN_B),
        float_kernel: crate::cpu::float_kernel(info),
    }))
}

/// Registers the kernels of QLinearMatMul: `u8` with a weight of `u8` or `i8`, and `i8` with a weight of `i8`.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    const U8: &[DataType] = &[DataType::U8];
    const I8: &[DataType] = &[DataType::I8];
    const BOTH: &[DataType] = &[DataType::U8, DataType::I8];
    const FLOAT: &[DataType] = &[DataType::F32];
    for (act, weight) in [(U8, BOTH), (I8, I8)] {
        registry.register(
            def("QLinearMatMul", (10, Some(20)), &[("T1", act), ("T2", weight), ("T3", act)]),
            create,
        )?;
        registry.register(
            def(
                "QLinearMatMul",
                (21, None),
                &[("TS", FLOAT), ("T1", act), ("T2", weight), ("T3", act)],
            ),
            create,
        )?;
    }
    Ok(())
}
