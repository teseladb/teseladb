//! What the ports and the tasks of a node share: how to reach its cores, its clock and its routes.

use std::sync::Arc;
use std::time::Instant;

use teseladb_io::engine::CoreSenders;
use teseladb_multiraft::NodeClock;
use teseladb_types::NodeId;

use crate::audit_log::AuditLog;
use crate::authz_lease::AuthGate;
use crate::logic::NodeMsg;
use crate::routes::SharedRoutes;

/// What a client worker needs to reach the node's cores.
#[derive(Clone, Debug)]
pub struct NodeHandle {
    /// This node.
    pub node: NodeId,
    /// What makes senders of the cores' mailboxes, in core order: each thread makes its own.
    pub senders: Vec<CoreSenders<NodeMsg>>,
    /// The node's clock.
    pub clock: NodeClock,
    /// The audit of the node (013 FR-016).
    pub audit: Option<AuditLog>,
    /// Whether the values of the clients stay out of the log (`--redactClientLogData`, 013 FR-027).
    pub hide_values: bool,
    /// The node's routing table (core 0 writes it).
    pub routes: SharedRoutes,
    /// The node's authorization lease, which core 0 renews (013 FR-012).
    pub auth: Arc<AuthGate>,
    /// Set by `shutdown` (007 FR-018): the node stops once its loop sees it.
    pub shutdown: Arc<std::sync::atomic::AtomicBool>,
    /// Where each core, in core order, publishes the views of the ranges it leads: a read of one
    /// key is served from them on the worker's thread when it can (005 FR-028, H-013).
    pub views: Vec<teseladb_range::view::RangeViews>,
    /// Where the monotonic time of the node's cores starts, which the views' times count from.
    pub origin: Instant,
    /// The node's data directory, whose files a read outside the cores reads its blocks from;
    /// `None` for a node in memory, whose reads all go to the cores.
    pub data_dir: Option<std::path::PathBuf>,
}
