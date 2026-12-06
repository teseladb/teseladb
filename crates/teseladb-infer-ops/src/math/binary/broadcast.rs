// Origin: 35670b19eeb3e1ede29b6b4e3519f4316df38725fcd466175314951a0df94332
//! The walk of the elements of a broadcast (026 T240, FR-117), as the original's broadcast helper walks them: the
//! output has the broadcast shape of the inputs, and each output element takes the element of each input at the
//! output's place, an input repeating along each axis where it has size 1 or no axis. The original splits the walk
//! in spans of the output that each input reads as a scalar or as a run of elements; here each element of the output
//! carries the offset of the element it reads in each input, and an input of one element, or of the output's shape,
//! is read without the walk.
//!
//! The work is split over the job's threads as the original's `UntypedBroadcastTwo` with a cost per element splits it
//! ([`Split::of_two`], `math/element_wise_ops.cc:2353-2400`, `element_wise_ops.h:971-1003`); each block starts its
//! walk at its first element. The operators the original broadcasts without its thread pool walk on the calling
//! thread.

use teseladb_infer::exec::parallel::{TensorOpCost, try_parallel_for};
use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer::tensor::TensorShape;
use teseladb_infer::tensor::broadcast::{BroadcastError, broadcast_all, broadcast_strides};

/// How the broadcast of two inputs splits over the job's threads: units of `unit` output elements of `cost` each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Split {
    /// Output elements of a unit: 1 when the whole output is one span, the span otherwise.
    pub(crate) unit: usize,
    /// The cost of a unit.
    pub(crate) cost: TensorOpCost,
}

impl Split {
    /// The split of the original's `UntypedBroadcastTwo(context, funcs, unit_cost)` for inputs of shapes `a` and `b`
    /// and elements of `sizes` bytes (input 0, input 1, output): with the output one span, `TryParallelFor` over its
    /// elements of cost `{max(size 0, size 1), output size, unit_cost}`; otherwise over its spans, of cost
    /// `{size 0 * span, output size * span, unit_cost * span}`.
    pub(crate) fn of_two(
        a: &[usize],
        b: &[usize],
        sizes: (usize, usize, usize),
        unit_cost: f64,
    ) -> Split {
        let output: usize = broadcast_dims(a, b).iter().product();
        let span = span_size(a, b);
        let (in0, in1, out) = (sizes.0 as f64, sizes.1 as f64, sizes.2 as f64);
        if span == output {
            return Split {
                unit: 1,
                cost: TensorOpCost {
                    bytes_loaded: in0.max(in1),
                    bytes_stored: out,
                    compute_cycles: unit_cost,
                },
            };
        }
        let s = span as f64;
        Split {
            unit: span.max(1),
            cost: TensorOpCost {
                bytes_loaded: in0 * s,
                bytes_stored: out * s,
                compute_cycles: unit_cost * s,
            },
        }
    }
}

/// The dimensions of the broadcast of `a` and `b`, aligned at their last axes; an axis of 0 against 1 gives 0.
fn broadcast_dims(a: &[usize], b: &[usize]) -> Vec<usize> {
    let rank = a.len().max(b.len());
    (0..rank)
        .map(|i| {
            let x = if i + a.len() >= rank { a[i + a.len() - rank] } else { 1 };
            let y = if i + b.len() >= rank { b[i + b.len() - rank] } else { 1 };
            if x.min(y) == 0 { 0 } else { x.max(y) }
        })
        .collect()
}

/// The first count of one input's walk in the original's `BroadcastIterator`: the output elements from the last axis
/// on while the input keeps advancing, or keeps repeating, as on its first axis.
struct FirstCount {
    count: usize,
    advancing: bool,
    closed: bool,
}

impl FirstCount {
    /// `Init(axis, largest)`.
    fn init(axis: usize, largest: usize) -> FirstCount {
        FirstCount { count: largest, advancing: axis > 1, closed: false }
    }

    /// `Append(axis, largest)`: an input that starts or stops repeating closes the first count.
    fn append(&mut self, axis: usize, largest: usize) {
        let advancing = axis > 1;
        if advancing != self.advancing {
            self.advancing = advancing;
            self.closed = true;
        }
        if !self.closed {
            self.count *= largest;
        }
    }
}

/// The span of the original's `Broadcaster` (`math/element_wise_ops.h:619-722`): the lesser of the first counts of
/// the walks of `a` and `b`, built from their last axes as its constructor builds them.
pub(crate) fn span_size(a: &[usize], b: &[usize]) -> usize {
    let (min, max) = (a.len().min(b.len()), a.len().max(b.len()));
    let at = |shape: &[usize], index: usize| shape[shape.len() - 1 - index];
    let mut index = 0;
    let (mut first, mut second);
    if min == 0 {
        (first, second) = match (a.is_empty(), b.is_empty()) {
            (true, true) => (FirstCount::init(1, 1), FirstCount::init(1, 1)),
            (true, false) => {
                let axis = at(b, 0);
                (FirstCount::init(1, axis), FirstCount::init(axis, axis))
            }
            (false, _) => {
                let axis = at(a, 0);
                (FirstCount::init(axis, axis), FirstCount::init(1, axis))
            }
        };
        index = 1;
    } else {
        loop {
            let (x, y) = (at(a, index), at(b, index));
            let dim = if x.min(y) == 0 { 0 } else { x.max(y) };
            if dim <= 1 && index + 1 < min {
                index += 1;
                continue;
            }
            (first, second) = (FirstCount::init(x, dim), FirstCount::init(y, dim));
            index += 1;
            break;
        }
    }
    for i in index..min {
        let (x, y) = (at(a, i), at(b, i));
        if x.max(y) == 1 {
            continue;
        }
        let dim = if x.min(y) == 0 { 0 } else { x.max(y) };
        first.append(x, dim);
        second.append(y, dim);
    }
    for i in index.max(min)..max {
        if max == b.len() {
            let axis = at(b, i);
            first.append(1, axis);
            second.append(axis, axis);
        } else {
            let axis = at(a, i);
            first.append(axis, axis);
            second.append(1, axis);
        }
    }
    first.count.min(second.count)
}

