//! The numbers of the transactions and the type `pg_snapshot` (033 FR-012).

pub mod commit_ts;
pub mod functions;
pub mod multixact;
pub mod snapshot;
pub mod table;

/// The first number a transaction takes: those below it mean something of their own.
pub const FIRST_NORMAL: u64 = 3;

/// The first number a cluster gives. Those from [`FIRST_NORMAL`] to here are of its making, and how they ended is not
/// kept: the reference leaves its `oldestXid` here when it makes a cluster.
pub const FIRST_GIVEN: u64 = 654;

#[cfg(test)]
mod tests;
