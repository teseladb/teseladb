//! How much the replicas of this process have written of each part of the tables of SQL (032 FR-014): who knows how much a
//! part holds tells without asking when that may be so no longer.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_keys::rel::split;

use crate::intents::IntentOp;
use crate::rows::Change;

/// The parts of the tables are counted in so many places: two that share one only make each other look written.
const PLACES: usize = 4_096;

/// What was written of a part since the process started, more or less: a row counts when its transaction writes it and when
/// it commits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// How many times everything changed at once.
    pub epoch: u64,
    /// The rows that got a value.
    pub put: u64,
    /// The bytes of those rows, with their keys.
    pub bytes: u64,
    /// The rows that were removed.
    pub gone: u64,
}

impl Tally {
    fn note(&mut self, key: &[u8], op: &IntentOp) {
        match op {
            IntentOp::Put { value, .. } => {
                self.put += 1;
                self.bytes += (key.len() + value.len()) as u64;
            }
            IntentOp::Delete => self.gone += 1,
        }
    }

    /// What was written since another one, `None` if everything changed meanwhile.
    #[must_use]
    pub fn since(self, before: Tally) -> Option<Tally> {
        (self.epoch == before.epoch).then(|| Tally {
            epoch: self.epoch,
            put: self.put.saturating_sub(before.put),
            bytes: self.bytes.saturating_sub(before.bytes),
            gone: self.gone.saturating_sub(before.gone),
        })
    }
}

#[derive(Debug, Default)]
struct Place {
    put: AtomicU64,
    bytes: AtomicU64,
    gone: AtomicU64,
}

/// The counts of a node. Each core that applies has its own, so that none waits for the memory of another.
#[derive(Debug)]
pub struct Written {
    cores: Vec<Vec<Place>>,
    epoch: AtomicU64,
}

impl Default for Written {
    fn default() -> Written {
        Written::new(1)
    }
}

/// The place of the part of a key; `None` for one that is not of a table.
fn place(key: &[u8]) -> Option<usize> {
    const ODD: u64 = 0x9e37_79b9_7f4a_7c15;
    let (space, part, _) = split(key)?;
    let words = [space.database, space.table, part];
    let mixed = words.iter().fold(0u64, |mixed, word| {
        (mixed ^ u64::from(*word)).wrapping_add(1).wrapping_mul(ODD).rotate_left(29)
    });
    Some(mixed as usize % PLACES)
}

impl Written {
    /// The counts of a node with so many cores.
    #[must_use]
    pub fn new(cores: usize) -> Written {
        let places = || (0..PLACES).map(|_| Place::default()).collect();
        Written { cores: (0..cores.max(1)).map(|_| places()).collect(), epoch: AtomicU64::new(0) }
    }

    fn add(&self, core: usize, at: usize, tally: Tally) {
        let Place { put, bytes, gone } = &self.cores[core % self.cores.len()][at];
        put.fetch_add(tally.put, Ordering::Relaxed);
        gone.fetch_add(tally.gone, Ordering::Relaxed);
        // Who sees these bytes sees the rows before them.
        bytes.fetch_add(tally.bytes, Ordering::Release);
    }

