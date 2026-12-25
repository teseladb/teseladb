//! The reapers of abandoned transactions of this node (008 FR-007, T011): one per core, each
//! reading the transaction records of the ranges its core leads (the space `[02, 03)`) and
//! handing them to its [`Reaper`], which pushes the pending ones without a heartbeat for five
//! seconds and resolves the intents of those that end. A task of the node runs a pass every [`SCAN_EVERY`].

use std::collections::BTreeMap;
use std::time::Duration;

use teseladb_hlc::Hlc;
use teseladb_raft::Role;
use teseladb_range::intents::{TxnId, TxnRecord};
use teseladb_range::read::ReadConcern;
use teseladb_rel_txn::client::ids::xid_of;
use teseladb_router::table::RouteEntry;
use teseladb_txn::coordinator::Route;
use teseladb_txn::reaper::{Reaper, due};
use teseladb_txn::record::HEARTBEAT_EVERY_MS;
use teseladb_types::GroupId;

use crate::client_tasks::{self, Task, TaskStop};
use crate::data::{DataReply, DataReq};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::logic::NodeMsg;
use crate::node_client::{NodeClient, reply_of};
use crate::node_handle::NodeHandle;
use crate::routes::SharedRoutes;

/// How often the reapers read their records: as often as a coordinator beats.
pub(crate) const SCAN_EVERY: Duration = Duration::from_millis(HEARTBEAT_EVERY_MS);
/// First key of the transaction records.
const RECORDS_START: &[u8] = &[2];
/// First key past them.
const RECORDS_END: &[u8] = &[3];
/// Records read per scan request.
const PAGE: u32 = 256;
/// The scan requests that a pass makes of a range at least, before it leaves the rest for the next one.
const PAGES: usize = 8;
/// In how many passes a range with more records than that is read whole: the records of the transactions of the last
/// minutes are many, and reading them all each time would cost more than the transactions.
const PASSES: usize = 60;
/// The requests in flight at once: those of one round go to the disk together.
const AT_ONCE: usize = 64;

/// The node's routing table as a reaper asks it.
struct Routes<'a>(&'a SharedRoutes);

impl Route for Routes<'_> {
    fn range_of(&self, key: &[u8]) -> Option<GroupId> {
        self.0.lookup(key).map(|e| e.group)
    }
}

/// How far the records of a range have been read.
#[derive(Debug, Default)]
struct Sweep {
    /// Where the next pass goes on; `None` when it starts again.
    from: Option<Vec<u8>>,
    /// The mark of the records of the range when it started.
    mark: Option<u64>,
    /// The requests it has made, and those that the last whole one made.
    made: usize,
    whole: usize,
    /// When the first of the records it has read needs something, in milliseconds.
    due: Option<u64>,
    /// The mark under which nothing is left to do before a time, if there is one.
    done: Option<(u64, Option<u64>)>,
}

impl Sweep {
    /// Whether the range, whose core publishes `mark`, needs reading: no record changes without an entry that moves the
    /// mark, so one read whole under the same mark waits for the first of its records that needs something (008 FR-007).
    fn needs_read(&self, mark: Option<u64>, now_ms: u64) -> bool {
        match (self.done, mark) {
            (Some((under, due)), Some(mark)) if under == mark => {
                due.is_some_and(|due| now_ms >= due)
            }
            _ => true,
        }
    }

    /// Starts another one if the last ended: from where it goes on within an interval, and how many requests it may make.
    fn next(&mut self, mark: Option<u64>, (start, end): &(Vec<u8>, Vec<u8>)) -> (Vec<u8>, usize) {
        // The range may have changed its bounds.
        let from = self.from.take().filter(|from| from > start && from < end);
        if from.is_none() {
            (self.mark, self.made, self.due) = (mark, 0, None);
        }
        (from.unwrap_or_else(|| start.clone()), PAGES.max(self.whole.div_ceil(PASSES)))
    }

    /// Notes what a pass read, when the first of it needs something and where the next one goes on.
    fn read(&mut self, made: usize, due: Option<u64>, from: Option<Vec<u8>>) {
        self.made += made;
        self.due = self.due.into_iter().chain(due).min();
        self.done = None;
        if from.is_none() {
            self.whole = self.made;
            self.done = self.mark.map(|mark| (mark, self.due));
        }
        self.from = from;
    }
}

/// The reapers of the node's cores, and how far each range has been read.
#[derive(Debug, Default)]
pub struct Reapers {
    cores: BTreeMap<u16, Reaper>,
    sweeps: BTreeMap<GroupId, Sweep>,
}

impl Reapers {
    /// How many cores have a reaper: one is made when its first range is read.
    pub fn cores(&self) -> usize {
        self.cores.len()
    }

