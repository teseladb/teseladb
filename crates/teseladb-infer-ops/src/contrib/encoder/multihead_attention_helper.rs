// Origin: da3793cac154c97e56dd906eae91a10c79dc99f16b910fadba975d9123a4142c
//! The checks of the inputs of the attention operators, from the original's `multihead_attention_helper.h`.

use teseladb_infer::exec::KernelError;

fn invalid(message: String) -> KernelError {
    KernelError::Invalid(message)
}

/// The original's `CheckAttentionBias`: `attention_bias` of shape `(B or 1, N or 1, S, T)`.
pub(super) fn check_attention_bias(
    dims: &[usize],
    batch_size: usize,
    num_heads: usize,
    sequence_length: usize,
    total_sequence_length: usize,
) -> Result<(), KernelError> {
    if dims.len() != 4 {
        return Err(invalid(format!(
            "Input 'attention_bias' is expected to have 4 dimensions, got {}",
            dims.len()
        )));
    }
    if dims[0] != batch_size && dims[0] != 1 {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 0 should be batch_size or 1, got {}",
            dims[0]
        )));
    }
    if dims[1] != num_heads && dims[1] != 1 {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 1 should be same as number of heads or 1, got {}",
            dims[1]
        )));
    }
    if dims[2] != sequence_length {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 2 should be same as sequence_length, got {}",
            dims[2]
        )));
    }
    if dims[3] != total_sequence_length {
        return Err(invalid(format!(
            "Input 'attention_bias' dimension 3 should be same as total_sequence_length, got {}",
            dims[3]
        )));
    }
    Ok(())
}
