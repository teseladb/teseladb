// Origin: b7c7137de225d2ab0e36b001265e1fe1f1949b82d5648a1d403a385f692cf1a8
// Origin: 506a983f6732de405fb7368c17c57d57d1750343c219a573a946cd96e6960f92
// Origin: 2f73042dd98ca6daa2306402e775259422c49de450679cb8b8bb5e00208c49e4
// Origin: 831e1ce7e2ec5efae0027e4c39b952bbc1370ff22057b34cf40d96aec6ef7dab
// Origin: 5bf49133a409025fc65c2b707261d90d94de963a3a612aa419384f43526d2a32
//! Scatter, ScatterElements, ScatterND and TensorScatter (026 T246, FR-117), from the original's kernels on the CPU
//! (`scatter` and `scatter_nd` of `core/providers/cpu/tensor`, `tensorscatter` of `llm`).
//!
//! The output starts as a copy of the data. Scatter and ScatterElements write each update at its own place with the
//! axis replaced by its index; ScatterND writes each slice of the updates at the place the row of its indices names.
//! With `reduction` the update is combined with what is there, in the order of the updates: `add` (`or` for
//! booleans), `mul` (`and` for booleans), `min` and `max` (refused for booleans), as the original's functors.
//! TensorScatter writes its update into a cache along `axis` from the position of `write_indices` for each batch,
//! from position zero without them, wrapping around in `circular` mode.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{
    INDEX_TYPES, Range, T, TIND, def, handle_negative_axis, indices_of, layout_copy, shape_text,
};
use crate::spans::{run_spans, unit_spans};

const SCATTER_RANGES: &[Range] = &[(9, Some(10))];
const SCATTER_ELEMENTS_RANGES: &[Range] =
    &[(11, Some(12)), (13, Some(15)), (16, Some(17)), (18, None)];
const SCATTER_ND_RANGES: &[Range] = &[(11, Some(12)), (13, Some(15)), (16, Some(17)), (18, None)];
const TENSOR_SCATTER_RANGES: &[Range] = &[(24, None)];

/// How an update is combined with the element it lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reduction {
    None,
    Add,
    Mul,
    Min,
    Max,
}

impl Reduction {
    fn parse(info: &KernelInfo<'_>) -> Result<Reduction, KernelError> {
        Ok(match info.attr_string_or("reduction", b"none")? {
            b"add" => Reduction::Add,
            b"mul" => Reduction::Mul,
            b"min" => Reduction::Min,
            b"max" => Reduction::Max,
            _ => Reduction::None,
        })
    }

    fn word(self) -> &'static str {
        match self {
            Reduction::None => "none",
            Reduction::Add => "add",
            Reduction::Mul => "mul",
            Reduction::Min => "min",
            Reduction::Max => "max",
        }
    }
}

/// An element type the scatters combine, as the original's functors combine it.
trait Combine: Element {
    /// `self` combined with `update` by `reduction`, or `None` when the original refuses the reduction for the type.
    fn combine(self, update: Self, reduction: Reduction) -> Option<Self>;
}

macro_rules! combine_numbers {
    ($($t:ty: $add:ident, $mul:ident);*) => {$(
        impl Combine for $t {
            fn combine(self, update: $t, reduction: Reduction) -> Option<$t> {
                Some(match reduction {
                    Reduction::None => update,
                    Reduction::Add => self.$add(update),
                    Reduction::Mul => self.$mul(update),
                    Reduction::Min => if self < update { self } else { update },
                    Reduction::Max => if self > update { self } else { update },
                })
            }
        }
    )*};
}

/// Floats add and multiply as they are; integers wrap as the original's arithmetic in C++ does.
trait Arithmetic: Sized {
    fn plain_add(self, other: Self) -> Self;
    fn plain_mul(self, other: Self) -> Self;
}

impl Arithmetic for f32 {
    fn plain_add(self, other: f32) -> f32 {
        self + other
    }
    fn plain_mul(self, other: f32) -> f32 {
        self * other
    }
}

impl Arithmetic for f64 {
    fn plain_add(self, other: f64) -> f64 {
        self + other
    }
    fn plain_mul(self, other: f64) -> f64 {
        self * other
    }
}