    /// One pass of the reapers of this node's cores; the transactions they aborted. It ends
    /// between two requests once `stop` is set: a node that stops does not wait for a pass whose
    /// requests may each take their whole deadline.
    pub fn pass(&mut self, client: &NodeClient, stop: &std::sync::atomic::AtomicBool) -> u64 {
        let stopping = || stop.load(std::sync::atomic::Ordering::Acquire);
        let node = client.handle();
        let routes = node.routes.clone();
        let route = Routes(&routes);
        let now = Hlc { physical: node.clock.0.peek().physical, logical: 0 };
        let before: u64 = self.cores.values().map(Reaper::reaped).sum();
        let entries = routes.entries();
        self.sweeps.retain(|g, _| entries.iter().any(|e| e.group == *g));
        for e in entries {
            if stopping() {
                break;
            }
            let Some(span) = records_of(&e) else { continue };
            // Read before the records: an entry applied after it moves it again.
            let mark = node.views.get(usize::from(e.core)).and_then(|v| v.txn_mark(e.group));
            let sweep = self.sweeps.entry(e.group).or_default();
            if !sweep.needs_read(mark, now.physical) || !leads(client, &e) {
                continue;
            }
            let (from, pages) = sweep.next(mark, &span);
            let Some(Read { records, made, rest }) = records(client, &e, (from, span.1), pages)
            else {
                continue;
            };
            sweep.read(made, records.iter().filter_map(due).min(), rest);
            let reaper = self.cores.entry(e.core).or_default();
            reaper.scan(&route, now, records);
            loop {
                let requests = reaper.take_requests();
                if requests.is_empty() || stopping() {
                    break;
                }
                for some in requests.chunks(AT_ONCE) {
                    let asks: Vec<_> = some.iter().map(|r| (r.g, r.op.clone())).collect();
                    for (r, answer) in some.iter().zip(client.ask_ranges(&asks)) {
                        reaper.on_reply(&route, r.id, answer.and_then(reply_of));
                    }
                }
                for (txn, heard) in reaper.take_undone() {
                    crate::log::defer(undone_line(txn, now, heard));
                }
            }
        }
        self.cores.values().map(Reaper::reaped).sum::<u64>() - before
    }
}

/// The line of the log that says that transaction `txn` was undone at `now` because its record had not heard of it since
/// `heard`: whoever runs it gets an error, and the log says why.
fn undone_line(txn: TxnId, now: Hlc, heard: Hlc) -> crate::log::Pending {
    let silent = now.physical.saturating_sub(heard.physical);
    let xid = xid_of(txn).map_or(String::new(), |xid| format!("\"xid\":{xid},"));
    // TeselaDB's own line: it has no identifier of the reference server.
    crate::log::Pending {
        id: 0,
        msg: "a transaction was undone because it did not say that it goes on".to_owned(),
        attr: format!("{{\"txn\":\"{:032x}\",{xid}\"silentMillis\":{silent}}}", txn.0),
    }
}

/// Where range `e` and the records overlap, if they do.
fn records_of(e: &RouteEntry) -> Option<(Vec<u8>, Vec<u8>)> {
    let start = e.start.as_slice().max(RECORDS_START).to_vec();
    let end = match e.end.as_slice() {
        [] => RECORDS_END.to_vec(),
        end => end.min(RECORDS_END).to_vec(),
    };
    (start < end).then_some((start, end))
}

/// Runs a pass of the reapers of a node every [`SCAN_EVERY`] until its task stops. `None` when no engine runs.
#[must_use]
pub(crate) fn spawn(handle: NodeHandle, seed: u64) -> Option<Task> {
    let body = move |stop: &TaskStop| {
        let client = NodeClient::new(handle, seed).cancelled_by(stop.flag());
        let mut reapers = Reapers::default();
        let stopping = stop.flag();
        while !stop.stopped() {
            stop.pause(SCAN_EVERY);
            reapers.pass(&client, &stopping);
        }
    };
    client_tasks::spawn(0, Box::new(body))
}

/// Whether this node's replica of the range of `e` leads it: one node at a time.
fn leads(client: &NodeClient, e: &RouteEntry) -> bool {
    let until = client.wait_until();
    let msg = |tx| NodeMsg::Data(DataReq::Status(e.group), tx);
    matches!(
        client.ask(usize::from(e.core), msg, until),
        Some(Ok(DataReply::Status(s))) if s.role == Some(Role::Leader)
    )
}

/// The records of a pass, the requests it took to read them and where the next one goes on, if there are more.
struct Read {
    records: Vec<TxnRecord>,
    made: usize,
    rest: Option<Vec<u8>>,
}