/// How the output's elements map to those of the inputs.
pub(crate) struct Layout {
    /// The output's shape.
    shape: TensorShape,
    /// The dimensions of the output.
    dims: Vec<usize>,
    /// For each input, the step in its elements of each axis of the output (0 where it repeats).
    strides: Vec<Vec<usize>>,
    /// Whether each input is read without the walk: of one element (`Some(true)`), of the output's shape
    /// (`Some(false)`), or with the walk (`None`). The walk is skipped when every input is read so.
    direct: Vec<Option<bool>>,
}

/// The error of shapes that do not broadcast.
pub(crate) fn broadcast_error(e: BroadcastError) -> KernelError {
    KernelError::Invalid(e.to_string())
}

impl Layout {
    /// The layout of the broadcast of `inputs`.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] for shapes that do not broadcast.
    pub(crate) fn new(inputs: &[TensorShape]) -> Result<Layout, KernelError> {
        let shape = broadcast_all(inputs).map_err(broadcast_error)?;
        Layout::with_shape(shape, inputs)
    }

    /// The layout of `inputs` read in an output of `shape`, which they all broadcast to.
    ///
    /// # Errors
    ///
    /// [`KernelError::Invalid`] for an input that does not broadcast to `shape`.
    pub(crate) fn with_shape(
        shape: TensorShape,
        inputs: &[TensorShape],
    ) -> Result<Layout, KernelError> {
        let strides = inputs
            .iter()
            .map(|input| broadcast_strides(input, &shape))
            .collect::<Result<Vec<_>, _>>()
            .map_err(broadcast_error)?;
        let size = shape.size().map_err(|e| broadcast_error(e.into()))?;
        let direct = inputs
            .iter()
            .map(|input| match input.size() {
                Ok(1) => Some(true),
                Ok(n) if n == size => Some(false),
                _ => None,
            })
            .collect();
        Ok(Layout { shape, dims: shape.dims().to_vec(), strides, direct })
    }

    /// The output's shape.
    pub(crate) fn shape(&self) -> TensorShape {
        self.shape
    }

    /// Writes into `out` `f` of the offsets in each input of each output element, on the calling thread, or over the
    /// job's threads by `split`.
    pub(crate) fn fill<O: Send>(
        &self,
        parallel: &dyn Parallel,
        split: Option<&Split>,
        out: &mut [O],
        f: &(dyn Fn(&[usize]) -> O + Sync),
    ) {
        let Some(split) = split else {
            self.walk(out, 0, f);
            return;
        };
        try_parallel_for(parallel, out, split.unit, &split.cost, |units, chunk| {
            self.walk(chunk, units.start * split.unit, f);
        });
    }

    /// Writes the output elements from `start` on into `out`.
    fn walk<O>(&self, out: &mut [O], start: usize, f: &(dyn Fn(&[usize]) -> O + Sync)) {
        if out.is_empty() {
            return;
        }
        let mut offsets = vec![0usize; self.strides.len()];
        if let Some(direct) = self.direct.iter().copied().collect::<Option<Vec<bool>>>() {
            for (i, o) in out.iter_mut().enumerate() {
                for (offset, &scalar) in offsets.iter_mut().zip(&direct) {
                    *offset = if scalar { 0 } else { start + i };
                }
                *o = f(&offsets);
            }
            return;
        }
        let rank = self.dims.len();
        let mut index = vec![0usize; rank];
        let mut rest = start;
        for axis in (0..rank).rev() {
            index[axis] = rest % self.dims[axis];
            rest /= self.dims[axis];
        }
        for (offset, strides) in offsets.iter_mut().zip(&self.strides) {
            *offset = index.iter().zip(strides).map(|(i, s)| i * s).sum();
        }
        for o in out.iter_mut() {
            *o = f(&offsets);
            self.step(&mut index, &mut offsets);
        }
    }

    /// Moves `index` to the next output element and `offsets` with it.
    fn step(&self, index: &mut [usize], offsets: &mut [usize]) {
        for axis in (0..self.dims.len()).rev() {
            index[axis] += 1;
            for (offset, strides) in offsets.iter_mut().zip(&self.strides) {
                *offset += strides[axis];
            }
            if index[axis] < self.dims[axis] {
                return;
            }
            for (offset, strides) in offsets.iter_mut().zip(&self.strides) {
                *offset -= strides[axis] * self.dims[axis];
            }
            index[axis] = 0;
        }
    }
}
