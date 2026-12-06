// Origin: a0cfd76d12fa2d20912076a9eaae198707eb9197b1947f01a67b2ccdd5a8fbc1
// Origin: 7705aba731643a4877b7fb6effcd9cca8bd3d1dde0fb794e5956eaee3a2b1711
// Origin: bde833c246ffe35c4ecbe9ea4a7107776ecd21d2272eb7c6d67f98236bfd1fb8
// Origin: d366f4c2e3b1ff12b5b09f9159b7750234328577d2ce610ee1f26eb5a48947ae
//! Gemm (026 T250, FR-117), from the original's kernel on the CPU (`gemm.cc`, `gemm.h`, `gemm_base.h` and
//! `gemm_helper.h` of `core/providers/cpu/math`).
//!
//! `Y = alpha · op(A) · op(B) + beta · C`, with `op` the transposition of `transA` and `transB` and C broadcast to
//! `M × N` ([`GemmHelper`]). As the original, C is first copied into Y and the product then runs with `beta` on Y;
//! with no C, or `beta` 0, the product overwrites Y. With `K` 0 Y keeps C as it is broadcast, without `beta`, or zeros.
//! An `f32` B that is a weight of the graph is packed once before the first run, as the original's `PrePack`. The
//! original's thread pool splits the product; here blocks of rows of Y go to the job's threads (D-237, T280).

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor, TensorShape};
use teseladb_infer_math::gemm::{Gemm as Product, PackedB, PackedGemm, Transpose};
use teseladb_infer_math::platform::FloatKernel;

use super::matmul::for_each_block;
use super::{Range, T, def_with, gemm_error};
use crate::activation::Activation;
use crate::cpu::float_kernel;
use crate::math::unary::elements;

const RANGES: &[Range] = &[(7, Some(8)), (9, Some(10)), (11, Some(12)), (13, None)];
const TYPES: &[DataType] = &[DataType::F32, DataType::F64];

/// The original's `GemmHelper`: `M`, `N` and `K` of the product, and whether C broadcasts to `M × N`.
pub(crate) struct GemmHelper {
    pub(crate) m: usize,
    pub(crate) n: usize,
    pub(crate) k: usize,
}

impl GemmHelper {
    /// # Errors
    ///
    /// [`KernelError::Invalid`] with the original's reason for operands that do not multiply or a C that does not
    /// broadcast.
    pub(crate) fn new(
        left: &TensorShape,
        trans_left: bool,
        right: &TensorShape,
        trans_right: bool,
        bias: &TensorShape,
    ) -> Result<GemmHelper, KernelError> {
        let (l, r) = (left.dims(), right.dims());
        if !(l.len() == 1 || l.len() == 2) || r.len() != 2 {
            return Err(KernelError::Invalid(format!(
                "Gemm: A of shape {left} and B of shape {right} are not matrices"
            )));
        }
        let (m, k) = match (trans_left, l.len()) {
            (true, 2) => (l[1], l[0]),
            (true, _) => (l[0], 1),
            (false, 2) => (l[0], l[1]),
            (false, _) => (1, l[0]),
        };
        let (n, k_dim) = if trans_right { (r[0], 1) } else { (r[1], 0) };
        if r[k_dim] != k {
            return Err(KernelError::Invalid(format!(
                "GEMM: Dimension mismatch, W: {right} K: {k} N:{n}"
            )));
        }
        if !is_valid_broadcast(bias, m, n) {
            return Err(KernelError::Invalid("Gemm: Invalid bias shape for broadcast".into()));
        }
        Ok(GemmHelper { m, n, k })
    }
}

fn is_valid_broadcast(bias: &TensorShape, m: usize, n: usize) -> bool {
    let d = bias.dims();
    if d.len() > 2 {
        return false;
    }
    if d.iter().product::<usize>() == 1 {
        return true;
    }
    (d.len() == 1 && d[0] == n)
        || (d.len() == 2 && d[0] == m && (d[1] == 1 || d[1] == n))
        || (d.len() == 2 && d[0] == 1 && d[1] == n)
}

