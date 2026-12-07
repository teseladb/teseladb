//! Linear algebra operators (026 FR-117): MatMul, Gemm, Einsum and Det, from the original's kernels on the CPU
//! (`core/providers/cpu/math`).
//!
//! - [`matmul`], the product of tensors as numpy's `matmul`, and [`matmul_helper`], its shapes.
//! - [`gemm`], `alpha · op(A) · op(B) + beta · C`.
//! - [`einsum`], the products and reductions of an Einstein summation, computed by
//!   [`einsum_typed_compute_processor`] with the operations of [`einsum_auxiliary_ops`].
//! - [`det`], the determinant of square matrices.

use teseladb_infer::exec::{KernelDef, KernelError, KernelRegistry, KernelRegistryError, Parallel};
use teseladb_infer::tensor::DataType;
use teseladb_infer_math::gemm::{Gemm, GemmError, gemm_batch};
use teseladb_infer_math::platform::FloatKernel;

pub mod det;
pub mod einsum;
mod einsum_auxiliary_ops;
mod einsum_typed_compute_processor;
pub mod gemm;
pub mod matmul;
pub mod matmul_helper;

/// The type constraint of the operands of every operator of the family.
const T: &str = "T";
/// A range of opsets, the last one included; `None` for a range still open.
type Range = (i64, Option<i64>);

/// The definition of a kernel of `op` for `range` with `constraints`.
fn def_with(
    op: &'static str,
    range: Range,
    constraints: &[(&'static str, &[DataType])],
) -> KernelDef {
    let builder = KernelDef::builder(op);
    let mut builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    for &(name, types) in constraints {
        builder = builder.type_constraint(name, types);
    }
    builder.build()
}

/// A product of `teseladb-infer-math` refused: the shapes the kernel computed do not hold its operands.
fn gemm_error(e: GemmError) -> KernelError {
    KernelError::Invalid(e.to_string())
}

/// The products of `products` one after the other, product `i` into the `i`-th matrix of `m × n` of `y`, each split
/// over the job's threads by the math library as the original's `MlasGemm` splits it: the original's loops of
/// `math::MatMul` and `GemmEx`, one call per matrix.
fn gemm_each<F>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    products: &[Gemm<'_, F>],
    y: &mut [F],
    (m, n): (usize, usize),
) -> Result<(), KernelError>
where
    F: teseladb_infer_math::gemm::Element + Send + Sync,
{
    for (product, c) in products.iter().zip(y.chunks_mut(m * n)) {
        gemm_batch(parallel, kernel, std::slice::from_ref(product), vec![c], n)
            .map_err(gemm_error)?;
    }
    Ok(())
}

/// Registers the kernels of the linear algebra operators.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    matmul::register(registry)?;
    gemm::register(registry)?;
    einsum::register(registry)?;
    det::register(registry)?;
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod det_paths_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod einsum_auxiliary_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod einsum_pairs_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod einsum_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod gemm_edges_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod gemm_paths_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod matmul_helper_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod matmul_packed_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod split_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
