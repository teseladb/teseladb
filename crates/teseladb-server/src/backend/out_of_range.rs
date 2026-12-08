//! The bound on a request that one range keeps refusing as outside it (`OutOfRange`): a routing table behind a split
//! or a move is brought up to date by Group 0 within a few ticks, so a range that refuses the key again and again
//! while the table names it at the same generation refuses what was asked of it (such as the count of a collection
//! number it holds no documents of). The request then fails, retryable, with the range, its generation, the key and
//! the collection number the key names, instead of waiting out the command's time.

use std::time::{Duration, Instant};

use teseladb_types::GroupId;
use teseladb_wire::error::{CommandError, STALE_CONFIG};

use super::{OUT_OF_RANGE_MOST, OUT_OF_RANGE_WAIT, ServerBackend, hex};
use crate::data::{DataReply, DataReq};
use crate::logic::NodeMsg;

/// The refusals in a row of one range at one generation of the routing table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OutOfRangeRun {
    /// The range and the generation the table named it at.
    pub(super) at: (GroupId, u64),
    /// Refusals in a row.
    pub(super) tries: u32,
    /// When the first of them came.
    pub(super) since: Instant,
}

impl OutOfRangeRun {
    /// The run after a refusal of the range and generation `at` at `now`, following `before`: one more of the same
    /// run, or the first of a new one when the table named another range or generation.
    pub(super) fn after(
        before: Option<OutOfRangeRun>,
        at: (GroupId, u64),
        now: Instant,
    ) -> OutOfRangeRun {
        match before {
            Some(run) if run.at == at => {
                OutOfRangeRun { tries: run.tries.saturating_add(1), ..run }
            }
            _ => OutOfRangeRun { at, tries: 1, since: now },
        }
    }

    /// Whether the request stops going to the range: [`OUT_OF_RANGE_MOST`] refusals, or [`OUT_OF_RANGE_WAIT`] since
    /// the first, with the table unchanged.
    pub(super) fn exhausted(&self, now: Instant) -> bool {
        self.tries >= OUT_OF_RANGE_MOST
            || now.saturating_duration_since(self.since) >= OUT_OF_RANGE_WAIT
    }

    /// The error of a request for `key` that this run ended: `StaleConfig` (13388), as for a routing table the node
    /// cannot trust, labelled `RetryableError` so that a driver or a SQL coordinator sends the request again, by
    /// which time the table may name the range that holds the key.
    pub(super) fn error(&self, key: &[u8]) -> CommandError {
        let ((g, generation), took) = (self.at, self.since.elapsed());
        let number = collection_number(key).map_or_else(|| "none".to_owned(), |n| n.to_string());
        CommandError::new(
            STALE_CONFIG,
            format!(
                "range {} (generation {generation}) refused key {} of collection number {number} as outside it {} \
                 times in {} ms while the routing table did not change",
                g.0,
                hex(key),
                self.tries,
                took.as_millis()
            ),
        )
        .with_label(crate::tenant_limits::RETRYABLE)
    }
}

/// The longest a request waits for its node's replica to say its bounds ([`ServerBackend::range_ahead_of_table`]).
const BOUNDS_WAIT: Duration = Duration::from_millis(500);

impl ServerBackend {
    /// Whether this node's replica of range `at` (as the table names it, with its generation) applied a cut the table
    /// does not have yet: its bounds no longer hold `key`, which the table still gives it. Its refusals then say the
    /// table is behind the range, not that the request is wrong (026 drivers' battery, scala, 7-12-2026: range 175
    /// refused a key past its cut while the node's table named it unchanged, and the `$merge` ended with
    /// `StaleConfig`). `false` when the table names another range for `key` by now, the node has no replica of the
    /// range, or its core does not answer within [`BOUNDS_WAIT`].
    pub(super) fn range_ahead_of_table(&self, at: (GroupId, u64), key: &[u8]) -> bool {
        let Some(entry) = self.h.routes.lookup(key).filter(|e| (e.group, e.generation) == at)
        else {
            return false;
        };
        let until = Instant::now() + BOUNDS_WAIT;
        let msg = |tx| NodeMsg::Data(DataReq::Status(entry.group), tx);
        let Some(Ok(DataReply::Status(s))) = self.ask(usize::from(entry.core), msg, until) else {
            return false;
        };
        let (start, end) = (s.bounds.0.as_slice(), s.bounds.1.as_slice());
        // Empty bounds: no replica on this node.
        if start.is_empty() {
            return false;
        }
        let holds = start <= key && (end.is_empty() || key < end);
        !holds && (start, end) != (entry.start.as_slice(), entry.end.as_slice())
    }
}

/// The collection number of data key `key`; `None` for a key outside the data.
fn collection_number(key: &[u8]) -> Option<u32> {
    crate::sql_host::number_of_key(key)
}

/// Writes a refusal of `run` of the request for `key` to the node's log, at debug.
pub(super) fn log_out_of_range(run: &OutOfRangeRun, key: &[u8]) {
    let (g, generation) = run.at;
    let number = collection_number(key).map_or(-1, i64::from);
    crate::log::defer_at(
        crate::log::Level::Debug,
        crate::log::Pending {
            id: 0,
            msg: "a range refused a request's key as outside it".to_owned(),
            attr: format!(
                "{{\"range\":{},\"generation\":{generation},\"key\":\"{}\",\"collection\":{number},\"tries\":{}}}",
                g.0,
                hex(key),
                run.tries
            ),
        },
    );
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn refusals_of_one_range_at_one_generation_end_the_request_at_their_bound() {
        let start = Instant::now();
        let at = (GroupId(7), 3);
        let mut run = OutOfRangeRun::after(None, at, start);
        for _ in 1..OUT_OF_RANGE_MOST {
            assert!(!run.exhausted(start), "{} refusals", run.tries);
            run = OutOfRangeRun::after(Some(run), at, start);
        }
        assert!(run.exhausted(start), "the most refusals");
        // Fewer refusals over the longest wait end it too.
        let early = OutOfRangeRun::after(None, at, start);
        assert!(early.exhausted(start + OUT_OF_RANGE_WAIT));
    }

    #[test]
    fn a_table_that_names_another_range_or_generation_starts_a_new_run() {
        let start = Instant::now();
        let run = OutOfRangeRun { at: (GroupId(7), 3), tries: OUT_OF_RANGE_MOST - 1, since: start };
        let later = start + Duration::from_millis(10);
        for at in [(GroupId(7), 4), (GroupId(8), 3)] {
            let next = OutOfRangeRun::after(Some(run), at, later);
            assert_eq!((next.tries, next.since), (1, later), "{at:?}");
        }
    }

    #[test]
    fn the_error_names_the_range_its_generation_the_key_and_its_collection_number() {
        let key = [teseladb_keys::space::DATA, 0, 0, 0, 7, 0, 0, 0, 41, 0, 0, 0, 0, 9];
        let run = OutOfRangeRun { at: (GroupId(7), 3), tries: 5, since: Instant::now() };
        let e = run.error(&key);
        assert_eq!(e.code, STALE_CONFIG);
        assert!(e.labels.contains(&crate::tenant_limits::RETRYABLE), "{:?}", e.labels);
        assert!(e.errmsg.contains("range 7 (generation 3)"), "{}", e.errmsg);
        assert!(e.errmsg.contains("collection number 41"), "{}", e.errmsg);
        assert!(e.errmsg.contains("010000000700000029"), "{}", e.errmsg);
    }
}
