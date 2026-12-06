// Origin: ae7e12fabee4dc14bf33eab3a74e197e6842bd158f1bc13f48ab38ab39055cc5
// Origin: 12d9b2437cd3e0f9837fa92d2f452443c4220bb831a51e9deaa07d4cea3774a4
// Origin: 7c8d4f5a4282cc41e114bea0c2875b220867f865f8c4e152ba0093dbaedb3c55
//! MatMul (026 T250, FR-117), from the original's kernel on the CPU (`matmul.cc`, `matmul.h` and
//! `gemm_matmul_common.h` of `core/providers/cpu/math`).
//!
//! The product of two tensors as numpy's `matmul`: each matrix of the output is the product of a matrix of each
//! operand, their batch dimensions broadcast ([`MatMulComputeHelper`]). Floats go to the matrix product of
//! `teseladb-infer-math` (the original's `MlasGemmBatch` for `f32` and `GemmEx` for `f64`); an `f32` B that is a
//! weight of the graph and has two dimensions is packed once before the first run, as the original's `PrePack`. The
//! integers (`int32` with `uint32`, `int64` with `uint64`, the types one kernel of the original takes) multiply as
//! Eigen does, wrapping. A product with `K` 0 gives zeros.
//!
//! The attributes `transA`, `transB`, `alpha`, `transBatchA` and `transBatchB` are those the original's kernel reads
//! for its fused form in another domain; the standard operator has none of them, so they take their defaults.
//! The original's thread pool splits each batch of products; here the matrices of the output, in blocks of rows, go
//! to the job's threads (D-237, T280).

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor, TensorShape};
use teseladb_infer_math::gemm::{Gemm, PackedB, PackedGemm, Transpose};
use teseladb_infer_math::platform::FloatKernel;

use super::matmul_helper::MatMulComputeHelper;
use super::{Range, T, def_with, gemm_error, rows_per_task};
use crate::cpu::float_kernel;
use crate::math::unary::elements;

const RANGES_1: &[Range] = &[(1, Some(8))];
const RANGES_9: &[Range] = &[(9, Some(12)), (13, None)];
const FLOAT_TYPES: &[DataType] = &[DataType::F32, DataType::F64];
const ALL_TYPES: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I32, DataType::U32, DataType::I64, DataType::U64];

/// A weight B packed before the first run, with its shape.
struct Packed {
    b: PackedB,
    shape: TensorShape,
}

/// The kernel of MatMul.
pub(crate) struct MatMul {
    trans_a: bool,
    trans_b: bool,
    trans_batch_a: bool,
    trans_batch_b: bool,
    alpha: f32,
    packed: Option<Packed>,
    kernel: FloatKernel,
}

/// An integer element of the product, multiplied and added with wrapping as the original's Eigen product does.
pub(crate) trait Integer: Element + Copy + Default + Send + Sync {
    fn mul_add(self, a: Self, b: Self) -> Self;
}

macro_rules! integer {
    ($($t:ty),*) => {$(
        impl Integer for $t {
            fn mul_add(self, a: $t, b: $t) -> $t {
                self.wrapping_add(a.wrapping_mul(b))
            }
        }
    )*};
}
integer!(i32, u32, i64, u64);

/// `C = A · B` of `m × k` by `k × n`, row-major, as the original's `math::MatMul<T>` over Eigen.
pub(crate) fn integer_mat_mul<V: Integer>(
    a: &[V],
    b: &[V],
    c: &mut [V],
    (m, n, k): (usize, usize, usize),
) {
    for i in 0..m {
        let row = &mut c[i * n..(i + 1) * n];
        for (j, out) in row.iter_mut().enumerate() {
            let mut acc = V::default();
            for kk in 0..k {
                acc = acc.mul_add(a[i * k + kk], b[kk * n + j]);
            }
            *out = acc;
        }
    }
}

/// One block of rows of one matrix of the output: its batch, its first row and its rows.
#[derive(Clone, Copy)]
pub(crate) struct Block {
    pub(crate) batch: usize,
    pub(crate) row: usize,
    pub(crate) rows: usize,
}

