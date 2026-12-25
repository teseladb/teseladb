//! The cursors of the `changes` workload (014 FR-010, FR-015): the `splits` workload, whose ranges
//! split and merge while transactions write on both sides of the cuts, with cursors that follow
//! the changes of the transactions' keys through the ranges' own reads (`RangeHost::changes`), the
//! reads a search index follows its table with.
//!
//! A cursor reads `[01, 02)` range by range at each range's leader, after the mark it read up to
//! ([`IntervalRead`]), and emits the changes of the read by mark, transaction and key. Its batches
//! hold one to three changes: one that leaves changes behind goes on after its last one, and the
//! next read starts there.
//!
//! The `changes_delivery` checker compares what each cursor emitted with the transactions that
//! committed: each committed change after its start once, in order, never above the resolved mark
//! of its read, the changes of a transaction one after another and complete, and every committed
//! change at or below its last resolved mark emitted.

use teseladb_hlc::Hlc;
use teseladb_range::host::{RangeError, Reply};

use crate::checkers::Violation;
use crate::checkers::changes_delivery::{self, Change, CursorLog, Emitted};
use crate::workloads::interval::{IntervalRead, below};

/// The keys the cursors follow: the data keys of the transactions.
pub(crate) const START: &[u8] = b"\x01";
pub(crate) const END: &[u8] = b"\x02";
/// Cursors.
pub(crate) const CURSORS: u32 = 2;
/// Most changes in a batch.
const MAX_BATCH: u64 = 3;

/// The changes tag `tag`'s transaction committed at `ts` on `keys`.
pub(crate) fn committed(tag: u64, ts: Hlc, keys: &[Vec<u8>]) -> Vec<Change> {
    keys.iter().map(|key| Change { ts, txn: tag, key: key.clone() }).collect()
}

/// A cursor.
pub(crate) struct Cursor {
    /// It read every change up to here.
    from: Hlc,
    /// The last change of a batch that left changes of its read behind.
    last: Option<Change>,
    read: Option<IntervalRead>,
    /// Where the read in flight stops, while one is.
    stop: Option<Vec<u8>>,
    pub(crate) log: CursorLog,
}

impl Cursor {
    /// A cursor that starts after `after`.
    pub(crate) fn new(name: String, after: Hlc) -> Cursor {
        let log = CursorLog { name, after, emitted: Vec::new(), resolved: after };
        Cursor { from: after, last: None, read: None, stop: None, log }
    }

    /// Whether a read is in flight.
    pub(crate) fn busy(&self) -> bool {
        self.stop.is_some()
    }

    /// The first key of the next range to read, starting a read if none is going on.
    pub(crate) fn next(&mut self) -> Option<Vec<u8>> {
        let from = self.from;
        let read = self.read.get_or_insert_with(|| IntervalRead::new(START, END, from));
        read.next().map(<[u8]>::to_vec)
    }

    /// The read of the range that ends at `range_end` is sent.
    pub(crate) fn sent(&mut self, range_end: &[u8]) {
        self.stop = self.read.as_ref().map(|r| r.stop(range_end));
    }

    /// The answer of the read in flight, `tag_of` giving the transaction of a value (`None`: not a
    /// transaction's). A refusal leaves the read where it was: the next turn asks again with the
    /// table as it is then.
    pub(crate) fn answered(
        &mut self,
        r: Result<Reply, RangeError>,
        batch: u64,
        tag_of: fn(&[u8]) -> Option<u64>,
    ) {
        let Some(stop) = self.stop.take() else { return };
        let Ok(Reply::Changes { rows, to, oldest_intent }) = r else { return };
        let Some(read) = self.read.as_mut() else { return };
        read.answered(stop, rows, (to, oldest_intent));
        if read.next().is_none() {
            let done = self.read.take().expect("the read answered above");
            self.emit(done, batch.clamp(1, MAX_BATCH) as usize, tag_of);
        }
    }

    /// Emits the changes of a finished read, at most `batch` of them.
    fn emit(&mut self, read: IntervalRead, batch: usize, tag_of: fn(&[u8]) -> Option<u64>) {
        let (rows, resolved) = read.finish();
        let mut wanted: Vec<Change> = rows
            .into_iter()
            .filter_map(|r| {
                let txn = r.value.as_ref().and_then(|(_, v)| tag_of(v))?;
                Some(Change { ts: r.ts, txn, key: r.key })
            })
            .filter(|c| self.last.as_ref().is_none_or(|last| c > last))
            .collect();
        wanted.sort();
        let left = wanted.len() > batch;
        wanted.truncate(batch);
        self.log.emitted.extend(wanted.iter().cloned().map(|change| Emitted { change, resolved }));
        if let Some(last) = wanted.pop().filter(|_| left) {
            // The rest of its mark, and of its transaction, comes with the next read.
            self.from = below(last.ts);
            self.last = Some(last);
            return;
        }
        // A read that resolved less than the last batch did leaves that batch's changes behind.
        self.last = self.last.take().filter(|last| last.ts > resolved);
        self.from = resolved;
        self.log.resolved = self.log.resolved.max(resolved);
    }

    /// Where the read in flight stops.
    pub(crate) fn stop_key(&self) -> Vec<u8> {
        self.stop.clone().unwrap_or_default()
    }

    /// The mark the read in progress reads after.
    pub(crate) fn from(&self) -> Hlc {
        self.from
    }

