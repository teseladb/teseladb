// Origin: 2604ade373be9cfca0091449010aa7771193281c5f1204a111f0d11f85e05cef
// Origin: a21574d980bdc2ea203d176a139d884169bcadfdc553908fe7656fccf1b96cce
// Origin: 9685b2084878a86bfe67876e1746ffc37951fe2cb9b23a127453e83698a16876
// Origin: a05c70c0aa43b8be0e6ed9272c9641e9560a68c7a891eabb5a6df1020df9115a
// Origin: 3c1a5a49bcfe2b0764600b42a762bb888f10c3feeaf88d4092ec38a118058193
// Origin: 5b005e32e87abf2a9418131796adbfc0b24bed5d629e7c05259841f42c60dc3a
// Origin: bbfe3059dbb003a68b6cdfb3109f871aa653d65847cc9dd74313ad719878919d
//! Gather, GatherElements and GatherND (026 T246, FR-117), from the original's kernels on the CPU (`gather`,
//! `gatherbase`, `gather_elements` and `gather_nd` of `core/providers/cpu/tensor`).
//!
//! Gather takes, along `axis`, the slices its indices name: the output's dimensions are those of the data before the
//! axis, then those of the indices, then those of the data after the axis. GatherElements takes one element for each
//! index, at the index's own place with the axis replaced by its value. GatherND takes, for each row of the last
//! dimension of its indices, the slice of the data those coordinates name, past the first `batch_dims` dimensions that
//! the data and the indices share.

use teseladb_infer::exec::parallel::{
    TensorOpCost, try_batch_parallel_for, try_parallel_for, try_parallel_for_result,
};
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{INDEX_TYPES, Range, T, TIND, def, handle_negative_axis, indices_of, shape_of};

const GATHER_RANGES: &[Range] = &[(1, Some(10)), (11, Some(12)), (13, None)];
const GATHER_ELEMENTS_RANGES: &[Range] = &[(11, Some(12)), (13, None)];
const GATHER_ND_RANGES: &[Range] = &[(11, Some(11)), (12, Some(12)), (13, None)];

/// Copies, for each of the `outer` blocks of `src`, the `inner`-long runs that `picks` name into `dst`: the runs of
/// every block go to `TryParallelFor` at the bytes of a run as its cycles (`gather.cc:78-103`).
fn gather_runs<E: Element + Send + Sync>(
    parallel: &dyn Parallel,
    src: &[E],
    dst: &mut [E],
    picks: &[usize],
    (axis_dim, inner): (usize, usize),
) {
    if inner == 0 || picks.is_empty() {
        return;
    }
    let n = picks.len();
    let cost = TensorOpCost::cycles((inner * std::mem::size_of::<E>()) as f64);
    try_parallel_for(parallel, dst, inner, &cost, |runs, out| {
        for (index, run) in runs.zip(out.chunks_mut(inner)) {
            let at = ((index / n) * axis_dim + picks[index % n]) * inner;
            run.copy_from_slice(&src[at..at + inner]);
        }
    });
}

/// The kernel of Gather: its attribute `axis`.
struct Gather {
    axis: i64,
}

impl OpKernel for Gather {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let data = ctx.required_input(0)?;
        let indices = ctx.required_input(1)?;
        let dims = data.shape().dims();
        let axis = handle_negative_axis(self.axis, dims.len())?;
        let axis_dim = dims[axis] as i64;
        let picks: Vec<usize> = indices_of(indices)?
            .into_iter()
            .map(|i| {
                if i < -axis_dim || i >= axis_dim {
                    return Err(KernelError::Invalid(format!(
                        "indices element out of data bounds, idx={i} must be within the inclusive range [{},{}]",
                        -axis_dim,
                        axis_dim - 1
                    )));
                }
                Ok((if i < 0 { i + axis_dim } else { i }) as usize)
            })
            .collect::<Result<_, _>>()?;
        let out_dims: Vec<usize> = dims[..axis]
            .iter()
            .chain(indices.shape().dims())
            .chain(&dims[axis + 1..])
            .copied()
            .collect();
        let inner: usize = dims[axis + 1..].iter().product();
        let parallel = ctx.parallel();
        let output = ctx.required_output(0, shape_of(&out_dims)?)?;
        if output.is_empty() {
            return Ok(());
        }
        with_element!(data.dtype(), E => {
            let (src, dst) = (data.as_slice::<E>()?, output.as_mut_slice::<E>()?);
            gather_runs::<E>(parallel, src, dst, &picks, (dims[axis], inner));
            Ok(())
        })
    }
}

