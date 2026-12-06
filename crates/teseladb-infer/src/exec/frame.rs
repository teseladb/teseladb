// Origin: d56914ebb7ff8c013c444ce554ed6734f6d681236129e81979c88af391edd871
// Origin: b52c6768a84ca66bdc927e3f611a10204e4f94dd75bc784a69153e908fc1035a
//! The execution frame (026 FR-123, `contracts/graph-runtime.md`, «Ejecución»), from the original's
//! `ExecutionFrame` (`execution_frame.cc`): the values of one run of a graph, by their index in the graph.
//!
//! A value is the caller's input or a constant of the prepared model, which the frame reads where it lies and never
//! copies (the original's feeds and initializers), or a tensor a node computed, which the frame owns: its buffer is
//! reserved from the memory of the job ([`ExecutionFrame::allocate`], the original's
//! `AllocateMLValueTensorSelfOwnBuffer`) and given back when the value dies ([`ExecutionFrame::release`], the
//! original's `ReleaseMLValue`). The original also lets a value take the buffer of a dead one of the same size; here a
//! dead value gives its bytes back before the next is reserved, so the memory of the job follows the same pattern.

use crate::tensor::{DataType, JobMemory, Tensor, TensorError, TensorShape};

/// One value of the frame.
#[derive(Debug)]
enum Slot<'f> {
    /// Not computed yet, or dead.
    Empty,
    /// The caller's input or a constant of the model.
    Borrowed(&'f Tensor<'f>),
    /// Computed by a node, reserved from the memory of the job.
    Owned(Tensor<'static>),
}

/// The values of one run of a graph.
#[derive(Debug)]
pub struct ExecutionFrame<'f> {
    slots: Vec<Slot<'f>>,
}

impl<'f> ExecutionFrame<'f> {
    /// A frame for a graph of `values` values, all empty.
    #[must_use]
    pub fn new(values: usize) -> ExecutionFrame<'f> {
        ExecutionFrame { slots: (0..values).map(|_| Slot::Empty).collect() }
    }

    /// Sets value `v` to `tensor`, an input of the caller or a constant of the model, read where it lies. A value past
    /// the frame is ignored.
    pub fn feed(&mut self, v: u32, tensor: &'f Tensor<'f>) {
        if let Some(slot) = self.slots.get_mut(v as usize) {
            *slot = Slot::Borrowed(tensor);
        }
    }

    /// Value `v`, `None` while it is empty.
    #[must_use]
    pub fn value(&self, v: u32) -> Option<&Tensor<'f>> {
        match self.slots.get(v as usize)? {
            Slot::Empty => None,
            Slot::Borrowed(t) => Some(t),
            Slot::Owned(t) => Some(t),
        }
    }

    /// Whether the frame owns value `v`: a node computed it.
    #[must_use]
    pub fn owns(&self, v: u32) -> bool {
        matches!(self.slots.get(v as usize), Some(Slot::Owned(_)))
    }

    /// Value `v` as a tensor of zeros of `dtype` and `shape`, reserved from `memory`; a value it held before is given
    /// back first.
    ///
    /// # Errors
    ///
    /// Those of [`Tensor::zeroed`], [`TensorError::IndexOutOfRange`] for a value past the frame; nothing is reserved
    /// then.
    pub fn allocate(
        &mut self,
        v: u32,
        dtype: DataType,
        shape: TensorShape,
        memory: &mut JobMemory,
    ) -> Result<&mut Tensor<'static>, TensorError> {
        let len = self.slots.len();
        if v as usize >= len {
            return Err(TensorError::IndexOutOfRange { index: v as usize, len });
        }
        self.release(v, memory);
        let tensor = Tensor::zeroed(dtype, shape, memory)?;
        self.slots[v as usize] = Slot::Owned(tensor);
        match &mut self.slots[v as usize] {
            Slot::Owned(t) => Ok(t),
            Slot::Empty | Slot::Borrowed(_) => unreachable!("the slot was just set"),
        }
    }

    /// Sets value `v` to `tensor`, which a node computed and reserved from the memory of the job; a value it held
    /// before is given back to `memory` first. A value past the frame gives `tensor` back.
    pub fn set_computed(&mut self, v: u32, tensor: Tensor<'static>, memory: &mut JobMemory) {
        if (v as usize) < self.slots.len() {
            self.release(v, memory);
            self.slots[v as usize] = Slot::Owned(tensor);
        } else {
            tensor.release(memory);
        }
    }

    /// Takes value `v` out of the frame: a computed tensor as it is, still reserved, and a borrowed one as a copy
    /// reserved from `memory`, as the original copies an initializer that is an output of the graph.
    ///
    /// # Errors
    ///
    /// Those of [`Tensor::from_vec`] for the copy; `Ok(None)` for an empty value.
    pub fn take(
        &mut self,
        v: u32,
        memory: &mut JobMemory,
    ) -> Result<Option<Tensor<'static>>, TensorError> {
        let Some(slot) = self.slots.get_mut(v as usize) else { return Ok(None) };
        match std::mem::replace(slot, Slot::Empty) {
            Slot::Empty => Ok(None),
            Slot::Owned(t) => Ok(Some(t)),
            Slot::Borrowed(t) => {
                *slot = Slot::Borrowed(t);
                copy_tensor(t, memory).map(Some)
            }
        }
    }

    /// Empties value `v`, giving its buffer back to `memory` when the frame owns it.
    pub fn release(&mut self, v: u32, memory: &mut JobMemory) {
        if let Some(slot) = self.slots.get_mut(v as usize)
            && let Slot::Owned(t) = std::mem::replace(slot, Slot::Empty)
        {
            t.release(memory);
        }
    }

    /// Empties every value, giving back every buffer the frame owns.
    pub fn release_all(&mut self, memory: &mut JobMemory) {
        for v in 0..self.slots.len() {
            self.release(v as u32, memory);
        }
    }
}

/// A copy of `t` reserved from `memory`.
///
/// # Errors
///
/// Those of [`Tensor::from_vec`].
pub(crate) fn copy_tensor(
    t: &Tensor<'_>,
    memory: &mut JobMemory,
) -> Result<Tensor<'static>, TensorError> {
    fn typed<T: crate::tensor::Element>(
        t: &Tensor<'_>,
        memory: &mut JobMemory,
    ) -> Result<Tensor<'static>, TensorError> {
        Tensor::from_vec(*t.shape(), t.as_slice::<T>()?.to_vec(), memory)
    }
    match t.dtype() {
        DataType::Bool => typed::<bool>(t, memory),
        DataType::I8 => typed::<i8>(t, memory),
        DataType::U8 => typed::<u8>(t, memory),
        DataType::I16 => typed::<i16>(t, memory),
        DataType::U16 => typed::<u16>(t, memory),
        DataType::I32 => typed::<i32>(t, memory),
        DataType::U32 => typed::<u32>(t, memory),
        DataType::I64 => typed::<i64>(t, memory),
        DataType::U64 => typed::<u64>(t, memory),
        DataType::F32 => typed::<f32>(t, memory),
        DataType::F64 => typed::<f64>(t, memory),
    }
}
