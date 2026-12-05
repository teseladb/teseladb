//! The schemas of the original's own domain (026 FR-117), by the original's files, only with the operators of
//! `import/runtime-ops.tsv`. `general` holds those of its general file, and the two schemas the original declares there
//! in the standard domain.

mod bert;
mod general;
mod nhwc;
mod quantization;

use super::Registered;

/// Every schema of the domain with its functions.
pub(crate) fn all() -> Vec<Registered> {
    [bert::all(), general::all(), nhwc::all(), quantization::all()].concat()
}
