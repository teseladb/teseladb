//! The row of a sequence. Its numbers are of the transactions (033) and not of the ranges of a table, and a query reads them
//! as the reference keeps them: the only row of a relation, the same for every snapshot.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::{Direction, RowId, RowScan, ScanKey, StoredRow};
use teseladb_rel_core::{Oid, Relation, Row, Session, SqlResult};

/// `FrozenTransactionId`: every transaction sees the row.
const FROZEN: u64 = 2;

/// Whether a relation is a sequence.
pub(crate) fn is_sequence(rel: &Relation) -> bool {
    rel.kind == pg_class::RELKIND_SEQUENCE
}

/// The row as it is now.
pub(crate) fn row(s: &mut Session, sequence: Oid) -> SqlResult<StoredRow> {
    let txn = s.txn();
    let (value, called) = txn.sequence_last(s, sequence)?;
    let left = txn.sequence_log_count(s, sequence)?;
    let row = Row(vec![Some(value.into()), Some(left.into()), Some(called.into())]);
    Ok(StoredRow { id: RowId(Rc::from([])), row, xmin: FROZEN, ctid: (0, 1) })
}

/// Where a scan of one row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Before,
    On,
    After,
}

/// A scan of a sequence.
struct SequenceScan {
    sequence: Oid,
    start: Place,
    place: Place,
}

/// Starts a scan of a sequence.
pub(crate) fn open(sequence: Oid, direction: Direction) -> Box<dyn RowScan> {
    let start = match direction {
        Direction::Forward => Place::Before,
        Direction::Backward => Place::After,
    };
    Box::new(SequenceScan { sequence, start, place: start })
}

impl RowScan for SequenceScan {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        self.place = match (self.place, direction) {
            (Place::Before, Direction::Forward) | (Place::After, Direction::Backward) => Place::On,
            (_, Direction::Forward) => Place::After,
            (_, Direction::Backward) => Place::Before,
        };
        if self.place == Place::On { row(s, self.sequence).map(Some) } else { Ok(None) }
    }

    fn rescan(&mut self, _: &mut Session, _: Option<Vec<ScanKey>>) -> SqlResult<()> {
        self.place = self.start;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_testkit::Kit;

    use super::*;

    #[test]
    fn a_scan_of_one_row_turns_back_and_starts_again() {
        let s = &mut Kit::new(&[]).session;
        let (forward, backward) = (Direction::Forward, Direction::Backward);
        for (first, back) in [(forward, backward), (backward, forward)] {
            let mut scan = open(Oid(5), first);
            for _ in 0..2 {
                let mut found = |way| scan.next(s, way).unwrap().map(|row| row.ctid);
                let answers = [first, first, first, back, back, first].map(&mut found);
                let one = Some((0, 1));
                assert_eq!(answers, [one, None, None, one, None, one]);
                scan.rescan(s, None).unwrap();
            }
        }
    }
}
