//! The optimizers that eliminate nodes and values (026 FR-126): identities, slices, unsqueezes of weights, dropouts,
//! expansions, casts and chains of casts, casts before shapes, no-op arithmetic, equal small weights and repeated
//! subexpressions.

mod constant_sharing;
mod cse;
mod remove;
mod unsqueeze;

pub use constant_sharing::{ConstantSharing, TENSOR_ELEM_COUNT_THRESHOLD};
pub use cse::CommonSubexpressionElimination;
pub use remove::{
    CastChainElimination, CastElimination, EliminateDropout, EliminateIdentity, EliminateSlice,
    ExpandElimination, NoopElimination, PreShapeNodeElimination,
};
pub use unsqueeze::UnsqueezeElimination;
