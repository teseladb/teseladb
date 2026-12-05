// Origin: 35670b19eeb3e1ede29b6b4e3519f4316df38725fcd466175314951a0df94332
//! The walk of the elements of a broadcast (026 T240, FR-117), as the original's broadcast helper walks them: the
//! output has the broadcast shape of the inputs, and each output element takes the element of each input at the
//! output's place, an input repeating along each axis where it has size 1 or no axis. The original splits the walk
//! in spans of the output that each input reads as a scalar or as a run of elements; here each element of the output
//! carries the offset of the element it reads in each input, and an input of one element, or of the output's shape,
//! is read without the walk.
//!
//! The work is split over the job's threads in stretches of [`ELEMENTS_PER_TASK`] output elements, as the unary
//! family splits its own; each stretch starts its walk at its first element.

use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer::tensor::TensorShape;
use teseladb_infer::tensor::broadcast::{BroadcastError, broadcast_all, broadcast_strides};

use crate::math::unary::ELEMENTS_PER_TASK;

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

    /// Writes into `out` `f` of the offsets in each input of each output element, over the job's threads.
    pub(crate) fn fill<O: Send>(
        &self,
        parallel: &dyn Parallel,
        out: &mut [O],
        f: &(dyn Fn(&[usize]) -> O + Sync),
    ) {
        if parallel.degree_of_parallelism() <= 1 || out.len() <= ELEMENTS_PER_TASK {
            self.walk(out, 0, f);
            return;
        }
        let mut tasks: Vec<_> = out
            .chunks_mut(ELEMENTS_PER_TASK)
            .enumerate()
            .map(|(i, chunk)| move || self.walk(chunk, i * ELEMENTS_PER_TASK, f))
            .collect();
        let mut refs: Vec<&mut (dyn FnMut() + Send)> =
            tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
        parallel.run(&mut refs);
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
