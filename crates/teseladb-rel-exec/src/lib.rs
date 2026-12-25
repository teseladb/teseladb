//! The executor (035): the value of an expression and the rows of a plan.
#![forbid(unsafe_code)]

mod backward;
mod current;
mod exchange;
mod execution;
mod expr;
pub mod foreign;
mod hash;
mod instrument;
mod lock_table;
mod lookup;
mod modify;
mod node;
mod permissions;
mod prune;
mod remote;
mod rows;
mod sets;
mod sites;
mod sort;
mod spi;
mod state;
mod trigger;
mod vector;
mod volatile;

pub use backward::reads_backward;
pub use exchange::{SharedPort, notice_frame, run_fragment};
pub use execution::execute;
pub use expr::evaluate;
pub use lock_table::{ViewQuery, lock_tables};
pub use modify::sees_rows;
pub use modify::{
    Applied, Conflicting, Publications, Published, Publishing, ReplicaWriter,
    check_subscription_target, find_by_index, find_by_scan, insert, key_text, row_text,
};
pub use permissions::check_permissions;
pub use remote::{adds_up, sends};
pub use spi::spi;
pub use trigger::{has_row_triggers, set_constraints, truncating};
pub use vector::{by_columns, vectorizes};

use teseladb_rel_core::FnTable;
use teseladb_rel_nodes::typing;

/// Adds the functions of the executor to those of the types.
pub fn register(table: &mut FnTable) {
    table.add(trigger::FUNCTIONS);
}
