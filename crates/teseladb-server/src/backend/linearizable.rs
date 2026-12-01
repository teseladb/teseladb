//! The mark of a SQL statement read with `linearizable` (025 FR-081, lane R8): each range's leader confirms its
//! leadership as for a `linearizable` read of the router (ReadIndex) and gives the mark it would read at, which is at
//! or above every write it confirmed before; the statement reads every range at the highest of them, so a leader
//! whose clock runs ahead of the coordinator's loses none of its confirmed writes.

use teseladb_hlc::Hlc;
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use teseladb_router::read_pref::{Replica, candidates};
use teseladb_router::table::RouteEntry;
use teseladb_types::NodeId;
use teseladb_wire::commands::Backend;
use teseladb_wire::error::{CommandError, INTERNAL_ERROR, NOT_WRITABLE_PRIMARY};
use teseladb_wire::generic::LINEARIZABLE_ON_NON_PRIMARY;

use super::ServerBackend;
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::routes::NodeTags;

impl ServerBackend {
    /// The highest of this node's clock and the marks the leaders of the ranges of `keys` (one key of each range) read
    /// at once each confirmed its leadership with ReadIndex; this node's clock takes it, so the reply's
    /// `operationTime` is at or above it.
    ///
    /// # Errors
    ///
    /// What a leader answered, as any read of the range (no leader within the statement's time, a range that moved
    /// on and on).
    pub fn linearizable_mark(&mut self, keys: &[Vec<u8>]) -> Result<Hlc, CommandError> {
        let clock = self.cluster_mark();
        let mut leaders = Vec::with_capacity(keys.len());
        for key in keys {
            let build = |_: &RouteEntry, _| confirm_at_leader(key);
            match self.data(key, true, build)? {
                (_, RemoteReply::Value { ts, .. }) => leaders.push(ts),
                _ => {
                    return Err(CommandError::new(
                        INTERNAL_ERROR,
                        "a range's leader answered a linearizable read with no mark",
                    ));
                }
            }
        }
        // The choice is the simulator's too (`teseladb_sqlexec::statement_mark`).
        let mark = teseladb_sqlexec::statement_mark::linearizable_statement_mark(clock, leaders);
        // The clock takes the mark with its own node number, which in the same millisecond and sequence sorts below
        // the leader's: the backend keeps the mark as a commit's (`committed`), so its cluster time is never below it.
        self.observe_mark(mark);
        self.committed = self.committed.max(mark);
        Ok(mark)
    }
}

impl ServerBackend {
    /// Whether a `linearizable` read of the spans `spans` with `secondaryPreferred` or `nearest` (set by the
    /// dispatcher, [`teseladb_wire::commands::Backend::set_linearizable_on_chosen`]) goes to the ranges' leaders:
    /// `Ok(true)` when the node the preference picks for every range is its leader, and the read then runs as a
    /// `primary` one, confirming each leadership with ReadIndex; `NotWritablePrimary` (10107) when it picks another
    /// node for some range, as the reference's secondary answers; `Ok(false)` without that rule.
    ///
    /// # Errors
    ///
    /// `NotWritablePrimary` as above.
    pub(super) fn linearizable_leaders(
        &self,
        spans: &[(&[u8], &[u8])],
    ) -> Result<bool, CommandError> {
        let Some(pref) = self.read_pref.as_ref().filter(|_| self.linearizable_on_chosen) else {
            return Ok(false);
        };
        let tags = self.h.routes.tags();
        for &(start, end) in spans {
            let mut from = start.to_vec();
            while from.as_slice() < end {
                // A range not known yet is read as any read waits for it, on its leader.
                let Some(e) = self.h.routes.lookup(&from) else { break };
                let replicas = replicas_of(&e, self.h.node, &tags);
                if candidates(pref, &replicas).first() != e.leader_hint.as_ref() {
                    return Err(CommandError::new(
                        NOT_WRITABLE_PRIMARY,
                        LINEARIZABLE_ON_NON_PRIMARY,
                    ));
                }
                if e.end.is_empty() || e.end.as_slice() <= from.as_slice() {
                    break;
                }
                from = e.end.clone();
            }
        }
        Ok(true)
    }
}

/// The replicas of range `e` as a read preference ranks them: this node (`me`) nearest, then the others; each with
/// its node's tags.
pub(crate) fn replicas_of(e: &RouteEntry, me: NodeId, tags: &NodeTags) -> Vec<Replica> {
    e.voters
        .iter()
        .map(|n| Replica {
            node: *n,
            leader: e.leader_hint == Some(*n),
            // No round trips are measured yet: this node's replica is the nearest.
            latency_ms: u64::from(*n != me),
            tags: tags.get(n).cloned().unwrap_or_default(),
        })
        .collect()
}

/// The read of `key` at the mark its leader takes under its clock rule, once it confirmed its leadership with
/// ReadIndex (`linearizable`): its answer carries that mark.
pub(crate) fn confirm_at_leader(key: &[u8]) -> RemoteReq {
    RemoteReq::ReadWith {
        key: key.to_vec(),
        scan: None,
        backward: false,
        at: None,
        concern: ReadConcern::Linearizable,
        view: TxnView::default(),
        uncertain_to: None,
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_leader_is_asked_for_its_mark_with_a_linearizable_read_of_one_key_and_no_window() {
        match confirm_at_leader(&[1, 2]) {
            RemoteReq::ReadWith { key, scan, at, concern, uncertain_to, .. } => {
                assert_eq!(key, vec![1, 2]);
                assert_eq!(scan, None, "a point read");
                assert_eq!(at, None, "at the leader's own mark");
                assert_eq!(concern, ReadConcern::Linearizable, "ReadIndex");
                assert_eq!(uncertain_to, None);
            }
            other => panic!("{other:?}"),
        }
    }
}