combine_numbers!(f32: plain_add, plain_mul; f64: plain_add, plain_mul; i8: wrapping_add, wrapping_mul;
    u8: wrapping_add, wrapping_mul; i16: wrapping_add, wrapping_mul; u16: wrapping_add, wrapping_mul;
    i32: wrapping_add, wrapping_mul; u32: wrapping_add, wrapping_mul; i64: wrapping_add, wrapping_mul;
    u64: wrapping_add, wrapping_mul);

impl Combine for bool {
    fn combine(self, update: bool, reduction: Reduction) -> Option<bool> {
        match reduction {
            Reduction::None => Some(update),
            Reduction::Add => Some(self | update),
            Reduction::Mul => Some(self & update),
            Reduction::Min | Reduction::Max => None,
        }
    }
}

/// The refusal of the original for a reduction a type does not take.
fn refused(dtype: DataType, op: &str, reduction: Reduction) -> KernelError {
    let since = if matches!(reduction, Reduction::Min | Reduction::Max) { 18 } else { 16 };
    KernelError::Invalid(format!(
        "CPU execution provider: {dtype} data type is not supported with {op} opset {since} when reduction is '{}'.",
        reduction.word()
    ))
}

/// Writes `updates` into `out` at `places`, in order, combined by `reduction`.
fn apply<E: Combine>(
    out: &mut [E],
    updates: &[E],
    places: &[usize],
    reduction: Reduction,
    op: &str,
) -> Result<(), KernelError> {
    for (&at, &update) in places.iter().zip(updates) {
        out[at] = out[at]
            .combine(update, reduction)
            .ok_or_else(|| refused(E::DATA_TYPE, op, reduction))?;
    }
    Ok(())
}

/// Writes the slices of `updates` (each `run` long) at the offsets of `places`, combined by `reduction`.
fn apply_slices<E: Combine>(
    out: &mut [E],
    updates: &[E],
    places: &[usize],
    run: usize,
    reduction: Reduction,
) -> Result<(), KernelError> {
    for (&at, slice) in places.iter().zip(updates.chunks(run.max(1))) {
        combine_slice(&mut out[at..at + run], slice, reduction)?;
    }
    Ok(())
}

/// One slice of ScatterND combined into its place.
fn combine_slice<E: Combine>(
    out: &mut [E],
    slice: &[E],
    reduction: Reduction,
) -> Result<(), KernelError> {
    for (y, &u) in out.iter_mut().zip(slice) {
        *y =
            y.combine(u, reduction).ok_or_else(|| refused(E::DATA_TYPE, "ScatterND", reduction))?;
    }
    Ok(())
}

/// [`apply_slices`] with the slices split over the job's threads as the original's `TryParallelFor` at the elements
/// of a slice as its cycles (`scatter_nd.cc:346-352`), each block writing its slices in place, cut out of `out` in
/// the order of their places. Slices that share an element race in the original, whose result then depends on the
/// order the threads reach them; here they run in the order of the updates on the calling thread.
fn apply_slices_threaded<E: Combine + Send + Sync>(
    parallel: &dyn Parallel,
    out: &mut [E],
    updates: &[E],
    places: &[usize],
    run: usize,
    reduction: Reduction,
) -> Result<(), KernelError> {
    let ranges =
        blocks(places.len(), &TensorOpCost::cycles(run as f64), degree_of_parallelism(parallel));
    let mut order: Vec<usize> = (0..places.len()).collect();
    order.sort_unstable_by_key(|&i| places[i]);
    let disjoint = order.windows(2).all(|w| places[w[0]] + run <= places[w[1]]);
    if ranges.len() <= 1 || run == 0 || !disjoint {
        return apply_slices(out, updates, places, run, reduction);
    }
    let spans = unit_spans(&ranges, run, |i| places[i]);
    run_spans(parallel, out, spans, ranges.len(), &|i, slice| {
        combine_slice(slice, &updates[i * run..(i + 1) * run], reduction)
    })
}

/// The kernel of Scatter and ScatterElements: its attributes `axis` and `reduction`.
struct ScatterElements {
    axis: i64,
    reduction: Reduction,
}

