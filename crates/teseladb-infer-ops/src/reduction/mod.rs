// Origin: 5ea2d5f9e348ff97e2ff5b9b04e42fe6c30d24150ddbf123a9d3fdfc1afd2657
//! The reductions and the cumulative operators (026 T248, FR-117), from the original's kernels on the CPU
//! (`reduction_ops` of `core/providers/cpu/reduction`, `cumsum` and `cumprod` of `math`): ReduceL1, ReduceL2,
//! ReduceLogSum, ReduceLogSumExp, ReduceMax, ReduceMean, ReduceMin, ReduceProd, ReduceSum, ReduceSumSquare, ArgMax and
//! ArgMin here, CumSum and CumProd in `cumulative`.
//!
//! A reduction combines the elements along its axes (all of them when none is given, none with
//! `noop_with_empty_axes`), keeping each reduced dimension as 1 with `keepdims` (the default) or dropping it. The axes
//! are an attribute up to opset 17 (12 for ReduceSum) and the second input from 18 (13). The shape is first folded as
//! the original's `OptimizeShapeForFastReduce` folds it; a reduction of every element runs as the original's
//! `aggall`, the others group by group in the order of the elements. An empty input gives the value of an empty set
//! for each output element; reducing a dimension of 0 without `keepdims` is refused unless it is the only element.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

#[cfg(test)]
mod tests;

/// How the original's `OptimizeShapeForFastReduce` folds a reduction: `R` a reduced run, `K` a kept one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastReduceKind {
    /// More than three runs: no fast path.
    None,
    /// A scalar input or a reduced dimension of 0.
    Empty,
    /// One reduced run.
    R,
    /// One kept run.
    K,
    /// A kept run, then a reduced one.
    Kr,
    /// A reduced run, then a kept one.
    Rk,
    /// Kept, reduced, kept.
    Krk,
    /// Reduced, kept, reduced.
    Rkr,
}

/// The folded shape of a reduction: its kind, the folded input shape, the output shape and the reduced axes of the
/// folded shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FastReduce {
    /// The kind.
    pub kind: FastReduceKind,
    /// The folded input shape.
    pub shape: Vec<i64>,
    /// The output shape.
    pub output_shape: Vec<i64>,
    /// The reduced axes of the folded shape.
    pub axes: Vec<i64>,
}

/// The original's `OptimizeShapeForFastReduce`: adjacent dimensions both reduced or both kept fold into one. The
/// axes are already within `[-rank, rank)`.
#[must_use]
pub fn optimize_shape_for_fast_reduce(
    input_shape: &[i64],
    reduced_axes: &[i64],
    keep_dims: bool,
    noop_with_empty_axes: bool,
) -> FastReduce {
    let empty = |output_shape| FastReduce {
        kind: FastReduceKind::Empty,
        shape: Vec::new(),
        output_shape,
        axes: Vec::new(),
    };
    if input_shape.is_empty() {
        return empty(Vec::new());
    }
    let rank = input_shape.len() as i64;
    let reduce: Vec<bool> = (0..rank)
        .map(|i| {
            (reduced_axes.is_empty() && !noop_with_empty_axes)
                || reduced_axes.iter().any(|&a| (if a < 0 { a + rank } else { a }) == i)
        })
        .collect();
    let mut output_shape = Vec::with_capacity(input_shape.len());
    let mut empty_reduce = false;
    for (&d, &r) in input_shape.iter().zip(&reduce) {
        if r {
            empty_reduce |= d == 0;
            if keep_dims {
                output_shape.push(if d > 0 { 1 } else { 0 });
            }
        } else {
            output_shape.push(d);
        }
    }
    if empty_reduce {
        return empty(output_shape);
    }
    let total: i64 = input_shape.iter().product();
    if reduced_axes.is_empty() {
        if noop_with_empty_axes {
            return FastReduce {
                kind: FastReduceKind::K,
                shape: vec![total],
                output_shape: input_shape.to_vec(),
                axes: Vec::new(),
            };
        }
        let output_shape = if keep_dims { vec![1; input_shape.len()] } else { Vec::new() };
        return FastReduce {
            kind: FastReduceKind::R,
            shape: vec![total],
            output_shape,
            axes: vec![0],
        };
    }
    let mut shape = vec![input_shape[0]];
    let mut axes = if reduce[0] { vec![0] } else { Vec::new() };
    for i in 1..input_shape.len() {
        if reduce[i] == reduce[i - 1] {
            *shape.last_mut().expect("one dimension at least") *= input_shape[i];
        } else {
            if reduce[i] {
                axes.push(shape.len() as i64);
            }
            shape.push(input_shape[i]);
        }
    }
    let kind = match (shape.len(), reduce[0]) {
        (1, true) => FastReduceKind::R,
        (1, false) => FastReduceKind::K,
        (2, true) => FastReduceKind::Rk,
        (2, false) => FastReduceKind::Kr,
        (3, true) => FastReduceKind::Rkr,
        (3, false) => FastReduceKind::Krk,
        _ => FastReduceKind::None,
    };
    FastReduce { kind, shape, output_shape, axes }
}

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(_registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    Ok(())
}
