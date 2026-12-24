//! The sessions of the relational layer in the simulator, for the workloads that run them: each one on a thread of its own
//! ([`crate::sql_session`]) over two ranges with a replica in every node. A node that crashes takes its sessions with it.

pub mod driver;
pub mod remote;