/// The original's `GemmBroadcastBias`: C into Y of `m × n` when `beta` is not 0.
pub(crate) fn broadcast_bias<V: Copy + PartialEq + Default>(
    (m, n): (usize, usize),
    beta: V,
    c: Option<(&[V], &TensorShape)>,
    y: &mut [V],
) {
    let Some((c, shape)) = c else { return };
    if beta == V::default() {
        return;
    }
    let d = shape.dims();
    if c.len() == 1 {
        y[..m * n].fill(c[0]);
    } else if d.len() == 1 || d[0] == 1 {
        y[..m * n].chunks_mut(n).for_each(|row| row.copy_from_slice(&c[..n]));
    } else if d[1] == 1 {
        y[..m * n].chunks_mut(n).zip(c).for_each(|(row, &v)| row.fill(v));
    } else {
        y[..m * n].copy_from_slice(&c[..m * n]);
    }
}

/// The kernel of Gemm, and of FusedGemm with its activation.
pub(crate) struct Gemm {
    trans_a: bool,
    trans_b: bool,
    alpha: f32,
    beta: f32,
    packed: Option<(PackedB, TensorShape)>,
    kernel: FloatKernel,
    /// The original's `activation_`, applied to Y after the product: none for Gemm.
    activation: Option<Activation>,
}

/// The element types of Gemm with the activation of each.
trait Activated: Sized {
    fn activate(activation: Activation, kernel: FloatKernel, y: &mut [Self]);
}

impl Activated for f32 {
    fn activate(activation: Activation, kernel: FloatKernel, y: &mut [f32]) {
        activation.apply_in_place(kernel, y);
    }
}

impl Activated for f64 {
    fn activate(activation: Activation, _kernel: FloatKernel, y: &mut [f64]) {
        activation.apply_in_place_f64(y);
    }
}

fn transpose(t: bool) -> Transpose {
    if t { Transpose::Yes } else { Transpose::No }
}

/// What a run of Gemm computes once its operands are read: the shape of the product and whether the product itself
/// runs (`K` above 0, after C was broadcast into Y).
struct Prepared {
    m: usize,
    n: usize,
    k: usize,
}

impl Gemm {
    /// The original's prologue of `Compute` and of `ComputeGemm`: the shapes, Y, C broadcast into Y, and Y left as
    /// it must be when nothing is to multiply (no [`Prepared`]).
    fn prepare<'y, F: Element + PartialEq + Default>(
        &self,
        ctx: &'y mut KernelContext<'_>,
        b_shape: &TensorShape,
        beta: F,
    ) -> Result<(Option<Prepared>, &'y mut [F]), KernelError> {
        let a = ctx.required_input(0)?;
        let c = ctx.input(2);
        let scalar = TensorShape::scalar();
        let c_shape = c.map_or(&scalar, |c| c.shape());
        let helper = GemmHelper::new(a.shape(), self.trans_a, b_shape, self.trans_b, c_shape)?;
        let (m, n, k) = (helper.m, helper.n, helper.k);
        let shape = TensorShape::new(&[m, n]).map_err(|e| KernelError::Tensor(e.into()))?;
        let y = ctx.required_output(0, shape)?.as_mut_slice::<F>()?;
        if m == 0 || n == 0 {
            return Ok((None, y));
        }
        let c_data = match c {
            Some(c) => Some((c.as_slice::<F>()?, c.shape())),
            None => None,
        };
        broadcast_bias((m, n), beta, c_data, y);
        if k == 0 {
            if beta == F::default() || c.is_none() {
                y.fill(F::default());
            }
            return Ok((None, y));
        }
        Ok((Some(Prepared { m, n, k }), y))
    }

    /// The original's `ComputeActivation` on Y.
    fn activate<F: Activated>(&self, y: &mut [F]) {
        if let Some(activation) = self.activation {
            F::activate(activation, self.kernel, y);
        }
    }

    fn run<F>(&self, ctx: &mut KernelContext<'_>, alpha: F, beta: F) -> Result<(), KernelError>
    where
        F: teseladb_infer_math::gemm::Element + Element + Activated + Send + Sync,
    {
        let a = ctx.required_input(0)?;
        let b = ctx.required_input(1)?;
        let beta = if ctx.input(2).is_some() { beta } else { F::default() };
        let parallel = ctx.parallel();
        let (p, y) = self.prepare::<F>(ctx, b.shape(), beta)?;
        let Some(p) = p else {
            self.activate(y);
            return Ok(());
        };
        let (a, b) = (a.as_slice::<F>()?, b.as_slice::<F>()?);
        let lda = if self.trans_a { p.m } else { p.k };
        let ldb = if self.trans_b { p.k } else { p.n };
        for_each_block(parallel, y, (1, p.m, p.n), &|block, out| {
            let gemm = Product {
                trans_a: transpose(self.trans_a),
                trans_b: transpose(self.trans_b),
                m: block.rows,
                n: p.n,
                k: p.k,
                alpha,
                a: &a[if self.trans_a { block.row } else { block.row * lda }..],
                lda,
                b,
                ldb,
                beta,
            };
            gemm.run(self.kernel, out, p.n).map_err(gemm_error)
        })?;
        self.activate(y);
        Ok(())
    }

    /// The original's `Gemm<float>::Compute` with B packed: `MlasGemm` on the packed panels.
    fn run_packed(
        &self,
        ctx: &mut KernelContext<'_>,
        packed: &(PackedB, TensorShape),
    ) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let beta = if ctx.input(2).is_some() { self.beta } else { 0.0 };
        let parallel = ctx.parallel();
        let (p, y) = self.prepare::<f32>(ctx, &packed.1, self.beta)?;
        let Some(p) = p else {
            self.activate(y);
            return Ok(());
        };
        let a = a.as_slice::<f32>()?;
        let lda = if self.trans_a { p.m } else { p.k };
        for_each_block(parallel, y, (1, p.m, p.n), &|block, out| {
            let gemm = PackedGemm {
                trans_a: transpose(self.trans_a),
                m: block.rows,
                alpha: self.alpha,
                a: &a[if self.trans_a { block.row } else { block.row * lda }..],
                lda,
                b: &packed.0,
                beta,
            };
            gemm.run(self.kernel, out, p.n).map_err(gemm_error)
        })?;
        self.activate(y);
        Ok(())
    }
}

