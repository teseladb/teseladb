//! The plans several sessions work on, of this node or of others: the paths of a part of the rows, those that gather them, and
//! what the network adds (034 FR-005, FR-006). With `tesela.distributed_plans` off they are those of the reference.

pub mod aggregate;
pub mod append;
pub mod gather;
pub mod mode;
pub mod network;
pub mod partial;
pub mod remote;
pub mod vector;
pub mod workers;

use teseladb_rel_core::Session;

/// Whether the plans have what the reference does not: work on columns, and nodes that know where the rows are.
pub fn is_on(s: &Session) -> bool {
    s.guc.on("tesela.distributed_plans", true)
}
