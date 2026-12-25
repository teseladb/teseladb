//! What the ports and the tasks of a node share: how to reach its cores, its clock and its routes.

use std::sync::Arc;
use std::time::Instant;

use teseladb_hlc::{Hlc, Next};
use teseladb_io::engine::CoreSenders;
use teseladb_multiraft::NodeClock;
use teseladb_types::{Nanos, NodeId};

use crate::audit_log::AuditLog;
use crate::authz_lease::AuthGate;
use crate::clock::wall_ms;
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

/// The clock of the node for those who are not a core (005 FR-006). The wall clock is read here and compared at once with
/// the monotonic one: a core only sees a jump at its next tick.
impl NodeHandle {
    fn read_clocks(&self) -> (Nanos, u64) {
        let now = u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        (Nanos(now), wall_ms())
    }

    /// The next mark; `None` while the wall clock may not give them.
    #[must_use]
    pub fn next_mark(&self) -> Option<Next> {
        let (now, wall) = self.read_clocks();
        self.clock.0.mark(now, wall)
    }

    /// The wall clock, for what is compared with the time that another node wrote; `None` while it may not give marks.
    #[must_use]
    pub fn good_wall_ms(&self) -> Option<u64> {
        let (now, wall) = self.read_clocks();
        self.clock.0.is_good(now, wall).then_some(wall)
    }

    /// The time to measure with: the wall clock, without its jumps.
    #[must_use]
    pub fn time_ms(&self) -> u64 {
        let (now, wall) = self.read_clocks();
        self.clock.0.time_ms(now, wall)
    }

    /// How far the wall clock has to go to be past a mark; `None` once it is, and it may give marks. One that may not does
    /// not say.
    #[must_use]
    pub fn left_to(&self, mark: Hlc) -> Option<u64> {
        let (now, wall) = self.read_clocks();
        match self.clock.0.is_good(now, wall) {
            true if wall > mark.physical => None,
            true => Some(mark.physical + 1 - wall),
            false => Some(1),
        }
    }
}