impl OpKernel for Gemm {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        match (ctx.required_input(0)?.dtype(), &self.packed) {
            (DataType::F32, Some(packed)) => self.run_packed(ctx, packed),
            (DataType::F32, None) => self.run::<f32>(ctx, self.alpha, self.beta),
            (DataType::F64, _) => self.run::<f64>(ctx, f64::from(self.alpha), f64::from(self.beta)),
            (other, _) => Err(KernelError::Invalid(format!("Gemm: type {other} is not supported"))),
        }
    }

    /// The original's `Gemm<float>::PrePack` with `GemmPackBFp32`: only B, a float of two dimensions.
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != 1 || weight.dtype() != DataType::F32 || weight.shape().rank() != 2 {
            return Ok(false);
        }
        let dims = weight.shape().dims();
        let (k, n) = if self.trans_b { (dims[1], dims[0]) } else { (dims[0], dims[1]) };
        // A weight of the file is borrowed: its elements are read, not viewed.
        let values = elements::<f32>(weight)?;
        let b = PackedB::new(transpose(self.trans_b), n, k, values, dims[1]).map_err(gemm_error)?;
        self.packed = Some((b, *weight.shape()));
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.packed.as_ref().map_or(0, |(b, _)| b.size_in_bytes())
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        out.extend(self.packed.as_ref().map(|(b, _)| b.bytes()));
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

/// Builds the kernel from the node's attributes and their defaults in the schema, as the original's `GemmBase`.
///
/// # Errors
///
/// [`KernelError`] for an attribute of another type.
pub(crate) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with_activation(info, None)
}

/// The kernel of Gemm with `activation` applied to Y after the product, as the original's `Gemm` with its
/// `activation_` set by `FusedGemm`.
///
/// # Errors
///
/// [`KernelError`] for an attribute of another type.
pub(crate) fn create_with_activation(
    info: &KernelInfo<'_>,
    activation: Option<Activation>,
) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Gemm {
        trans_a: info.attr_int_or("transA", 0)? != 0,
        trans_b: info.attr_int_or("transB", 0)? != 0,
        alpha: info.attr_float_or("alpha", 1.0)?,
        beta: info.attr_float_or("beta", 1.0)?,
        packed: None,
        kernel: float_kernel(info),
        activation,
    }))
}

/// Registers the kernels of Gemm.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def_with("Gemm", range, &[(T, TYPES)]), create)?;
    }
    Ok(())
}
