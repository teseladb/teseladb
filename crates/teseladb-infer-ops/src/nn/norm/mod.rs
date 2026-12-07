//! Normalization operators (026 FR-117): LayerNormalization, BatchNormalization, InstanceNormalization,
//! MeanVarianceNormalization, LpNormalization and RMSNormalization, from the original's kernels on the CPU
//! (`core/providers/cpu/nn` and `core/providers/cpu/tensor`).
//!
//! - [`layer_norm`], LayerNormalization and RMSNormalization.
//! - [`batch_norm`], BatchNormalization for inference.
//! - [`instance_norm`], InstanceNormalization.
//! - [`lp_norm`], LpNormalization.
//! - [`mean_variance_normalization`], MeanVarianceNormalization.

use std::ops::{Add, Div, Mul, Sub};

use teseladb_infer::exec::parallel::{degree_of_parallelism, partition_work};
use teseladb_infer::exec::{KernelDef, KernelError, KernelRegistry, KernelRegistryError, Parallel};
use teseladb_infer::tensor::{DataType, Element};

pub mod batch_norm;
pub mod instance_norm;
pub mod layer_norm;
pub mod lp_norm;
pub mod mean_variance_normalization;

/// A range of opsets, the last one included; `None` for a range still open.
type Range = (i64, Option<i64>);

/// The floats of the family: `f32` and `f64`, with the arithmetic of their type.
trait Float:
    Element
    + Copy
    + Default
    + Send
    + Sync
    + PartialOrd
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + Div<Output = Self>
{
    fn from_f64(v: f64) -> Self;
    fn to_f64(self) -> f64;
    fn from_usize(v: usize) -> Self;
    fn sqrt(self) -> Self;
    fn abs(self) -> Self;
    /// `self * a + b` with one rounding, as the original's compiler contracts that expression on the nodes' CPU.
    fn mul_add(self, a: Self, b: Self) -> Self;
}

impl Float for f32 {
    fn mul_add(self, a: f32, b: f32) -> f32 {
        f32::mul_add(self, a, b)
    }
    fn from_f64(v: f64) -> f32 {
        v as f32
    }
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
    fn from_usize(v: usize) -> f32 {
        v as f32
    }
    fn sqrt(self) -> f32 {
        f32::sqrt(self)
    }
    fn abs(self) -> f32 {
        f32::abs(self)
    }
}

impl Float for f64 {
    fn mul_add(self, a: f64, b: f64) -> f64 {
        f64::mul_add(self, a, b)
    }
    fn from_f64(v: f64) -> f64 {
        v
    }
    fn to_f64(self) -> f64 {
        self
    }
    fn from_usize(v: usize) -> f64 {
        v as f64
    }
    fn sqrt(self) -> f64 {
        f64::sqrt(self)
    }
    fn abs(self) -> f64 {
        f64::abs(self)
    }
}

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

/// The original's `HandleNegativeAxis`.
fn handle_negative_axis(axis: i64, rank: usize) -> Result<usize, KernelError> {
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    if axis < -r || axis >= r.max(1) {
        return Err(KernelError::Invalid(format!(
            "axis {axis} is not in valid range [-{r},{}]",
            r - 1
        )));
    }
    usize::try_from(if axis < 0 { axis + r } else { axis })
        .map_err(|_| KernelError::Invalid(format!("axis {axis} is out of range")))
}

/// Runs `f` on each row of `width` elements of `y` with its index, keeping what it returns in `stats`, as the
/// original's LayerNormalization hands its rows to `TryBatchParallelFor` with 0 batches
/// (`nn/layer_norm_impl.cc:612-626`): one batch per thread of the job, at most one per row, each with the rows of
/// `PartitionWork`; a job of one thread, or a single row, runs every row on the calling thread.
fn for_each_row<V: Send, S: Send>(
    parallel: &dyn Parallel,
    y: &mut [V],
    width: usize,
    stats: &mut [S],
    f: &(dyn Fn(usize, &mut [V]) -> S + Sync),
) {
    if width == 0 {
        return;
    }
    let rows = stats.len();
    let batches = rows.min(degree_of_parallelism(parallel));
    if rows <= 1 || batches <= 1 {
        for (row, (out, stat)) in y.chunks_mut(width).zip(stats.iter_mut()).enumerate() {
            *stat = f(row, out);
        }
        return;
    }
    let (mut y_rest, mut stats_rest) = (y, stats);
    let mut tasks = Vec::with_capacity(batches);
    for batch in 0..batches {
        let range = partition_work(batch, batches, rows);
        let (block, y_tail) = std::mem::take(&mut y_rest).split_at_mut(range.len() * width);
        let (block_stats, stats_tail) = std::mem::take(&mut stats_rest).split_at_mut(range.len());
        (y_rest, stats_rest) = (y_tail, stats_tail);
        tasks.push(move || {
            for (i, (out, stat)) in block.chunks_mut(width).zip(block_stats.iter_mut()).enumerate()
            {
                *stat = f(range.start + i, out);
            }
        });
    }
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
}

/// Registers the kernels of the normalization operators.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    layer_norm::register(registry)?;
    batch_norm::register(registry)?;
    instance_norm::register(registry)?;
    lp_norm::register(registry)?;
    mean_variance_normalization::register(registry)?;
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod batch_norm_edges_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod layer_norm_broadcast_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod mean_variance_normalization_paths_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
