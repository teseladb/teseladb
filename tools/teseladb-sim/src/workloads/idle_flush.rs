//! The server's idle flush (`teseladb-server`'s `IdleFlush`) for the workloads that run ranges
//! over a core's LSM: a node's memtable flushes once its ranges applied nothing for
//! [`IDLE_FLUSH`] while one of them holds its log back, or at once (once per mark) while a
//! snapshot someone waits for is held back by the release floor.
//!
//! Without it a leader whose last snapshot is below its state machine's floor never sends a
//! snapshot again once the writes stop: the snapshot it takes past the floor waits for the flush
//! of the entries it covers, the memtable flushes only when writes fill it, and the writes wait
//! for the follower that waits for the snapshot (seed 572 of `range-docs`, heavy plan at twice
//! the fault rate: the follower stayed at its commit index 8 for the five seconds after the
//! heal while the leader, at 35, refused to send its old snapshot).

use std::collections::BTreeMap;

use teseladb_multiraft::StateMachine;
use teseladb_types::{GroupId, Nanos};

use crate::world::World;

/// How long a node's ranges apply nothing, one of them holding its log back, before its memtable
/// flushes.
pub(crate) const IDLE_FLUSH: Nanos = Nanos::from_secs(1);

/// What a node's idle flush remembers: the sum of its ranges' applied indexes it last saw, since
/// when, whether it flushed for that quiet spell, and the snapshot mark it last flushed for.
type NodeIdle = (u64, Nanos, bool, Option<u64>);

/// The idle flush of every node of a workload.
#[derive(Debug, Default)]
pub(crate) struct IdleFlusher {
    nodes: BTreeMap<u32, NodeIdle>,
}

impl IdleFlusher {
    /// Flushes the memtable of the core `core` of `node` when the server would; `true` if it did.
    pub(crate) fn step(&mut self, w: &mut World, node: u32, core: u16) -> bool {
        let now = w.now();
        let Some(lsm) = w.nodes[node as usize].cores[core as usize].lsm.clone() else {
            return false;
        };
        let Some(c) = w.cluster_core(node, core) else { return false };
        let ranges: Vec<GroupId> =
            c.group_ids().into_iter().filter(|g| c.state_machine(*g).is_some()).collect();
        let applied = ranges
            .iter()
            .filter_map(|g| c.state_machine(*g))
            .map(StateMachine::applied_index)
            .fold(0u64, u64::wrapping_add);
        let awaits = c.snapshot_flush_mark();
        let (seen, since, flushed, served) = self.nodes.get(&node).copied().unwrap_or_default();
        let for_snapshot = awaits.is_some() && awaits != served;
        let held = ranges.iter().any(|g| lsm.borrow().release_floor(*g).is_some());
        let (state, flush) = if applied != seen {
            ((applied, now, false, awaits), for_snapshot)
        } else if !flushed && held && now.saturating_since(since) >= IDLE_FLUSH {
            ((applied, since, true, awaits), true)
        } else {
            ((applied, since, flushed, awaits), for_snapshot)
        };
        self.nodes.insert(node, state);
        if flush {
            lsm.borrow_mut().flush();
            w.pump(node, core);
        }
        flush
    }

    /// Forgets `node`, which crashed: the server's idle flush starts again with the node, and one
    /// done before the crash does not count for the memtable the restart refills.
    pub(crate) fn forget(&mut self, node: u32) {
        self.nodes.remove(&node);
    }
}