/// Runs `f` on every block of rows of the `batches` matrices of `m × n` of `y`, over the job's threads.
pub(crate) fn for_each_block<V: Send>(
    parallel: &dyn Parallel,
    y: &mut [V],
    (batches, m, n): (usize, usize, usize),
    f: &(dyn Fn(Block, &mut [V]) -> Result<(), KernelError> + Sync),
) -> Result<(), KernelError> {
    let rows = rows_per_task(parallel, batches, m, n);
    let mut blocks = Vec::new();
    for (batch, matrix) in y.chunks_mut(m * n).take(batches).enumerate() {
        for (i, chunk) in matrix.chunks_mut(rows * n).enumerate() {
            blocks.push((Block { batch, row: i * rows, rows: chunk.len() / n }, chunk));
        }
    }
    if blocks.len() <= 1 || parallel.degree_of_parallelism() <= 1 {
        return blocks.into_iter().try_for_each(|(block, chunk)| f(block, chunk));
    }
    let mut results = vec![Ok(()); blocks.len()];
    let mut tasks: Vec<_> = blocks
        .into_iter()
        .zip(results.iter_mut())
        .map(|((block, chunk), result)| move || *result = f(block, chunk))
        .collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
    drop(tasks);
    results.into_iter().collect()
}

fn transpose(t: bool) -> Transpose {
    if t { Transpose::Yes } else { Transpose::No }
}

impl MatMul {
    fn helper(
        &self,
        a: &TensorShape,
        b: &TensorShape,
    ) -> Result<(MatMulComputeHelper, bool, bool), KernelError> {
        // As the original, the transpositions are ignored for vectors.
        let trans_a = self.trans_a && a.rank() != 1;
        let trans_b = self.trans_b && b.rank() != 1;
        let helper = MatMulComputeHelper::compute(
            a,
            b,
            (trans_a, trans_b),
            (self.trans_batch_a, self.trans_batch_b),
        )?;
        Ok((helper, trans_a, trans_b))
    }

    fn compute_float<F>(&self, ctx: &mut KernelContext<'_>, alpha: F) -> Result<(), KernelError>
    where
        F: teseladb_infer_math::gemm::Element + Element + Send + Sync,
    {
        let a = ctx.required_input(0)?;
        let b = ctx.required_input(1)?;
        let (helper, trans_a, trans_b) = self.helper(a.shape(), b.shape())?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, helper.output_shape()?)?;
        if y.is_empty() || helper.k() == 0 {
            return Ok(());
        }
        let (a, b) = (a.as_slice::<F>()?, b.as_slice::<F>()?);
        let (m, n, k) = (helper.m(), helper.n(), helper.k());
        let (lda, ldb) = (helper.lda(trans_a), helper.ldb(trans_b));
        let batches = helper.output_offsets().len();
        let kernel = self.kernel;
        for_each_block(parallel, y.as_mut_slice::<F>()?, (batches, m, n), &|block, c| {
            let left = helper.left_offsets()[block.batch];
            let first = if trans_a { block.row } else { block.row * lda };
            let gemm = Gemm {
                trans_a: transpose(trans_a),
                trans_b: transpose(trans_b),
                m: block.rows,
                n,
                k,
                alpha,
                a: &a[left + first..],
                lda,
                b: &b[helper.right_offsets()[block.batch]..],
                ldb,
                beta: F::default(),
            };
            gemm.run(kernel, c, n).map_err(gemm_error)
        })
    }