fn create_gather(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Gather { axis: info.attr_int_or("axis", 0)? }))
}

/// The kernel of GatherElements: its attribute `axis`.
struct GatherElements {
    axis: i64,
}

/// The original's `ValidateInputShapes` of GatherElements.
fn validate_gather_elements(
    data: &[usize],
    indices: &[usize],
    axis: usize,
) -> Result<(), KernelError> {
    if data.is_empty() {
        return Err(KernelError::Invalid(
            "GatherElements op: Cannot operate on scalar input".into(),
        ));
    }
    if data.len() != indices.len() {
        return Err(KernelError::Invalid(
            "GatherElements op: Rank of input 'data' needs to be equal to rank of input 'indices'"
                .into(),
        ));
    }
    match (0..indices.len()).find(|&i| i != axis && indices[i] > data[i]) {
        Some(i) => Err(KernelError::Invalid(format!(
            "GatherElements op: 'indices' shape should have values within bounds of 'data' shape. Invalid value in \
             indices shape is: {}",
            indices[i]
        ))),
        None => Ok(()),
    }
}

/// Strides of `dims`, the last dimension's 1.
fn strides(dims: &[usize]) -> Vec<usize> {
    let mut strides = vec![1; dims.len()];
    for i in (1..dims.len()).rev() {
        strides[i - 1] = strides[i] * dims[i];
    }
    strides
}

/// For each element of indices of shape `dims`, the offset into the data of its place with the axis left at zero.
fn base_offsets(dims: &[usize], data_strides: &[usize], axis: usize) -> Vec<usize> {
    let count: usize = dims.iter().product();
    (0..count)
        .map(|flat| {
            let (mut remain, mut offset) = (flat, 0);
            for d in (0..dims.len()).rev() {
                if d != axis {
                    offset += (remain % dims[d]) * data_strides[d];
                }
                remain /= dims[d];
            }
            offset
        })
        .collect()
}

impl OpKernel for GatherElements {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let data = ctx.required_input(0)?;
        let indices = ctx.required_input(1)?;
        let dims = data.shape().dims();
        let axis = handle_negative_axis(self.axis, dims.len())?;
        let index_dims = indices.shape().dims();
        validate_gather_elements(dims, index_dims, axis)?;
        let parallel = ctx.parallel();
        let output = ctx.required_output(0, *indices.shape())?;
        if output.is_empty() {
            return Ok(());
        }
        let data_strides = strides(dims);
        let axis_dim = dims[axis] as i64;
        let places: Vec<usize> = base_offsets(index_dims, &data_strides, axis)
            .into_iter()
            .zip(indices_of(indices)?)
            .map(|(base, i)| {
                let i = if i < 0 { i + axis_dim } else { i };
                if !(0..axis_dim).contains(&i) {
                    return Err(KernelError::Invalid(
                        "GatherElements op: Out of range value in index tensor".into(),
                    ));
                }
                Ok(base + i as usize * data_strides[axis])
            })
            .collect::<Result<_, _>>()?;
        // `gather_elements.cc:111-131`: the rows of the last dimension of the indices go to `TryBatchParallelFor`
        // with one batch per thread.
        let row = index_dims.last().copied().unwrap_or(1);
        with_element!(data.dtype(), E => {
            let src = data.as_slice::<E>()?;
            try_batch_parallel_for(parallel, output.as_mut_slice::<E>()?, row, 0, |_, rows, out| {
                let places = &places[rows.start * row..rows.end * row];
                for (y, &at) in out.iter_mut().zip(places) {
                    *y = src[at];
                }
            });
            Ok(())
        })
    }
}

fn create_gather_elements(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(GatherElements { axis: info.attr_int_or("axis", 0)? }))
}

/// The kernel of GatherND: its attribute `batch_dims`.
struct GatherNd {
    batch_dims: usize,
}

