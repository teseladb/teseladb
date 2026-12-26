//! The rows of SQL of an interval read outside the core of their range (005 FR-045, 033 FR-016), at the mark of a statement,
//! which may be from long before.
//!
//! It is the scan of `spec/tla/HlcKeyLatches.tla` that checks after it reads. The bound of the reads outside the core goes up
//! to the mark first, so a write of these keys that comes later takes a mark above it. One that came before still holds its
//! latch, was released while this read went on, or is in what it read, unless the version of the store that was read lacks
//! the memtable that the core writes in. The read counts only in the third case, and goes to the core in the others. A row
//! that changes hands, from the intent of a transaction to its value, does it under its latch too.

use std::sync::atomic::Ordering;

use teseladb_hlc::Hlc;
use teseladb_lsm::{Found, SharedLsm, SharedRead, SharedStep, SharedView, ViewCache};
use teseladb_types::{GroupId, Nanos};

use super::{Decline, Either, RangeView, RangeViews};
use crate::push::{ReadFault, TxnView, Visible, resolve_found};
use crate::tscache::word;

/// The most entries a part takes from its sources once it has a row: whoever asks for more goes on with another part, and
/// the shard of the reader runs its other tasks in between.
const PART_ENTRIES: u64 = 256;

/// What a reader asks for.
#[derive(Clone, Copy, Debug)]
pub struct Rows<'a> {
    /// The interval.
    pub span: (&'a [u8], &'a [u8]),
    /// The mark.
    pub at: Hlc,
    /// What it knows of the transactions.
    pub view: &'a TxnView,
    /// The most rows it takes.
    pub limit: usize,
    /// From the last key down.
    pub backward: bool,
}

/// Some rows of an interval in the order they were asked for, and where to go on when there may be more: from that key, or
/// below it when it goes backward.
pub type Part = (Vec<(Vec<u8>, Vec<u8>)>, Option<Vec<u8>>);

impl RangeViews {
    /// The first rows of an interval of range `g`, if this thread can read them; `now` gives the monotonic time once the mark
    /// is noted. `None` sends the reader to the core, which has more ways: it reads the blocks that are not in memory and
    /// waits for the writes in flight.
    pub fn rows(
        &self,
        g: GroupId,
        cache: &mut ViewCache,
        rows: &Rows<'_>,
        now: impl FnOnce() -> Nanos,
    ) -> Option<Part> {
        let part = || {
            let view = self.get(g).ok_or(Decline::NoView)?;
            view.holds_rows(rows)?;
            view.outside.fetch_max(word(rows.at), Ordering::SeqCst);
            let released = view.released.load(Ordering::SeqCst);
            if view.gone(now) {
                return Err(Decline::Expired);
            }
            let version = view.lsm.view_cached(cache);
            // The files of a version lack what the threshold of a view published before them let go.
            let floor = self.get(g).ok_or(Decline::NoView)?.gc_floor;
            if rows.at < floor {
                return Err(Decline::Other);
            }
            let part = read(version, &view.lsm, rows)?;
            // A write in a memtable that the version lacks has let go of its latch already.
            if version.lacks_a_memtable() {
                return Err(Decline::Early);
            }
            let (start, end) = rows.looked_at(&part);
            match view.written_while_read(&(start.to_vec(), end.to_vec()), released) {
                true => Err(Decline::Writing),
                false => Ok(part),
            }
        };
        part().map_err(Decline::count).ok()
    }
}

impl RangeView {
    /// Whether the range has all of the interval, and nothing of it is anywhere else.
    fn holds_rows(&self, rows: &Rows<'_>) -> Result<(), Decline> {
        let (start, end) = rows.span;
        let inside = self.start.as_slice() <= start && start < end && end <= self.end.as_slice();
        // Those of its own transaction may be at any mark.
        let ready = inside && self.archive.is_none() && rows.view.own_here().is_none();
        if ready { Ok(()) } else { Err(Decline::Other) }
    }
}

impl<'a> Rows<'a> {
    /// What of the interval was looked at to give a part of it.
    fn looked_at<'b>(&self, (_, next): &'b Part) -> (&'b [u8], &'b [u8])
    where
        'a: 'b,
    {
        match (next, self.backward) {
            (None, _) => self.span,
            (Some(key), false) => (self.span.0, key),
            (Some(key), true) => (key, self.span.1),
        }
    }

    /// Where it goes on after some rows.
    fn after(&self, rows: &[(Vec<u8>, Vec<u8>)]) -> Option<Vec<u8>> {
        let (last, _) = rows.last()?;
        Some(if self.backward { last.clone() } else { [last.as_slice(), &[0]].concat() })
    }
}

/// The first rows of an interval in a version of the store.
fn read(version: &SharedView, lsm: &SharedLsm, rows: &Rows<'_>) -> Result<Part, Decline> {
    let (start, end) = rows.span;
    let mut scan = match rows.backward {
        false => Either::Forward(Box::new(version.scan(start, end, rows.at))),
        true => Either::Backward(version.scan_back(start, end, rows.at)),
    };
    let (mut out, mut given) = (Vec::new(), 0u64);
    loop {
        let enough = out.len() >= rows.limit || scan.taken(given) >= PART_ENTRIES;
        if enough && !out.is_empty() {
            break;
        }
        match scan.next(lsm) {
            SharedStep::Item(i) => {
                given += 1;
                let found = Found { ts: i.ts, kind: i.kind, value: i.value };
                let visible = settled((version, lsm), &i.key, found, rows)?;
                let row = visible.filter(|(t, _)| *t != crate::HISTORY_VALUE);
                out.extend(row.map(|(_, value)| (i.key, value)));
            }
            SharedStep::Done => return Ok((out, None)),
            SharedStep::Need(_) if !out.is_empty() => break,
            SharedStep::Need(_) => return Err(Decline::Blocks),
            SharedStep::Failed(_) => return Err(Decline::Other),
        }
    }
    let next = rows.after(&out);
    Ok((out, next))
}

/// What the reader sees of a key where a version was found.
fn settled(
    (version, lsm): (&SharedView, &SharedLsm),
    key: &[u8],
    mut found: Found,
    rows: &Rows<'_>,
) -> Result<Visible, Decline> {
    loop {
        let below = match resolve_found(rows.view, key, found, (rows.at, None)) {
            Ok(Ok(visible)) => return Ok(visible),
            Ok(Err(below)) => below,
            Err(ReadFault::Intents(_)) => return Err(Decline::Intent),
            Err(ReadFault::Unavailable | ReadFault::Uncertain(_)) => {
                return Err(Decline::Other);
            }
        };
        found = match version.get(lsm, key, below) {
            SharedRead::Hit(f) => f,
            SharedRead::NotFound => return Ok(None),
            SharedRead::Need(_) => return Err(Decline::Blocks),
            SharedRead::Failed(_) => return Err(Decline::Other),
        };
    }
}
