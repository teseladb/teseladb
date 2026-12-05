//! The schemas of the standard domain (026 FR-117), by the format's families, in the opsets 7 to 26 and only with the
//! operators of `import/runtime-ops.tsv`; `experimental` holds the experimental operators the original registers in
//! the standard domain.

mod controlflow;
mod experimental;
mod generator;
mod logical;
pub(crate) mod math;
pub(crate) mod nn;
mod quantization;
mod reduction;
pub(crate) mod rnn;
pub(crate) mod tensor;

use super::Registered;

/// Every schema of the domain with its functions.
pub(crate) fn all() -> Vec<Registered> {
    [
        controlflow::all(),
        experimental::all(),
        generator::all(),
        logical::all(),
        math::all(),
        nn::all(),
        quantization::all(),
        reduction::all(),
        rnn::all(),
        tensor::all(),
    ]
    .concat()
}
