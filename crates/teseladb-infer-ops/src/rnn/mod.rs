//! Recurrent operators (026 FR-117), from the original's kernels on the CPU (`core/providers/cpu/rnn`).
//!
//! - [`simple_rnn`], RNN;
//! - [`gru`], GRU;
//! - [`lstm`], LSTM;
//! - [`helpers`], [`deepcpu`] and [`activation`], what the three share: the checks of the inputs, the activations
//!   and the gate functions.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

pub mod activation;
pub mod deepcpu;
pub mod gru;
pub mod helpers;
pub mod lstm;
pub mod simple_rnn;

/// Registers the kernels of the recurrent operators.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    simple_rnn::register(registry)?;
    gru::register(registry)?;
    lstm::register(registry)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
