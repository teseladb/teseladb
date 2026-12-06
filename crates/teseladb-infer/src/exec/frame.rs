//! The execution frame (026 FR-123): a stub until T276.

use crate::tensor::{DataType, JobMemory, Tensor, TensorError, TensorShape};

/// The values of one run of a graph.
pub struct ExecutionFrame<'f> {
    fed: Vec<Option<&'f Tensor<'f>>>,
}

impl<'f> ExecutionFrame<'f> {
    /// A frame of `values` values.
    #[must_use]
    pub fn new(values: usize) -> ExecutionFrame<'f> {
        ExecutionFrame { fed: vec![None; values] }
    }

    /// Feeds value `v`.
    pub fn feed(&mut self, _v: u32, _tensor: &'f Tensor<'f>) {}

    /// Value `v`.
    #[must_use]
    pub fn value(&self, v: u32) -> Option<&Tensor<'f>> {
        self.fed.get(v as usize).copied().flatten()
    }

    /// Whether the frame owns value `v`.
    #[must_use]
    pub fn owns(&self, _v: u32) -> bool {
        false
    }

    /// Reserves value `v`.
    ///
    /// # Errors
    ///
    /// Always, so far.
    pub fn allocate(
        &mut self,
        _v: u32,
        _dtype: DataType,
        _shape: TensorShape,
        _memory: &mut JobMemory,
    ) -> Result<&mut Tensor<'static>, TensorError> {
        Err(TensorError::Overflow)
    }

    /// Releases value `v`.
    pub fn release(&mut self, _v: u32, _memory: &mut JobMemory) {}
}