    /// Counts some writes, the consecutive ones of a part at once.
    pub fn note<'a>(&self, core: usize, writes: impl Iterator<Item = (&'a [u8], &'a IntentOp)>) {
        let mut open: Option<(usize, Tally)> = None;
        for (key, op) in writes {
            let Some(at) = place(key) else { continue };
            if let Some((last, tally)) = open.take_if(|(last, _)| *last != at) {
                self.add(core, last, tally);
            }
            open.get_or_insert((at, Tally::default())).1.note(key, op);
        }
        if let Some((at, tally)) = open {
            self.add(core, at, tally);
        }
    }

    /// Counts what a replica applies: what the transactions write and what they leave when they commit. The locks do not
    /// count, and neither does what is undone, which nobody else ever saw.
    pub fn note_changes(&self, core: usize, changes: &[Change]) {
        let ops = changes.iter().flat_map(|c| {
            let committed = c.commit.as_ref().map(|(_, op)| op);
            let rows = c.intent.as_ref().and_then(|i| i.rows.as_ref().map(|rows| (i, rows)));
            let written = rows.filter(|(_, rows)| !rows.values.is_empty()).map(|(i, _)| &i.op);
            [committed, written].into_iter().flatten().map(|op| (c.key.as_slice(), op))
        });
        self.note(core, ops);
    }

    /// A replica took what it holds from another one: nothing known before is good.
    pub fn everything(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// What was written of the part of a key; `None` for a key that is not of a table.
    #[must_use]
    pub fn of(&self, key: &[u8]) -> Option<Tally> {
        let at = place(key)?;
        let mut sum = Tally { epoch: self.epoch.load(Ordering::Acquire), ..Tally::default() };
        for core in &self.cores {
            sum.bytes += core[at].bytes.load(Ordering::Acquire);
            sum.put += core[at].put.load(Ordering::Relaxed);
            sum.gone += core[at].gone.load(Ordering::Relaxed);
        }
        Some(sum)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_hlc::Hlc;
    use teseladb_keys::rel::TableSpace;

    use super::*;
    use crate::intents::{Intent, TxnId, record_key};
    use crate::rows::{Lock, LockMode, NOBODY, RowIntent};

    const TABLE: TableSpace = TableSpace { database: 5, table: 16_384 };

    fn put(bytes: usize) -> IntentOp {
        IntentOp::Put { value_type: 1, value: vec![0; bytes] }
    }

    fn change(key: Vec<u8>) -> Change {
        Change { key, replaces: None, commit: None, intent: None, stays: false }
    }

    fn intent(txn: TxnId, op: IntentOp, rows: RowIntent) -> Option<Intent> {
        Some(Intent { txn, record_key: record_key(txn), op, rows: Some(rows) })
    }

    #[test]
    fn each_part_counts_what_is_written_of_it_in_any_core() {
        let written = Written::new(2);
        let (row, other) = (TABLE.part(0), TABLE.part(1));
        let (some, none) = (put(10), IntentOp::Delete);
        written.note(0, [(&row[..], &some), (&row[..], &some), (&other[..], &some)].into_iter());
        written.note(7, [(&row[..], &none)].into_iter());
        let bytes = row.len() as u64 + 10;
        let of = |key: &[u8]| written.of(key).unwrap();
        assert_eq!(of(&row), Tally { epoch: 0, put: 2, bytes: 2 * bytes, gone: 1 });
        assert_eq!(of(&other), Tally { epoch: 0, put: 1, bytes, gone: 0 });
        assert_eq!(of(&TABLE.row(b"key")), of(&row));
        assert_eq!((written.of(b"\x01document"), written.of(&TABLE.prefix())), (None, None));
    }

    #[test]
    fn a_row_counts_as_written_and_as_committed_but_not_as_locked_or_undone() {
        let written = Written::new(1);
        let key = TABLE.row(b"k");
        let op = put(3);
        let values = RowIntent { values: vec![(1, op.clone())], locks: vec![] };
        let lock = Lock { txn: TxnId(9), mode: LockMode::KeyShare, order: 1 };
        let locked = RowIntent { values: vec![], locks: vec![lock] };
        let at = Hlc { physical: 1, logical: 0 };
        let changes = [
            Change { intent: intent(TxnId(9), op.clone(), values), ..change(key.clone()) },
            Change { commit: Some((at, op)), replaces: Some(at), ..change(key.clone()) },
            Change { intent: intent(NOBODY, IntentOp::Delete, locked), ..change(key.clone()) },
            Change { replaces: Some(at), ..change(key.clone()) },
        ];
        written.note_changes(0, &changes);
        let now = written.of(&key).unwrap();
        assert_eq!((now.put, now.gone, now.bytes), (2, 0, 2 * (key.len() as u64 + 3)));
    }

    #[test]
    fn nothing_known_before_a_replica_came_whole_is_good() {
        let written = Written::new(1);
        let key = TABLE.row(b"k");
        let before = written.of(&key).unwrap();
        assert_eq!(written.of(&key).unwrap().since(before), Some(Tally::default()));
        written.everything();
        assert_eq!(written.of(&key).unwrap().since(before), None);
    }
}
