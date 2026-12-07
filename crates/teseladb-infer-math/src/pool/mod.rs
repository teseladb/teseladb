// Origin: abc972cf1deb834cc1a5183d6cfe759c0225ce71552a757ae2d8e7babd476637
//! Pooling of `f32` tensors in 1, 2 or 3 spatial dimensions (026 FR-081), from the original's `MlasPool`: the maximum
//! or the average of each window, the average with or without the padding counted, and global pooling over the whole
//! plane when there is no kernel shape.
//!
//! As the original, a pooling checks its shapes and takes one of three kernels ([`kernels`]): global when the kernel
//! is the whole input with strides of 1 and no padding; the one of 4 columns at a time for 2 and 3 dimensions with a
//! last stride of 1 or 2, kernels of at most 32 per axis and a row (with its padding) that fits the original's
//! reduction buffer of 2048; the plain loop otherwise. The 4 columns are 4 lanes of plain `f32` with the operations of
//! the original's vectors lane by lane, so they give its bits on any machine without `unsafe`; the compiler makes
//! vectors of them. The original also takes that kernel when a padding is as wide as its kernel, where its row bounds
//! wrap around; here that shape goes to the plain loop. [`Pool::run_threaded`] shares the channels among the threads of
//! the caller's pool as the original does (`TryBatchParallelFor` with one batch per thread, T280).
//!
//! The output shape is the caller's, as in the original, and has to be the one of rounding down or of rounding up
//! (the operator's `ceil_mode`) on every axis.

use std::fmt;

use crate::parallel::{
    CallingThread, Parallel, maximum_thread_count, partition_work, try_simple_parallel,
};

mod kernels;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

/// What each window gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolKind {
    /// The largest value.
    Maximum,
    /// The average of the values inside the input.
    AverageExcludePad,
    /// The sum of the values inside the input divided by the whole kernel.
    AverageIncludePad,
}

/// Why a pooling was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolError {
    /// Not 1, 2 or 3 spatial dimensions.
    Dimensions,
    /// The shapes, padding or strides do not agree with each other.
    ShapeMismatch,
    /// A stride of 0.
    ZeroStride,
    /// A kernel of 0 on some axis.
    ZeroKernel,
    /// The input ends before the shape does.
    ShortInput,
    /// The output ends before the shape does.
    ShortOutput,
    /// The shape does not fit in the address space.
    TooLarge,
}

impl fmt::Display for PoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PoolError::Dimensions => "pooling takes 1, 2 or 3 spatial dimensions",
            PoolError::ShapeMismatch => {
                "the shapes, padding or strides of the pooling do not agree"
            }
            PoolError::ZeroStride => "a stride of the pooling is 0",
            PoolError::ZeroKernel => "the kernel of the pooling is 0 on some axis",
            PoolError::ShortInput => "the input ends before its shape",
            PoolError::ShortOutput => "the output ends before its shape",
            PoolError::TooLarge => "the shape of the pooling does not fit in memory",
        })
    }
}

impl std::error::Error for PoolError {}

/// One pooling of an input `N × C × spatial` into an output `N × C × spatial`.
#[derive(Clone, Copy, Debug)]
pub struct Pool<'a> {
    /// What each window gives.
    pub kind: PoolKind,
    /// `N`, `C` and the spatial sizes of the input.
    pub input_shape: &'a [usize],
    /// The window of each spatial axis; `None` for global pooling.
    pub kernel_shape: Option<&'a [usize]>,
    /// The padding before each axis, then after each; `None` for none.
    pub padding: Option<&'a [usize]>,
    /// The stride of each axis; `None` for 1.
    pub strides: Option<&'a [usize]>,
    /// `N`, `C` and the spatial sizes of the output.
    pub output_shape: &'a [usize],
}

/// The most spatial dimensions.
const MAX_DIMS: usize = 3;
/// The largest kernel per axis the kernel of 4 columns takes (the original's `AllKernelsAreSmall`).
const VECTOR_MAX_KERNEL: usize = 32;
/// The original's reduction buffer of the kernel of 4 columns, less the 3 elements it reads past a row.
const VECTOR_ROW_LIMIT: usize = 2048 - 3;

/// The checked parameters of one pooling, the original's `MLAS_POOL_WORK_BLOCK`, on 3 axes (depth, height, width):
/// a pooling of fewer dimensions takes the last ones, and the axes before them are 1 with no padding, so a kernel
/// treats any pooling as 3 dimensions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Work {
    pub(crate) kind: PoolKind,
    pub(crate) dims: usize,
    pub(crate) input: [usize; MAX_DIMS],
    pub(crate) output: [usize; MAX_DIMS],
    pub(crate) kernel: [usize; MAX_DIMS],
    pub(crate) pad_before: [usize; MAX_DIMS],
    pub(crate) pad_after: [usize; MAX_DIMS],
    pub(crate) stride: [usize; MAX_DIMS],
    pub(crate) input_size: usize,
    pub(crate) output_size: usize,
}

