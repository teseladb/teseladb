// Origin: 08fe927140e19fbe6c835f5d412dcbce447907affb771cf8d59d17acca63c788
// Origin: 6540a54ccccc1d04dc114037a6170c14c5e2f34e02fff5a8e970b314d5c3a778
//! MeanVarianceNormalization (026 T252, FR-117), from the original's kernel on the CPU
//! (`mean_variance_normalization.cc` and `.h` of `core/providers/cpu/tensor`).
//!
//! The axes of `axes` (by default 0, 2 and 3, or 0 to 3 with `across_channels` 1) are normalized together: the
//! original moves them last when they are not (a transpose), sees the tensor as `M` rows of `N`, takes each row's mean
//! away and, with `normalize_variance`, divides by the root of the mean of the squares, without epsilon; then it moves
//! the axes back. Axes outside the rank are dropped, and none left is an error.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::DataType;

use super::{Range, def_with};

const RANGES: &[Range] = &[(1, Some(8)), (9, Some(12)), (13, None)];
const TYPES: &[DataType] = &[DataType::F32];

/// The original's `NormalizeAxes`: the axes inside the rank, made positive, sorted, each once.
fn normalize_axes(axes: &[i64], rank: usize) -> Vec<usize> {
    let r = i64::try_from(rank).unwrap_or(i64::MAX);
    let mut out: Vec<usize> = axes
        .iter()
        .filter(|&&a| a >= -r && a < r)
        .filter_map(|&a| usize::try_from(if a < 0 { a + r } else { a }).ok())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The original's `GetTransposePermutationIfNeeded`: the other axes, then the normalized ones.
fn permutation(axes: &[usize], rank: usize) -> Vec<usize> {
    (0..rank).filter(|a| !axes.contains(a)).chain(axes.iter().copied()).collect()
}

/// For each element of the tensor seen through `perm`, its index in the tensor of `dims`.
fn gather_indices(dims: &[usize], perm: &[usize]) -> Vec<usize> {
    let mut strides = vec![1usize; dims.len()];
    for i in (0..dims.len().saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    let pdims: Vec<usize> = perm.iter().map(|&a| dims[a]).collect();
    let total: usize = dims.iter().product();
    let mut index = vec![0usize; dims.len()];
    let mut out = Vec::with_capacity(total);
    for _ in 0..total {
        out.push(index.iter().zip(perm).map(|(&i, &a)| i * strides[a]).sum());
        for d in (0..pdims.len()).rev() {
            index[d] += 1;
            if index[d] < pdims[d] {
                break;
            }
            index[d] = 0;
        }
    }
    out
}

/// The original's `ComputeMeanVarianceNormalization2D` on `M` rows of `N`.
fn normalize_rows(x: &[f32], y: &mut [f32], n: usize, normalize_variance: bool) {
    for (row, out) in x.chunks(n).zip(y.chunks_mut(n)) {
        let mean = row.iter().fold(0.0f32, |acc, &v| acc + v) / n as f32;
        for (o, &v) in out.iter_mut().zip(row) {
            *o = v - mean;
        }
        if normalize_variance {
            let deviation = (out.iter().fold(0.0f32, |acc, &v| acc + v * v) / n as f32).sqrt();
            for o in out.iter_mut() {
                *o /= deviation;
            }
        }
    }
}

/// The kernel of MeanVarianceNormalization.
struct MeanVarianceNormalization {
    normalize_variance: bool,
    axes: Vec<i64>,
}

impl OpKernel for MeanVarianceNormalization {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let input = ctx.required_input(0)?;
        let shape = *input.shape();
        let rank = shape.rank();
        let axes = normalize_axes(&self.axes, rank);
        if axes.is_empty() {
            return Err(KernelError::Invalid(
                "No valid axes are specified. This is not handled now.".into(),
            ));
        }
        let x = input.as_slice::<f32>()?;
        let y = ctx.required_output(0, shape)?.as_mut_slice::<f32>()?;
        if x.is_empty() {
            return Ok(());
        }
        let n: usize = axes.iter().map(|&a| shape.dims()[a]).product();
        let needs_transpose = axes.iter().enumerate().any(|(i, &a)| a != rank - axes.len() + i);
        if !needs_transpose {
            normalize_rows(x, y, n, self.normalize_variance);
            return Ok(());
        }
        let indices = gather_indices(shape.dims(), &permutation(&axes, rank));
        let transposed: Vec<f32> = indices.iter().map(|&i| x[i]).collect();
        let mut result = vec![0.0f32; transposed.len()];
        normalize_rows(&transposed, &mut result, n, self.normalize_variance);
        for (&i, &v) in indices.iter().zip(&result) {
            y[i] = v;
        }
        Ok(())
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let across_channels = info.attr_int_or("across_channels", 0)? == 1;
    let axes = match info.attribute("axes") {
        Some(_) => info.attr_ints("axes")?.to_vec(),
        None if across_channels => vec![0, 1, 2, 3],
        None => vec![0, 2, 3],
    };
    Ok(Box::new(MeanVarianceNormalization {
        normalize_variance: info.attr_int_or("normalize_variance", 1)? == 1,
        axes,
    }))
}

/// Registers the kernels of MeanVarianceNormalization.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def_with("MeanVarianceNormalization", range, &[("T", TYPES)]), create)?;
    }
    Ok(())
}
