//! The other nodes as the native SQL sees them (025 FR-025, FR-055): a link of this node to a peer that fails (its
//! connection closed, or a dial that did not get through) counts as a loss of that peer. The frames queued on that link
//! went with it, so a statement that exchanged frames with the peer cannot go on as it was: a fragment whose
//! coordinator was lost ends and lets go of what it holds, and a coordinator whose fragment's node was lost runs it on
//! another replica, or fails with a retryable error.
//!
//! The view is the node's own, from its cores' connections: it needs no message of Group 0, whose table of the nodes
//! only its leader keeps and only calls a node dead after minutes. A node runs one node per process (D4), so the view
//! is the process's.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use teseladb_types::NodeId;

/// How many times each peer was lost since the process started.
static LOSSES: Mutex<BTreeMap<u64, u64>> = Mutex::new(BTreeMap::new());

fn losses_map() -> std::sync::MutexGuard<'static, BTreeMap<u64, u64>> {
    LOSSES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A link of this node to `node` failed: what the statements exchanged with it may be gone. Called by the cores.
pub fn lost(node: NodeId) {
    *losses_map().entry(node.0).or_insert(0) += 1;
}

/// How many times `node` was lost since the process started.
#[must_use]
pub fn losses(node: NodeId) -> u64 {
    losses_map().get(&node.0).copied().unwrap_or(0)
}

/// The peers one statement (or one of its fragments) exchanges frames with, and the losses of each when it started to:
/// a loss after that is one the statement must answer.
#[derive(Debug, Default, Clone)]
pub struct Watch {
    seen: BTreeMap<NodeId, u64>,
}

impl Watch {
    /// Watches `node` from now on; a node watched already keeps its first count.
    pub fn watch(&mut self, node: NodeId) {
        self.seen.entry(node).or_insert_with(|| losses(node));
    }

    /// Watches `node` as it was when it had been lost `seen` times ([`losses`] taken earlier: when its frame came).
    pub fn watch_from(&mut self, node: NodeId, seen: u64) {
        self.seen.entry(node).or_insert(seen);
    }

    /// Whether `node` was not lost since it was watched (a node not watched is taken as alive).
    #[must_use]
    pub fn is_alive(&self, node: NodeId) -> bool {
        self.seen.get(&node).is_none_or(|&seen| losses(node) == seen)
    }

    /// The watched nodes lost since they were watched, or since the last call that gave them: each loss is given once.
    pub fn take_lost(&mut self) -> Vec<NodeId> {
        let mut lost = Vec::new();
        for (node, seen) in &mut self.seen {
            let now = losses(*node);
            if now != *seen {
                *seen = now;
                lost.push(*node);
            }
        }
        lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_lost_after_it_was_watched_is_dead_to_the_watch_and_given_once() {
        // Node numbers no other test of the process loses.
        let (a, b) = (NodeId(900_001), NodeId(900_002));
        lost(a);
        let mut watch = Watch::default();
        watch.watch(a);
        watch.watch(b);
        assert!(watch.is_alive(a), "a loss before the watch is not the statement's");
        assert!(watch.is_alive(NodeId(900_003)), "a node not watched is alive");
        lost(b);
        assert!(!watch.is_alive(b));
        assert_eq!(watch.take_lost(), vec![b]);
        assert!(watch.take_lost().is_empty(), "each loss once");
        assert!(watch.is_alive(b), "a loss given is answered");
        lost(a);
        watch.watch(a);
        assert!(!watch.is_alive(a), "watching again keeps the first count");
    }

    #[test]
    fn a_watch_from_an_earlier_count_answers_the_losses_since_that_count() {
        // Node numbers no other test of the process loses.
        let (c, d) = (NodeId(900_011), NodeId(900_012));
        let seen = losses(c);
        assert_eq!(seen, 0, "never lost yet");
        lost(c);
        let mut watch = Watch::default();
        // Its frame came before the loss: the loss is the statement's.
        watch.watch_from(c, seen);
        assert!(!watch.is_alive(c));
        // A node watched already keeps its first count.
        watch.watch_from(c, losses(c));
        assert_eq!(watch.take_lost(), vec![c]);
        watch.watch_from(d, losses(d));
        assert!(watch.is_alive(d));
        assert!(watch.take_lost().is_empty());
        assert_eq!(losses(c), 1);
    }
}