/// The first records in `[start, end)` of the range of `e`, in so many requests at most, read by its leader on this node;
/// `None` if a scan failed (the next pass starts again).
fn records(
    client: &NodeClient,
    e: &RouteEntry,
    (mut start, end): (Vec<u8>, Vec<u8>),
    pages: usize,
) -> Option<Read> {
    let mut out = Vec::new();
    for made in 1..=pages {
        let scan = RemoteReq::Scan {
            start: start.clone(),
            end: end.clone(),
            limit: PAGE,
            concern: ReadConcern::Local,
            backward: false,
        };
        let msg = |tx| NodeMsg::Data(DataReq::Remote(e.group, scan), tx);
        let Some(Ok(DataReply::Remote(RemoteReply::Rows(rows)))) =
            client.ask(usize::from(e.core), msg, client.wait_until())
        else {
            return None;
        };
        let full = rows.len() == PAGE as usize;
        for (key, value) in rows {
            // A record that does not decode is skipped: no reaper can push it either.
            if let Ok(rec) = TxnRecord::decode_row(&value) {
                out.push(rec);
            }
            start = [key.as_slice(), &[0]].concat();
        }
        if !full {
            return Some(Read { records: out, made, rest: None });
        }
    }
    Some(Read { records: out, made: pages, rest: Some(start) })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn entry(start: &[u8], end: &[u8]) -> RouteEntry {
        RouteEntry {
            group: GroupId(1),
            start: start.to_vec(),
            end: end.to_vec(),
            core: 0,
            voters: Vec::new(),
            generation: 0,
            leader_hint: None,
            moved_ms: 0,
            replica_epoch: 1,
        }
    }

    #[test]
    fn the_log_says_which_transaction_was_undone_and_for_how_long_it_was_silent() {
        let at = |physical| Hlc { physical, logical: 0 };
        let line = undone_line(teseladb_rel_txn::client::ids::txn_id(800), at(9_250), at(4_000));
        assert!(line.attr.ends_with(",\"xid\":800,\"silentMillis\":5250}"), "{}", line.attr);
        let other = undone_line(TxnId(7), at(9_000), at(3_000));
        assert_eq!(other.attr, format!("{{\"txn\":\"{:032x}\",\"silentMillis\":6000}}", 7));
    }

    fn all() -> (Vec<u8>, Vec<u8>) {
        (vec![2], vec![3])
    }

    #[test]
    fn a_range_is_read_again_only_when_its_mark_moves_or_one_of_its_records_is_due() {
        let mut s = Sweep::default();
        assert!(s.needs_read(Some(7), 0), "never read");
        assert_eq!(s.next(Some(7), &all()).0, [2]);
        s.read(1, None, None);
        assert!(!s.needs_read(Some(7), u64::MAX), "empty under the same mark");
        assert!(s.needs_read(Some(9), 0), "an entry touched the records");
        assert!(s.needs_read(None, 0), "its core does not publish it");
        s.next(Some(9), &all());
        s.read(1, Some(500), None);
        assert!(!s.needs_read(Some(9), 499) && s.needs_read(Some(9), 500));
    }

    #[test]
    fn a_range_with_many_records_is_read_in_parts() {
        let mut s = Sweep::default();
        assert_eq!(s.next(Some(7), &all()), (vec![2], PAGES));
        s.read(PAGES, Some(900), Some(vec![2, 5]));
        assert!(s.needs_read(Some(7), 0), "it is not read whole yet");
        // What it read before the mark moved may have changed: it is read again once it ends.
        assert_eq!(s.next(Some(8), &all()), (vec![2, 5], PAGES));
        s.read(PASSES * 100 - PAGES, Some(950), None);
        assert!(s.needs_read(Some(8), 0));
        assert!(!s.needs_read(Some(7), 899) && s.needs_read(Some(7), 900));
        // The next one takes as many passes as the longest may.
        assert_eq!(s.next(Some(8), &all()), (vec![2], 100));
        s.read(100, None, Some(vec![2, 9]));
        assert_eq!(s.next(Some(8), &(vec![2], vec![2, 7])).0, [2], "the range was cut there");
    }

    #[test]
    fn a_range_overlaps_the_records_where_their_spaces_meet() {
        let records = |s: &[u8], e: &[u8]| records_of(&entry(s, e));
        assert_eq!(records(&[1], &[]), Some((vec![2], vec![3])));
        assert_eq!(records(&[2, 5], &[2, 9]), Some((vec![2, 5], vec![2, 9])));
        assert_eq!(records(&[1], &[2, 5]), Some((vec![2], vec![2, 5])));
        assert_eq!(records(&[1], &[2]), None);
        assert_eq!(records(&[3], &[]), None);
    }
}