/// The original's checks of `Scatter::Compute`, then the place in the data of each update.
fn scatter_places(
    data: &Tensor<'_>,
    indices: &Tensor<'_>,
    updates: &Tensor<'_>,
    axis: usize,
) -> Result<Vec<usize>, KernelError> {
    if data.dtype() != updates.dtype() {
        return Err(KernelError::Invalid("data type is different from updates type".into()));
    }
    let (dims, index_dims) = (data.shape().dims(), indices.shape().dims());
    let update_dims = updates.shape().dims();
    if index_dims.len() != update_dims.len() {
        return Err(KernelError::Invalid("Indices and updates must have the same rank".into()));
    }
    if let Some(i) = (0..index_dims.len()).find(|&i| index_dims[i] != update_dims[i]) {
        return Err(KernelError::Invalid(format!(
            "Indices vs updates dimensions differs at position={i} {} vs {}",
            index_dims[i], update_dims[i]
        )));
    }
    if dims.len() != index_dims.len() {
        return Err(KernelError::Invalid(format!(
            "Indices must have the same rank as Input. Indices rank={}. Input rank={}",
            index_dims.len(),
            dims.len()
        )));
    }
    if let Some(i) = (0..dims.len()).find(|&i| i != axis && dims[i] < index_dims[i]) {
        return Err(KernelError::Invalid(format!(
            "Indices dim={} at pos={i} is greater than input dim={}",
            index_dims[i], dims[i]
        )));
    }
    let limit = dims[axis] as i64;
    let values = indices_of(indices)?;
    if let Some(&bad) = values.iter().find(|&&i| i < -limit || i >= limit) {
        return Err(KernelError::Invalid(format!(
            "indices element out of data bounds, idx={bad} must be within the inclusive range [{},{}]",
            -limit,
            limit - 1
        )));
    }
    if dims.is_empty() {
        return Err(KernelError::Invalid(
            "ScatterElements op: input tensor must have at least one dimension".into(),
        ));
    }
    let mut strides = vec![1usize; dims.len()];
    for i in (1..dims.len()).rev() {
        strides[i - 1] = strides[i] * dims[i];
    }
    Ok(values
        .iter()
        .enumerate()
        .map(|(flat, &index)| {
            let (mut remain, mut offset) = (flat, 0);
            for d in (0..index_dims.len()).rev() {
                let coordinate = remain % index_dims[d];
                remain /= index_dims[d];
                let coordinate = if d == axis {
                    (if index < 0 { index + limit } else { index }) as usize
                } else {
                    coordinate
                };
                offset += coordinate * strides[d];
            }
            offset
        })
        .collect())
}

impl OpKernel for ScatterElements {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let data = ctx.required_input(0)?;
        let indices = ctx.required_input(1)?;
        let updates = ctx.required_input(2)?;
        let axis = handle_negative_axis(self.axis, data.shape().dims().len())?;
        let places = scatter_places(data, indices, updates, axis)?;
        let output = ctx.required_output(0, *data.shape())?;
        layout_copy(data, output)?;
        with_element!(data.dtype(), E => apply::<E>(
            output.as_mut_slice::<E>()?,
            updates.as_slice::<E>()?,
            &places,
            self.reduction,
            "ScatterElements",
        ))
    }
}

fn create_scatter_elements(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ScatterElements {
        axis: info.attr_int_or("axis", 0)?,
        reduction: Reduction::parse(info)?,
    }))
}

/// The kernel of ScatterND: its attribute `reduction`.
struct ScatterNd {
    reduction: Reduction,
}

