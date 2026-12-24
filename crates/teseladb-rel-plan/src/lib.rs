//! The planner (034).
#![forbid(unsafe_code)]

pub mod cache;
pub mod distributed;
pub mod explain;
pub mod fast;
pub mod foreign;
#[cfg(test)]
mod foreign_tests;
pub mod geqo;
pub mod info;
pub mod path;
pub mod plan;
pub mod prep;
pub mod selfuncs;
pub mod stats;
pub mod util;

use teseladb_rel_core::Session;
use teseladb_rel_nodes::pipeline::Pipeline;

pub use plan::planner::plan;

/// Leaves in a new session the stage of this crate. Its functions are [`selfuncs::FUNCTIONS`].
pub fn prepare(session: &mut Session) {
    session.slot::<Pipeline>().plan = plan;
}
