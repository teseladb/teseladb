//! The mark of a SQL statement read with `linearizable` (025 FR-081, lane R8): each range's leader confirms its
//! leadership as for a `linearizable` read of the router (ReadIndex) and gives the mark it would read at, which is at
//! or above every write it confirmed before; the statement reads every range at the highest of them, so a leader
//! whose clock runs ahead of the coordinator's loses none of its confirmed writes.

use teseladb_hlc::Hlc;
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use teseladb_router::table::RouteEntry;
use teseladb_wire::commands::Backend;
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use super::ServerBackend;
use crate::data_wire::{RemoteReply, RemoteReq};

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
        let mut mark = self.cluster_mark();
        for key in keys {
            let build = |_: &RouteEntry, _| confirm_at_leader(key);
            match self.data(key, true, build)? {
                (_, RemoteReply::Value { ts, .. }) => mark = mark.max(ts),
                _ => {
                    return Err(CommandError::new(
                        INTERNAL_ERROR,
                        "a range's leader answered a linearizable read with no mark",
                    ));
                }
            }
        }
        self.observe_mark(mark);
        Ok(mark)
    }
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