    fn compute_packed(
        &self,
        ctx: &mut KernelContext<'_>,
        packed: &Packed,
    ) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let (helper, trans_a, _) = self.helper(a.shape(), &packed.shape)?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, helper.output_shape()?)?;
        if y.is_empty() || helper.k() == 0 {
            return Ok(());
        }
        let a = a.as_slice::<f32>()?;
        let (m, n) = (helper.m(), helper.n());
        let lda = helper.lda(trans_a);
        let batches = helper.output_offsets().len();
        let (kernel, alpha) = (self.kernel, self.alpha);
        for_each_block(parallel, y.as_mut_slice::<f32>()?, (batches, m, n), &|block, c| {
            let left = helper.left_offsets()[block.batch];
            let first = if trans_a { block.row } else { block.row * lda };
            let gemm = PackedGemm {
                trans_a: transpose(trans_a),
                m: block.rows,
                alpha,
                a: &a[left + first..],
                lda,
                b: &packed.b,
                beta: 0.0,
            };
            gemm.run(kernel, c, n).map_err(gemm_error)
        })
    }

    fn compute_integer<V: Integer>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let b = ctx.required_input(1)?;
        let helper =
            MatMulComputeHelper::compute(a.shape(), b.shape(), (false, false), (false, false))?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, helper.output_shape()?)?;
        if y.is_empty() || helper.k() == 0 {
            return Ok(());
        }
        let (a, b) = (a.as_slice::<V>()?, b.as_slice::<V>()?);
        let (m, n, k) = (helper.m(), helper.n(), helper.k());
        let batches = helper.output_offsets().len();
        for_each_block(parallel, y.as_mut_slice::<V>()?, (batches, m, n), &|block, c| {
            let left = helper.left_offsets()[block.batch] + block.row * k;
            let right = helper.right_offsets()[block.batch];
            integer_mat_mul(&a[left..], &b[right..], c, (block.rows, n, k));
            Ok(())
        })
    }
}

impl OpKernel for MatMul {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match ctx.required_input(0)?.dtype() {
            DataType::F32 => match &self.packed {
                Some(packed) => self.compute_packed(ctx, packed),
                None => self.compute_float::<f32>(ctx, self.alpha),
            },
            DataType::F64 => self.compute_float::<f64>(ctx, f64::from(self.alpha)),
            DataType::I32 => self.compute_integer::<i32>(ctx),
            DataType::U32 => self.compute_integer::<u32>(ctx),
            DataType::I64 => self.compute_integer::<i64>(ctx),
            DataType::U64 => self.compute_integer::<u64>(ctx),
            other => Err(KernelError::Invalid(format!("MatMul: type {other} is not supported"))),
        }
    }

    /// The original's `MatMul<float>::PrePack` with `GemmPackBFp32`: only B, a float of two dimensions.
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != 1 || weight.dtype() != DataType::F32 || weight.shape().rank() != 2 {
            return Ok(false);
        }
        let dims = weight.shape().dims();
        let (k, n) = if self.trans_b { (dims[1], dims[0]) } else { (dims[0], dims[1]) };
        // A weight of the file is borrowed: its elements are read, not viewed.
        let values = elements::<f32>(weight)?;
        let b = PackedB::new(transpose(self.trans_b), n, k, values, dims[1]).map_err(gemm_error)?;
        self.packed = Some(Packed { b, shape: *weight.shape() });
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.packed.as_ref().map_or(0, |p| p.b.size_in_bytes())
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        out.extend(self.packed.as_ref().map(|p| p.b.bytes()));
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }

    /// The panels of B have one layout with every kernel.
    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        if input != 1 || weight.dtype() != DataType::F32 || weight.shape().rank() != 2 {
            return None;
        }
        let dims = weight.shape().dims();
        let (k, n) = if self.trans_b { (dims[1], dims[0]) } else { (dims[0], dims[1]) };
        Some(PackedB::bytes_for(n, k).unwrap_or(usize::MAX))
    }
}

/// Builds the kernel from the node's attributes, as the original's constructor.
///
/// # Errors
///
/// [`KernelError`] for an attribute of another type or an `alpha` that is not finite.
pub(crate) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let alpha = info.attr_float_or("alpha", 1.0)?;
    if !alpha.is_finite() {
        return Err(KernelError::Invalid(format!(
            "FusedMatMul alpha attribute must be finite, got: {alpha}"
        )));
    }
    Ok(Box::new(MatMul {
        trans_a: info.attr_int_or("transA", 0)? != 0,
        trans_b: info.attr_int_or("transB", 0)? != 0,
        trans_batch_a: info.attr_int_or("transBatchA", 0)? != 0,
        trans_batch_b: info.attr_int_or("transBatchB", 0)? != 0,
        alpha,
        packed: None,
        kernel: float_kernel(info),
    }))
}

/// Registers the kernels of MatMul.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES_1 {
        registry.register(def_with("MatMul", range, &[(T, FLOAT_TYPES)]), create)?;
    }
    for &range in RANGES_9 {
        registry.register(def_with("MatMul", range, &[(T, ALL_TYPES)]), create)?;
    }
    Ok(())
}