/// The original's `ScatterND::ValidateShapes`.
pub(super) fn validate_scatter_nd(
    dims: &[usize],
    index_dims: &[usize],
    update_dims: &[usize],
) -> Result<(), KernelError> {
    if dims.is_empty() || index_dims.is_empty() {
        return Err(KernelError::Invalid(format!(
            "input tensor and indices tensor must have rank larger than 0. input shape: {}, indices shape: {}",
            shape_text(dims),
            shape_text(index_dims)
        )));
    }
    let last = index_dims[index_dims.len() - 1];
    if last > dims.len() {
        return Err(KernelError::Invalid(
            "last dimension of indices must not be larger than rank of input tensor".into(),
        ));
    }
    let leading = &index_dims[..index_dims.len() - 1];
    // The original's check of 1.31.1: an index into a dimension of size 0 can never be valid.
    if leading.iter().product::<usize>() > 0 && dims[..last].contains(&0) {
        return Err(KernelError::Invalid(
            "indices must be empty when an indexed data dimension has size 0".into(),
        ));
    }
    let valid = update_dims.len() + last == dims.len() + index_dims.len() - 1
        && update_dims.get(..leading.len()) == Some(leading)
        && update_dims.get(leading.len()..) == Some(&dims[last..]);
    if !valid {
        return Err(KernelError::Invalid(format!(
            "updates tensor should have shape equal to indices.shape[:-1] + data.shape[indices.shape[-1]:]. updates \
             shape: {}, indices shape: {}, data shape: {}",
            shape_text(update_dims),
            shape_text(index_dims),
            shape_text(dims)
        )));
    }
    Ok(())
}

impl OpKernel for ScatterNd {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let data = ctx.required_input(0)?;
        let indices = ctx.required_input(1)?;
        let updates = ctx.required_input(2)?;
        let (dims, index_dims) = (data.shape().dims(), indices.shape().dims());
        validate_scatter_nd(dims, index_dims, updates.shape().dims())?;
        let last = index_dims[index_dims.len() - 1];
        let run: usize = dims[last..].iter().product();
        let mut strides = vec![1usize; dims.len()];
        for i in (1..dims.len()).rev() {
            strides[i - 1] = strides[i] * dims[i];
        }
        let parallel = ctx.parallel();
        let output = ctx.required_output(0, *data.shape())?;
        layout_copy(data, output)?;
        // As the original of 1.31.1: one update per row of the indices, also when a row is empty (an index depth of
        // 0 updates the whole tensor), and nothing to do when either count is 0.
        let count: usize = index_dims[..index_dims.len() - 1].iter().product();
        if run == 0 || count == 0 {
            return Ok(());
        }
        let values = indices_of(indices)?;
        let places: Vec<usize> = if last == 0 {
            vec![0; count]
        } else {
            values
                .chunks(last)
                .map(|row| {
                    row.iter().enumerate().try_fold(0usize, |offset, (j, &index)| {
                        let limit = dims[j] as i64;
                        if index >= limit || index < -limit {
                            return Err(KernelError::Invalid(format!(
                                "invalid indice found, indice = {index}"
                            )));
                        }
                        Ok(offset
                            + (if index < 0 { index + limit } else { index }) as usize * strides[j])
                    })
                })
                .collect::<Result<_, _>>()?
        };
        with_element!(data.dtype(), E => apply_slices_threaded::<E>(
            parallel,
            output.as_mut_slice::<E>()?,
            updates.as_slice::<E>()?,
            &places,
            run,
            self.reduction,
        ))
    }
}

fn create_scatter_nd(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ScatterNd { reduction: Reduction::parse(info)? }))
}

/// The kernel of TensorScatter: its attributes `axis` and `mode`.
struct TensorScatter {
    axis: i64,
    circular: bool,
}

/// The original's `ORT_ENFORCE` of TensorScatter: `message` unless `holds`.
fn enforce(holds: bool, message: impl FnOnce() -> String) -> Result<(), KernelError> {
    if holds { Ok(()) } else { Err(KernelError::Invalid(message())) }
}