/// The original's `GatherNDBase::PrepareForCompute`: the offset into the data of each slice the indices name.
fn slice_offsets(
    parallel: &dyn Parallel,
    dims: &[usize],
    indices: &Tensor<'_>,
    batch_dims: usize,
) -> Result<Vec<usize>, KernelError> {
    let index_dims = indices.shape().dims();
    let slice_rank = index_dims[index_dims.len() - 1];
    let num_slices: usize = index_dims[..index_dims.len() - 1].iter().product();
    let num_batches: usize = dims[..batch_dims].iter().product();
    if num_batches == 0 {
        return Err(KernelError::Invalid(
            "GatherND: input tensor batch dimensions cannot be zero".into(),
        ));
    }
    if !num_slices.is_multiple_of(num_batches) {
        return Err(KernelError::Invalid(format!(
            "GatherND: indices batch size ({num_slices}) is not divisible by input batch size ({num_batches})"
        )));
    }
    let batch_stride: usize = dims[batch_dims..].iter().product();
    let per_batch = num_slices / num_batches;
    let sizes: Vec<usize> =
        (0..slice_rank).map(|i| dims[batch_dims + i + 1..].iter().product()).collect();
    let values = indices_of(indices)?;
    let offset_of = |slice: usize| {
        let coordinates = &values[slice * slice_rank..(slice + 1) * slice_rank];
        let mut offset = (slice / per_batch) * batch_stride;
        for (d, &index) in coordinates.iter().enumerate() {
            let limit = dims[batch_dims + d] as i64;
            if index < -limit || index >= limit {
                return Err(KernelError::Invalid(format!("invalid index found, index = {index}")));
            }
            offset += (if index < 0 { index + limit } else { index }) as usize * sizes[d];
        }
        Ok(offset)
    };
    // `gather_nd.cc:97-127`: the offsets go to `TryParallelFor` at the coordinates of a slice as its cycles.
    let mut offsets = vec![0usize; num_slices];
    let cost = TensorOpCost::cycles(slice_rank as f64);
    try_parallel_for_result(parallel, &mut offsets, 1, &cost, |slices, out| {
        slices.zip(out.iter_mut()).try_for_each(|(slice, o)| offset_of(slice).map(|at| *o = at))
    })?;
    Ok(offsets)
}

impl OpKernel for GatherNd {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let data = ctx.required_input(0)?;
        let indices = ctx.required_input(1)?;
        let dims = data.shape().dims();
        let index_dims = indices.shape().dims();
        if index_dims.is_empty() {
            return Err(KernelError::Invalid("indices tensor must has rank larger than 0".into()));
        }
        let last = self.batch_dims + index_dims[index_dims.len() - 1];
        if last > dims.len() {
            return Err(KernelError::Invalid(
                "last dimension of indices must not be larger than rank of input tensor".into(),
            ));
        }
        let out_dims: Vec<usize> =
            index_dims[..index_dims.len() - 1].iter().chain(&dims[last..]).copied().collect();
        let parallel = ctx.parallel();
        let output = ctx.required_output(0, shape_of(&out_dims)?)?;
        if output.is_empty() {
            return Ok(());
        }
        let offsets = slice_offsets(parallel, dims, indices, self.batch_dims)?;
        let slice: usize = dims[last..].iter().product();
        with_element!(data.dtype(), E => {
            let src = data.as_slice::<E>()?;
            // `gather_nd.cc:198-211`: the slices go to `TryParallelFor` at their bytes as cycles.
            let cost = TensorOpCost::cycles((slice * std::mem::size_of::<E>()) as f64);
            try_parallel_for(parallel, output.as_mut_slice::<E>()?, slice, &cost, |slices, out| {
                for (run, &at) in out.chunks_mut(slice).zip(&offsets[slices]) {
                    run.copy_from_slice(&src[at..at + slice]);
                }
            });
            Ok(())
        })
    }
}

/// The kernel of GatherND, of the standard domain and of the original's own (`gather_nd.cc` registers both).
pub(crate) fn create_gather_nd(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let batch_dims = info.attr_int_or("batch_dims", 0)?;
    let batch_dims = usize::try_from(batch_dims)
        .map_err(|_| KernelError::Invalid(format!("batch_dims {batch_dims} is negative")))?;
    Ok(Box::new(GatherNd { batch_dims }))
}

/// Registers the kernels of the gathers.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in GATHER_RANGES {
        registry.register(
            def("Gather", range, &[(T, &DataType::ALL), (TIND, INDEX_TYPES)]),
            create_gather,
        )?;
    }
    for &range in GATHER_ELEMENTS_RANGES {
        registry.register(
            def("GatherElements", range, &[(T, &DataType::ALL), (TIND, INDEX_TYPES)]),
            create_gather_elements,
        )?;
    }
    for &range in GATHER_ND_RANGES {
        registry.register(def("GatherND", range, &[(T, &DataType::ALL)]), create_gather_nd)?;
    }
    Ok(())
}
