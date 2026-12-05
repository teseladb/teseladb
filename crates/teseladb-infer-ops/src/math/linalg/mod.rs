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
use teseladb_infer_math::gemm::GemmError;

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
/// The fewest rows of a block of a product given to a thread of its own.
const MIN_ROWS_PER_TASK: usize = 16;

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

/// The rows of each block when `batches` matrices of `m × n` go to the job's threads: whole matrices when there are
/// enough of them, or else blocks of no fewer than [`MIN_ROWS_PER_TASK`] rows.
fn rows_per_task(parallel: &dyn Parallel, batches: usize, m: usize, n: usize) -> usize {
    let threads = parallel.degree_of_parallelism();
    if threads <= 1 || batches >= threads || n == 0 {
        return m.max(1);
    }
    let per_matrix = threads.div_ceil(batches.max(1));
    m.div_ceil(per_matrix).max(MIN_ROWS_PER_TASK).min(m).max(1)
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
mod tests;