    /// The cursor is dropped in the middle of a read (its node crashed).
    pub(crate) fn lost(&mut self) {
        self.stop = None;
    }
}

/// The `changes_delivery` checker over the cursors, with the committed changes and those of
/// transactions whose end is unknown that some cursor emitted (they may have committed).
pub(crate) fn check(
    committed: &[Change],
    unknown: &[(u64, Vec<Vec<u8>>)],
    cursors: &[&CursorLog],
) -> Result<(), Violation> {
    let mut all = committed.to_vec();
    for c in cursors.iter().flat_map(|c| &c.emitted) {
        let maybe =
            unknown.iter().any(|(tag, keys)| c.change.txn == *tag && keys.contains(&c.change.key));
        if maybe && !all.contains(&c.change) {
            all.push(c.change.clone());
        }
    }
    let logs: Vec<CursorLog> = cursors.iter().map(|c| (*c).clone()).collect();
    changes_delivery::check(&all, &logs)?;
    let emitted = logs.iter().any(|c| !c.emitted.is_empty());
    if !emitted && !committed.is_empty() {
        return Err(Violation::liveness(changes_delivery::CHECKER, "no cursor emitted"));
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_range::changes::Versioned;

    use super::*;

    fn at(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    fn change(p: u64, txn: u64, key: &[u8]) -> Change {
        Change { ts: at(p), txn, key: key.to_vec() }
    }

    fn log(emitted: Vec<Change>) -> CursorLog {
        let emitted: Vec<Emitted> =
            emitted.into_iter().map(|change| Emitted { change, resolved: at(100) }).collect();
        let resolved = if emitted.is_empty() { at(0) } else { at(100) };
        CursorLog { name: "c".into(), after: at(0), emitted, resolved }
    }

    #[test]
    fn changes_of_unknown_transactions_count_once_some_cursor_emits_them() {
        let known = change(5, 1, b"a");
        let maybe = change(6, 7, b"b");
        let other = change(6, 7, b"z");
        let unknown = [(7, vec![b"b".to_vec()]), (8, vec![b"c".to_vec()])];
        // Two cursors emit the change of the unknown transaction: it counts once.
        let (one, two) = (log(vec![known.clone(), maybe.clone()]), log(vec![known.clone(), maybe]));
        check(std::slice::from_ref(&known), &unknown, &[&one, &two]).expect("both saw it");
        // A key the unknown transaction did not write is no change of it.
        let three = log(vec![known.clone(), other]);
        check(std::slice::from_ref(&known), &unknown, &[&three]).expect_err("a change nobody made");
        // Nothing emitted while something committed.
        let v = check(&[known], &[], &[&log(vec![])]).expect_err("silent");
        assert_eq!(
            (v.checker, v.detail.as_str()),
            (changes_delivery::CHECKER, "no cursor emitted")
        );
        check(&[], &[], &[&log(vec![])]).expect("nothing to emit");
    }

    /// The tag of these tests' values: their one byte, `0xff` for none.
    fn tag(v: &[u8]) -> Option<u64> {
        v.first().filter(|b| **b != 0xff).map(|b| u64::from(*b))
    }

    fn answer(rows: Vec<Versioned>, to: u64) -> Result<Reply, RangeError> {
        Ok(Reply::Changes { rows, to: at(to), oldest_intent: None })
    }

    fn read(c: &mut Cursor, rows: &[Versioned], batch: u64) {
        c.next().expect("a read of the whole interval");
        c.sent(&[]);
        let from = c.from();
        let rows = rows.iter().filter(|r| r.ts > from).cloned().collect();
        c.answered(answer(rows, 9), batch, tag);
    }

    #[test]
    fn a_short_batch_goes_on_inside_its_transaction_and_other_values_are_no_change() {
        let row = |key: &[u8], p: u64, txn: u8| Versioned {
            key: key.to_vec(),
            ts: at(p),
            value: Some((1, vec![txn])),
        };
        let deleted = Versioned { key: b"\x01z".to_vec(), ts: at(3), value: None };
        let rows = [
            row(b"\x01a", 4, 2),
            row(b"\x01b", 3, 1),
            row(b"\x01c", 4, 2),
            row(b"\x01d", 4, 0xff),
            deleted,
        ];
        let mut c = Cursor::new("c".into(), at(1));
        read(&mut c, &rows, 2);
        assert_eq!((c.from(), c.log.resolved), (below(at(4)), at(1)), "one is left behind");
        read(&mut c, &rows, 2);
        assert_eq!((c.from(), c.log.resolved), (at(9), at(9)));
        let emitted: Vec<Change> = c.log.emitted.iter().map(|e| e.change.clone()).collect();
        let want = [change(3, 1, b"\x01b"), change(4, 2, b"\x01a"), change(4, 2, b"\x01c")];
        assert_eq!(emitted, want);
        check(&want, &[], &[&c.log]).expect("each one once");
    }

    #[test]
    fn answers_without_a_read_in_flight_are_dropped_and_a_lost_read_is_forgotten() {
        let mut c = Cursor::new("c".into(), at(1));
        c.answered(answer(Vec::new(), 5), 1, tag);
        c.stop = Some(b"z".to_vec());
        c.answered(answer(Vec::new(), 5), 1, tag);
        assert!(c.stop.is_none() && !c.busy());
        c.next().expect("a read of the whole interval");
        c.sent(&[]);
        assert!(c.busy());
        c.lost();
        assert!(!c.busy());
    }
}
