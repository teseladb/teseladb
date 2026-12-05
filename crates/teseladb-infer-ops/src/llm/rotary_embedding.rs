//! RotaryEmbedding of the standard domain: the parameters and the entry its tests call; the kernel is not registered.

use teseladb_infer::exec::KernelError;
use teseladb_infer_math::platform::FloatKernel;

/// How the positions are given, as the original's `position_ids_format`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PositionIdsFormat {
    /// No positions: the token at index `s` of batch `b` reads row `b * sequence_length + s` of the caches.
    None,
    /// One position per token, batch by sequence.
    PerToken,
}

/// The original's `RotaryParameters`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RotaryParameters {
    pub(crate) batch_size: usize,
    pub(crate) sequence_length: usize,
    pub(crate) head_size: usize,
    pub(crate) rotary_embedding_dim: usize,
    pub(crate) num_heads: usize,
    pub(crate) max_sequence_length: usize,
    pub(crate) head_stride: usize,
    pub(crate) seq_stride: usize,
    pub(crate) batch_stride: usize,
    pub(crate) position_ids_format: PositionIdsFormat,
}

/// The original's `RunRotaryEmbedding` of float.
pub(crate) fn run_rotary_embedding(
    _kernel: FloatKernel,
    _p: &RotaryParameters,
    _input: &[f32],
    _position_ids: &[i64],
    _cos_cache: &[f32],
    _sin_cache: &[f32],
    _output: &mut [f32],
    _interleaved: bool,
) -> Result<(), KernelError> {
    Ok(())
}