impl OpKernel for TensorScatter {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let cache = ctx.required_input(0)?;
        let update = ctx.required_input(1)?;
        let write_indices = ctx.input(2);
        let (dims, update_dims) = (cache.shape().dims(), update.shape().dims());
        let ndim = dims.len() as i64;
        enforce(ndim >= 2, || "TensorScatter: past_cache must have at least 2 dimensions".into())?;
        enforce(update_dims.len() == dims.len(), || {
            "TensorScatter: past_cache and update must have the same number of dimensions".into()
        })?;
        let axis = if self.axis < 0 { self.axis + ndim } else { self.axis };
        enforce(axis > 0 && axis < ndim, || {
            format!("TensorScatter: axis must be in [1, ndim-1] after normalization, got {axis}")
        })?;
        let axis = axis as usize;
        let (max_len, len) = (dims[axis], update_dims[axis]);
        enforce(len <= max_len, || {
            format!(
                "TensorScatter: update sequence_length ({len}) exceeds max_sequence_length ({max_len})"
            )
        })?;
        for d in (0..dims.len()).filter(|&d| d != axis) {
            enforce(dims[d] == update_dims[d], || {
                format!(
                    "TensorScatter: shape mismatch in dimension {d}: past_cache={} vs update={}",
                    dims[d], update_dims[d]
                )
            })?;
        }
        // As the original of 1.31.1, every write index is checked before anything is written, also when the prefix or
        // the update is empty, and no vector of the batch size is built without them.
        let positions: &[i64] = match write_indices {
            Some(w) => {
                enforce(w.shape().dims() == [dims[0]], || {
                    "TensorScatter: write_indices must have shape [batch_size]".into()
                })?;
                w.as_slice::<i64>()?
            }
            None => &[],
        };
        for (batch, &wi) in positions.iter().enumerate() {
            enforce(wi >= 0, || {
                format!("TensorScatter: write_indices[{batch}] = {wi} is negative")
            })?;
            // `wi` is not negative and `max_len - len` does not underflow (`len <= max_len` above).
            enforce(self.circular || wi as u64 <= (max_len - len) as u64, || {
                format!(
                    "TensorScatter linear mode: write_indices[{batch}] + sequence_length ({wi} + {len}) exceeds \
                     max_sequence_length ({max_len})"
                )
            })?;
        }
        let output = ctx.required_output(0, *cache.shape())?;
        layout_copy(cache, output)?;
        if len == 0 {
            return Ok(());
        }
        let prefix: usize = dims[..axis].iter().product();
        let suffix: usize = dims[axis + 1..].iter().product();
        let per_batch: usize = dims[1..axis].iter().product();
        let mut runs = Vec::with_capacity(prefix * len);
        for p in 0..prefix {
            let batch = p / per_batch.max(1);
            // Checked above: not negative, and within the cache in linear mode.
            let wi = positions.get(batch).map_or(0, |&wi| wi as usize);
            // In circular mode the start wraps first, so no sum below passes `2 * max_len`.
            let start = if self.circular { wi % max_len } else { wi };
            for s in 0..len {
                let position = if self.circular { (start + s) % max_len } else { start + s };
                runs.push(((p * max_len + position) * suffix, (p * len + s) * suffix));
            }
        }
        with_element!(cache.dtype(), E => {
            let src = update.as_slice::<E>()?;
            let dst = output.as_mut_slice::<E>()?;
            for &(to, from) in &runs {
                dst[to..to + suffix].copy_from_slice(&src[from..from + suffix]);
            }
            Ok(())
        })
    }
}

fn create_tensor_scatter(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let mode = info.attr_string_or("mode", b"linear")?;
    if mode != b"linear" && mode != b"circular" {
        return Err(KernelError::Invalid(format!(
            "TensorScatter: mode must be 'linear' or 'circular', got '{}'",
            String::from_utf8_lossy(mode)
        )));
    }
    Ok(Box::new(TensorScatter {
        axis: info.attr_int_or("axis", -2)?,
        circular: mode == b"circular",
    }))
}

/// Registers the kernels of the scatters.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let typed: &[(&str, &[DataType])] = &[(T, &DataType::ALL), (TIND, INDEX_TYPES)];
    for &range in SCATTER_RANGES {
        registry.register(def("Scatter", range, typed), create_scatter_elements)?;
    }
    for &range in SCATTER_ELEMENTS_RANGES {
        registry.register(def("ScatterElements", range, typed), create_scatter_elements)?;
    }
    for &range in SCATTER_ND_RANGES {
        registry.register(def("ScatterND", range, &[(T, &DataType::ALL)]), create_scatter_nd)?;
    }
    for &range in TENSOR_SCATTER_RANGES {
        registry
            .register(def("TensorScatter", range, &[(T, &DataType::ALL)]), create_tensor_scatter)?;
    }
    Ok(())
}
