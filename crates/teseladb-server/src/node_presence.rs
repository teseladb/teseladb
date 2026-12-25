//! What core 0 tells the port of the SQL sessions of the node's state in Group 0.

use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the node drained and takes no session any more (007 FR-015).
#[derive(Debug, Default)]
pub struct NodePresence {
    closed: AtomicBool,
}

impl NodePresence {
    /// Core 0 says whether the node drained.
    pub fn set(&self, closed: bool) {
        self.closed.store(closed, Ordering::Release);
    }

    /// Whether the port takes no session.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::NodePresence;

    #[test]
    fn a_node_takes_sessions_until_it_drains() {
        let presence = NodePresence::default();
        assert!(!presence.closed());
        presence.set(true);
        assert!(presence.closed());
    }
}
