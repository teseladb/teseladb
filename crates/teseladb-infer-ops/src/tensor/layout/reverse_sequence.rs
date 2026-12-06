// Origin: a898150b8c559e435f349d29ed7a28ceab0316da6e11e26e4e9bf0a4c7d5019e
// Origin: 559473db328966ff6ca0398e6316996ccb756c01f5085331ebf6886bbccbf20e
//! ReverseSequence (026 T244, FR-117), from the original's kernel on the CPU (`reverse_sequence` of
//! `core/providers/cpu/tensor`): for each batch `b`, the first `sequence_lens[b]` steps of its sequence in reverse
//! order and the rest as they are. `time_axis` (0 by default) and `batch_axis` (1 by default) are the first two
//! dimensions, one each; the elements of the dimensions after them move together.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};

use super::{T, def};

/// The kernel of ReverseSequence: whether the time axis is the first.
struct ReverseSequence {
    time_major: bool,
}

fn create_reverse_sequence(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let batch_axis = info.attr_int_or("batch_axis", 1)?;
    let time_axis = info.attr_int_or("time_axis", 0)?;
    if !(0..2).contains(&batch_axis) {
        return Err(KernelError::Invalid(format!(
            "Invalid batch_axis of {batch_axis}. Must be 0 or 1"
        )));
    }
    if !(0..2).contains(&time_axis) {
        return Err(KernelError::Invalid(format!(
            "Invalid time_axis of {time_axis}. Must be 0 or 1"
        )));
    }
    if batch_axis == time_axis {
        return Err(KernelError::Invalid(format!(
            "time_axis and batch_axis must have different values but both are {time_axis}"
        )));
    }
    Ok(Box::new(ReverseSequence { time_major: time_axis == 0 }))
}

/// The layout of the input: its sizes and where step `seq` of batch `batch` starts.
struct Layout {
    time_major: bool,
    max_seq_len: usize,
    batch_size: usize,
    input_size: usize,
}

impl Layout {
    fn offset(&self, batch: usize, seq: usize) -> usize {
        if self.time_major {
            (seq * self.batch_size + batch) * self.input_size
        } else {
            (batch * self.max_seq_len + seq) * self.input_size
        }
    }
}

/// `x` into `y` with the first `lens[b]` steps of each batch `b` reversed.
fn reverse<E: Element>(
    x: &Tensor<'_>,
    y: &mut Tensor<'static>,
    layout: &Layout,
    lens: &[usize],
) -> Result<(), KernelError> {
    let (x, y) = (x.as_slice::<E>()?, y.as_mut_slice::<E>()?);
    let n = layout.input_size;
    for (batch, &len) in lens.iter().enumerate() {
        for seq in 0..layout.max_seq_len {
            let target = if seq < len { len - seq - 1 } else { seq };
            let (from, to) = (layout.offset(batch, seq), layout.offset(batch, target));
            y[to..to + n].copy_from_slice(&x[from..from + n]);
        }
    }
    Ok(())
}

impl OpKernel for ReverseSequence {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let dims = x.shape().dims().to_vec();
        if dims.len() < 2 {
            return Err(KernelError::Invalid(format!(
                "ReverseSequence: the input has rank {}, at least 2 expected",
                dims.len()
            )));
        }
        let (batch_size, max_seq_len) =
            if self.time_major { (dims[1], dims[0]) } else { (dims[0], dims[1]) };
        let lens = ctx.required_input(1)?;
        let len_dims = lens.shape().dims();
        if len_dims.len() != 1 || len_dims[0] != batch_size {
            let got: Vec<String> = len_dims.iter().map(ToString::to_string).collect();
            return Err(KernelError::Invalid(format!(
                "sequence_lens shape must be {{batch_size}}. Got:{{{}}}. batch_size={batch_size}",
                got.join(",")
            )));
        }
        let lens: Vec<usize> = lens
            .as_slice::<i64>()?
            .iter()
            .map(|&len| {
                usize::try_from(len).ok().filter(|&l| l <= max_seq_len).ok_or_else(|| {
                    KernelError::Invalid(format!(
                        "Invalid sequence length: {len}. Value must be in range [0,{max_seq_len}]"
                    ))
                })
            })
            .collect::<Result<_, _>>()?;
        let layout = Layout {
            time_major: self.time_major,
            max_seq_len,
            batch_size,
            input_size: dims[2..].iter().product(),
        };
        let dtype = x.dtype();
        let y = ctx.required_output(0, *x.shape())?;
        with_element!(dtype, E => reverse::<E>(x, y, &layout, &lens))
    }
}

/// Registers the kernel of ReverseSequence.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let def = def("ReverseSequence", (10, None), &[(T, &DataType::ALL)]);
    registry.register(def, create_reverse_sequence)
}