impl Pool<'_> {
    /// Runs the pooling from `input` into `output`.
    ///
    /// # Errors
    ///
    /// [`PoolError`] if the shapes disagree or a slice is too short; `output` is then untouched.
    pub fn run(&self, input: &[f32], output: &mut [f32]) -> Result<(), PoolError> {
        self.run_threaded(&CallingThread, input, output)
    }

    /// [`Pool::run`] with the channels shared among the threads of `parallel` as the original's `MlasPool` shares
    /// them: `TryBatchParallelFor` over the channels with one batch per thread, no more batches than channels.
    ///
    /// # Errors
    ///
    /// Those of [`Pool::run`].
    pub fn run_threaded(
        &self,
        parallel: &dyn Parallel,
        input: &[f32],
        output: &mut [f32],
    ) -> Result<(), PoolError> {
        let (work, channels) = self.work()?;
        let in_len = channels.checked_mul(work.input_size).ok_or(PoolError::TooLarge)?;
        let out_len = channels.checked_mul(work.output_size).ok_or(PoolError::TooLarge)?;
        if input.len() < in_len {
            return Err(PoolError::ShortInput);
        }
        if output.len() < out_len {
            return Err(PoolError::ShortOutput);
        }
        if out_len == 0 {
            return Ok(());
        }
        let routine = kernels::choose(&work);
        let (is, os) = (work.input_size, work.output_size);
        let run = |first: usize, output: &mut [f32]| -> Result<(), PoolError> {
            for (c, out) in (first..).zip(output.chunks_exact_mut(os)) {
                routine(&work, &input[c * is..(c + 1) * is], out);
            }
            Ok(())
        };
        let batches = channels.min(maximum_thread_count(parallel));
        if batches <= 1 {
            return run(0, &mut output[..out_len]);
        }
        let mut rest = &mut output[..out_len];
        let tasks: Vec<_> = (0..batches)
            .map(|batch| {
                let range = partition_work(batch, batches, channels);
                let (part, tail) = std::mem::take(&mut rest).split_at_mut(range.len() * os);
                rest = tail;
                move || run(range.start, part)
            })
            .collect();
        try_simple_parallel(parallel, tasks)
    }

    /// The checked parameters and the number of channels (`N · C`).
    fn work(&self) -> Result<(Work, usize), PoolError> {
        let rank = self.input_shape.len();
        if !(3..=MAX_DIMS + 2).contains(&rank) {
            return Err(PoolError::Dimensions);
        }
        let dims = rank - 2;
        let lengths_agree = self.output_shape.len() == rank
            && self.output_shape[..2] == self.input_shape[..2]
            && self.kernel_shape.is_none_or(|k| k.len() == dims)
            && self.padding.is_none_or(|p| p.len() == 2 * dims)
            && self.strides.is_none_or(|s| s.len() == dims);
        if !lengths_agree {
            return Err(PoolError::ShapeMismatch);
        }
        let mut work = Work {
            kind: self.kind,
            dims,
            input: [1; MAX_DIMS],
            output: [1; MAX_DIMS],
            kernel: [1; MAX_DIMS],
            pad_before: [0; MAX_DIMS],
            pad_after: [0; MAX_DIMS],
            stride: [1; MAX_DIMS],
            input_size: 1,
            output_size: 1,
        };
        for d in 0..dims {
            let a = MAX_DIMS - dims + d;
            work.input[a] = self.input_shape[2 + d];
            work.output[a] = self.output_shape[2 + d];
            work.kernel[a] = self.kernel_shape.map_or(work.input[a], |k| k[d]);
            if let Some(p) = self.padding {
                (work.pad_before[a], work.pad_after[a]) = (p[d], p[dims + d]);
            }
            work.stride[a] = self.strides.map_or(1, |s| s[d]);
            check_axis(&work, a, self.kernel_shape.is_none())?;
            work.input_size =
                work.input_size.checked_mul(work.input[a]).ok_or(PoolError::TooLarge)?;
            work.output_size =
                work.output_size.checked_mul(work.output[a]).ok_or(PoolError::TooLarge)?;
        }
        let channels =
            self.input_shape[0].checked_mul(self.input_shape[1]).ok_or(PoolError::TooLarge)?;
        Ok((work, channels))
    }
}

/// Checks axis `d`: a positive stride and kernel, and an output of rounding down or up (1 for global pooling).
fn check_axis(work: &Work, d: usize, global: bool) -> Result<(), PoolError> {
    let (stride, kernel) = (work.stride[d], work.kernel[d]);
    if stride == 0 {
        return Err(PoolError::ZeroStride);
    }
    if global {
        return if work.output[d] == 1 { Ok(()) } else { Err(PoolError::ShapeMismatch) };
    }
    if kernel == 0 {
        return Err(PoolError::ZeroKernel);
    }
    let span = work.input[d]
        .checked_add(work.pad_before[d])
        .and_then(|x| x.checked_add(work.pad_after[d]))
        .ok_or(PoolError::TooLarge)?;
    if span < kernel {
        return Err(PoolError::ShapeMismatch);
    }
    let down = (span - kernel) / stride + 1;
    let up = (span - kernel).div_ceil(stride) + 1;
    if work.output[d] != down && work.output[d] != up {
        return Err(PoolError::ShapeMismatch);
    }
    Ok(())
}

/// Whether the kernel of 4 columns takes this pooling, as the original's `MlasPool` decides, and every padding is
/// narrower than its kernel.
pub(crate) fn takes_vector(work: &Work) -> bool {
    let last = MAX_DIMS - 1;
    let small = work.kernel.iter().all(|&k| k <= VECTOR_MAX_KERNEL);
    let pads_inside = (0..MAX_DIMS)
        .all(|d| work.pad_before[d] < work.kernel[d] && work.pad_after[d] < work.kernel[d]);
    let row =
        work.pad_before[last].saturating_add(work.pad_after[last]).saturating_add(work.input[last]);
    work.dims >= 2 && work.stride[last] <= 2 && small && pads_inside && row <= VECTOR_ROW_LIMIT
}

/// Whether the global kernel takes this pooling: the kernel is the input, with strides of 1 and no padding.
pub(crate) fn takes_global(work: &Work) -> bool {
    (0..MAX_DIMS).all(|d| {
        work.kernel[d] == work.input[d]
            && work.stride[d] == 1
            && work.pad_before[d] == 0
            && work.pad_after[d] == 0
    })
}
