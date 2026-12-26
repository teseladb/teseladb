//! The writes and the locks of the rows of SQL (033, contract `range-commands-sql.md`). The intent of a row carries
//! more than that of 008: every value its transaction gave the key, each with the order of its command, so that undoing
//! to a savepoint finds the one before; and the locks of all the transactions that hold the row. The locks are then
//! replicated, move with their row in a split and are read with it.
//!
//! The rules are pure. The leader reads the newest versions of a key under its latch and gives [`Change`]s, which every
//! replica applies as they are.

mod codec;
pub(crate) mod held;
pub(crate) mod kept;
pub mod record;
pub mod sequence;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
pub mod wait_queue;

use teseladb_hlc::Hlc;

use crate::intents::{Intent, IntentOp, TxnId, record_key};

pub use codec::{decode_op, decode_reply, encode_op, encode_reply};
pub(crate) use codec::{get_changes, get_done, put_changes, put_done};

/// How strongly a transaction holds a row (033 FR-004).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LockMode {
    /// The key of the row stays as it is.
    KeyShare = 1,
    /// The row stays as it is.
    Share = 2,
    /// The transaction changes the row and leaves its key.
    NoKeyUpdate = 3,
    /// The transaction changes the key or removes the row.
    Update = 4,
}

impl LockMode {
    /// Whether two transactions cannot hold one row with these modes.
    #[must_use]
    pub fn conflicts(self, other: LockMode) -> bool {
        self as u8 + other as u8 > 4
    }

    /// The mode of a code.
    #[must_use]
    pub fn from_code(code: u8) -> Option<LockMode> {
        [LockMode::KeyShare, LockMode::Share, LockMode::NoKeyUpdate, LockMode::Update]
            .into_iter()
            .find(|m| *m as u8 == code)
    }
}

/// The orders of a transaction that were undone: intervals `[from, to)`. An order is never given twice.
pub type Undone = Vec<(u32, u32)>;

/// Whether an order was undone.
#[must_use]
pub fn is_undone(undone: &[(u32, u32)], order: u32) -> bool {
    undone.iter().any(|(from, to)| (*from..*to).contains(&order))
}

/// A lock on a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lock {
    /// Who holds it.
    pub txn: TxnId,
    /// How.
    pub mode: LockMode,
    /// The command that took it.
    pub order: u32,
}

/// What the intent of a row carries besides what one of 008 does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowIntent {
    /// What the transaction of the intent wrote, by order. Empty in a key that is only locked.
    pub values: Vec<(u32, IntentOp)>,
    /// The locks, of that transaction and of others.
    pub locks: Vec<Lock>,
}

impl RowIntent {
    /// What the transaction last wrote below an order, without what it undid.
    #[must_use]
    pub fn value(&self, below: Option<u32>, undone: &[(u32, u32)]) -> Option<&IntentOp> {
        self.values
            .iter()
            .rev()
            .find(|(o, _)| below.is_none_or(|b| *o < b) && !is_undone(undone, *o))
            .map(|(_, op)| op)
    }

    /// Whether a transaction has something here: `writer` is that of the intent.
    #[must_use]
    pub fn holds(&self, writer: TxnId, txn: TxnId) -> bool {
        (writer == txn && !self.values.is_empty()) || self.locks.iter().any(|l| l.txn == txn)
    }

    /// The intent as it is stored. One without a writer is of no transaction.
    fn into_intent(self, writer: TxnId) -> Option<Intent> {
        if self.values.is_empty() && self.locks.is_empty() {
            return None;
        }
        let txn = if self.values.is_empty() { NOBODY } else { writer };
        let op = self.values.last().map_or(IntentOp::Delete, |(_, op)| op.clone());
        Some(Intent { txn, record_key: record_key(txn), op, rows: Some(self) })
    }
}

/// The transaction of an intent that only carries locks.
pub const NOBODY: TxnId = TxnId(0);

/// Who stops a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holder {
    /// The transaction.
    pub txn: TxnId,
    /// How it holds the row.
    pub mode: LockMode,
    /// The mark of the intent, from which a transaction without a record counts its silence.
    pub ts: Hlc,
    /// Whether it holds nothing and only waits before the one that asks: it goes on by itself, or its place expires.
    pub ahead: bool,
}

/// What a write needs to find.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Expect {
    /// Anything.
    #[default]
    Any,
    /// No value.
    Absent,
    /// A value that starts with these bytes, which name the write that left it.
    Write(Vec<u8>),
}

/// A write of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowWrite {
    /// The key.
    pub key: Vec<u8>,
    /// What it writes.
    pub op: IntentOp,
    /// What it needs to find.
    pub expect: Expect,
    /// The lock it takes.
    pub mode: LockMode,
}

/// The transaction of a request and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Writer {
    /// The transaction.
    pub txn: TxnId,
    /// The order of its command.
    pub order: u32,
    /// The orders it undid.
    pub undone: Undone,
    /// The orders at which something may still read what it had then, ascending: its savepoints and the snapshots open.
    pub keep: Vec<u32>,
    /// Whether the leader may keep what it does in its memory until the transaction ends (`spec/tla/KeptWrites.tla`).
    pub in_memory: bool,
    /// What it was told before that it left in these keys. If some of it is gone, others may have changed the key.
    pub had: Vec<Left>,
}

/// Why the locks or the values of a transaction go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowEnd {
    /// It committed at this mark, without these orders.
    Committed(Hlc, Undone),
    /// It was undone.
    Aborted,
    /// It goes on without these orders.
    Undone(Undone),
    /// Its locks go to another transaction, which has them with an order: a session gives those its transaction took to
    /// the one it prepares, and nobody finds the key free in between.
    Handed(TxnId, u32),
}

/// An interval of keys, without its end.
pub type Span = (Vec<u8>, Vec<u8>);

/// What the relational layer asks of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowOp {
    /// Writes keys: all or none.
    Write {
        /// Who writes.
        by: Writer,
        /// The writes, a key once.
        writes: Vec<RowWrite>,
    },
    /// Locks the keys that can be locked and says who holds the others.
    Lock {
        /// Who locks.
        by: Writer,
        /// The mode.
        mode: LockMode,
        /// The keys.
        keys: Vec<Vec<u8>>,
        /// What each key is expected to have; none for keys of which nothing is.
        expect: Vec<Expect>,
        /// Whether it answers the values of all that it locks, not only of those that do not have what was expected.
        give: bool,
    },
    /// Takes away what a transaction has in these keys, or part of it.
    Release {
        /// The transaction.
        txn: TxnId,
        /// Why.
        end: RowEnd,
        /// The keys.
        keys: Vec<Vec<u8>>,
    },
    /// Changes the record of a transaction.
    Record {
        /// The transaction.
        txn: TxnId,
        /// The change.
        op: record::RecordChange,
    },
    /// Whether nothing the transaction read changed after `from`, up to `to`. When nothing did, nobody writes there at or
    /// below `to` any more. With `ever`, what changed above `to` counts too: its mark is not known yet
    /// (`spec/tla/PreparedReads.tla`).
    Refresh {
        /// The transaction.
        txn: TxnId,
        /// What it read.
        spans: Vec<Span>,
        /// The mark it read at.
        from: Hlc,
        /// The mark it will commit at.
        to: Hlc,
        /// Transactions known to commit above `to`, if they do.
        above: Vec<TxnId>,
        /// Whether it looks above `to`.
        ever: bool,
    },
    /// The keys of an interval as they are: what is committed and what is being written.
    Peek {
        /// The interval.
        span: Span,
        /// How many keys at most.
        limit: u32,
    },
    /// Waits until a transaction may lock a key, in the order of arrival.
    Wait {
        /// The transaction.
        txn: TxnId,
        /// The key.
        key: Vec<u8>,
        /// How it will lock it.
        mode: LockMode,
        /// How long, in milliseconds since it gets to the leader: the clock of who asks may be behind. With 0 it waits no
        /// more, and leaves its place.
        for_ms: u64,
        /// Whether those who come later stand in line behind it, also when the holders of the key would let them through:
        /// the locks of the tables and the advisory ones, not those of the rows.
        in_turn: bool,
    },
    /// Puts one of those who wait for a key before another one, so that they do not wait for each other.
    Ahead {
        /// The key.
        key: Vec<u8>,
        /// Who goes first.
        first: TxnId,
        /// Who goes after it.
        second: TxnId,
    },
    /// Whether what a transaction left in these keys is there. What the leader keeps in its memory goes to the log, and it
    /// answers once all of it is applied.
    Prove {
        /// The transaction.
        txn: TxnId,
        /// What it left.
        left: Vec<Left>,
    },
    /// Commits in one entry a transaction whose locks and writes are all in the memory of this leader.
    Commit {
        /// The transaction.
        txn: TxnId,
        /// All that it left.
        left: Vec<Left>,
        /// The orders it undid.
        undone: Undone,
        /// No mark below this one.
        floor: Hlc,
    },
    /// Whether a transaction committed in one entry in the range of a key.
    Decided {
        /// The transaction.
        txn: TxnId,
        /// The key.
        key: Vec<u8>,
    },
    /// Who waits for the keys of an interval, or for all of the range (`pg_locks`).
    Waiting {
        /// The interval.
        span: Span,
    },
    /// Gives numbers of a sequence.
    Next {
        /// The key of the sequence.
        key: Vec<u8>,
        /// Its options.
        options: sequence::Options,
        /// How many the session keeps for itself.
        cache: u32,
    },
    /// Where a sequence is.
    Last {
        /// The key of the sequence.
        key: Vec<u8>,
    },
    /// Sets a sequence.
    Set {
        /// The key of the sequence.
        key: Vec<u8>,
        /// Its last value.
        value: i64,
        /// Whether it was given.
        called: bool,
    },
}

/// Why a write was not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Others hold the key.
    Held(Vec<Holder>),
    /// It has a value and none was expected.
    Exists(Vec<u8>),
    /// It does not have what was expected.
    Changed {
        /// What it has.
        value: Option<Vec<u8>>,
        /// Whether the transaction itself wrote it.
        own: bool,
    },
}

/// What a key that was locked has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sight {
    /// Its value.
    Value {
        /// The bytes.
        value: Option<Vec<u8>>,
        /// Whether the transaction itself wrote it.
        own: bool,
        /// Whether it is what was expected.
        expected: bool,
    },
    /// Another transaction left a value in it, which may be committed: only a read finds out.
    Unsure,
}

/// The bytes a write left with its order, `None` for a deletion.
pub type OrderedBytes = (u32, Option<Vec<u8>>);

/// A key as [`RowOp::Peek`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peeked {
    /// The key.
    pub key: Vec<u8>,
    /// The mark and the bytes of its last committed version, `None` for a deletion.
    pub committed: Option<(Hlc, Option<Vec<u8>>)>,
    /// Who writes it and what, all its values in order.
    pub writing: Option<(TxnId, Vec<OrderedBytes>)>,
    /// Its locks.
    pub locks: Vec<Lock>,
    /// The mark of its intent.
    pub ts: Hlc,
}

/// Something a transaction left in a key and was told of before a majority had it (`spec/tla/FlyingWrites.tla`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    /// The key.
    pub key: Vec<u8>,
    /// The lock it took.
    pub mode: LockMode,
    /// The order of what it wrote, `None` when it only locked the key.
    pub order: Option<u32>,
}

/// Someone in the queue of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    /// The key.
    pub key: Vec<u8>,
    /// The transaction.
    pub txn: TxnId,
    /// How it will lock it.
    pub mode: LockMode,
    /// The number of its wait: one that ended and began again has another.
    pub ticket: u64,
    /// Those it waits for.
    pub on: Vec<TxnId>,
}

/// What a range answers to a [`RowOp`]. One about a record answers the record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowReply {
    /// Written, at this mark.
    Written(Hlc),
    /// The first write that could not be made, by its place.
    Refused(u32, Refusal),
    /// Locked, but for these keys, by their place, with who holds them. The mark of the intents is the first one. Last, what
    /// those that were locked have, also by their place: all of them, or those without what was expected.
    Locked(Hlc, Vec<(u32, Vec<Holder>)>, Vec<(u32, Sight)>),
    /// Released.
    Released,
    /// Nothing changed.
    Fresh,
    /// Something changed.
    Stale,
    /// These transactions are writing what was read and may commit at or below the mark.
    Meets(Vec<Holder>),
    /// The keys of an interval, and where to go on.
    Peeked(Vec<Peeked>, Option<Vec<u8>>),
    /// The key may be asked for again: whether it was its turn, or the time ended.
    Turn(bool),
    /// The highest mark of what a transaction left, or `None` when some of it is not there.
    Proved(Option<Hlc>),
    /// The mark a transaction committed at in one entry; `None` when it did not: some of what it left is not in the memory
    /// of the leader.
    Committed(Option<Hlc>),
    /// Those who wait.
    Waiting(Vec<Waiting>),
    /// The first number and the last one given; both are the same without cache.
    Numbers {
        /// The first.
        first: i64,
        /// The last.
        last: i64,
    },
    /// Where the sequence is, `None` when it was never set, and how many numbers it can give without writing in the log.
    At(Option<sequence::State>, i64),
    /// The sequence has no more numbers: whether the end is that of a descending one.
    Exhausted(bool),
}

/// The newest versions of a key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Current {
    /// Its intent, with its mark.
    pub intent: Option<(Hlc, Intent)>,
    /// Its last committed value, with its type.
    pub committed: Option<(u8, Vec<u8>)>,
}

/// The change of the intent of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The key.
    pub key: Vec<u8>,
    /// The mark of the intent it had.
    pub replaces: Option<Hlc>,
    /// The version it leaves, at the mark its transaction committed at.
    pub commit: Option<(Hlc, IntentOp)>,
    /// The intent it leaves.
    pub intent: Option<Intent>,
    /// Whether the intent stays at the mark it had: another transaction is writing the key, and its value moves up only
    /// when that transaction writes again, so that a reader above the mark still finds it.
    pub stays: bool,
}

/// A transaction that commits with the entry that writes its values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Done {
    /// The transaction.
    pub txn: TxnId,
    /// The greatest key it had something in: a split leaves what says that it committed in the range that has it.
    pub reach: Vec<u8>,
}

/// What an intent of a row carries. An intent of 008 cannot be in the keys of SQL.
fn parts(current: &Current) -> (TxnId, RowIntent) {
    match &current.intent {
        Some((_, i)) => (i.txn, i.rows.clone().unwrap_or_default()),
        None => (NOBODY, RowIntent::default()),
    }
}

/// Those that hold a key and do not let `txn` lock it with `mode`.
#[must_use]
pub fn holders(current: &Current, txn: TxnId, mode: LockMode) -> Vec<Holder> {
    let Some((ts, intent)) = &current.intent else { return Vec::new() };
    let mut found: Vec<Holder> = Vec::new();
    for l in intent.rows.iter().flat_map(|r| &r.locks) {
        if l.txn == txn || !l.mode.conflicts(mode) {
            continue;
        }
        match found.iter_mut().find(|h| h.txn == l.txn) {
            Some(h) => h.mode = h.mode.max(l.mode),
            None => found.push(Holder { txn: l.txn, mode: l.mode, ts: *ts, ahead: false }),
        }
    }
    found
}

/// The one that is writing a key, as one that holds it.
fn writing(current: &Current, writer: TxnId) -> Vec<Holder> {
    let Some((ts, intent)) = &current.intent else { return Vec::new() };
    let locks = intent.rows.iter().flat_map(|r| &r.locks);
    let mode = locks.filter(|l| l.txn == writer).map(|l| l.mode).max();
    vec![Holder { txn: writer, mode: mode.unwrap_or(LockMode::NoKeyUpdate), ts: *ts, ahead: false }]
}

/// Adds a lock to those of a key, without those of the transaction that it makes useless. `false` when it had it.
fn add_lock(locks: &mut Vec<Lock>, by: &Writer, mode: LockMode) -> bool {
    let before = locks.len();
    locks.retain(|l| l.txn != by.txn || !is_undone(&by.undone, l.order));
    if locks.iter().any(|l| l.txn == by.txn && l.mode >= mode) {
        return locks.len() != before;
    }
    locks.retain(|l| l.txn != by.txn || l.mode > mode || l.order < by.order);
    locks.push(Lock { txn: by.txn, mode, order: by.order });
    true
}

/// Drops the values nobody can read any more: of those between two orders of `keep`, only the last is seen.
fn compact(values: &mut Vec<(u32, IntentOp)>, keep: &[u32]) {
    let period = |order: u32| keep.partition_point(|k| *k <= order);
    let last: Vec<bool> = (0..values.len())
        .map(|i| values.get(i + 1).is_none_or(|next| period(next.0) != period(values[i].0)))
        .collect();
    let mut it = last.into_iter();
    values.retain(|_| it.next().unwrap_or(true));
}

/// Faulty variant (009 T028): a key that has to be absent, as an entry of a unique index, is taken as free though another
/// transaction has its write on it.
pub(crate) fn taken_as_free(w: &RowWrite) -> bool {
    cfg!(teseladb_bug = "unique_ignores_intents") && w.expect == Expect::Absent
}

/// What a transaction finds in a key, and whether it wrote it itself. A batch sent again, because its answer was lost, looks
/// at what was there before itself: no other has its order.
fn found<'a>(current: &'a Current, by: &Writer) -> (Option<&'a Vec<u8>>, bool) {
    let row =
        current.intent.as_ref().filter(|(_, i)| i.txn == by.txn).and_then(|(_, i)| i.rows.as_ref());
    match row.and_then(|r| r.value(Some(by.order), &by.undone)) {
        Some(IntentOp::Put { value, .. }) => (Some(value), true),
        Some(IntentOp::Delete) => (None, true),
        None => (current.committed.as_ref().map(|(_, v)| v), false),
    }
}

/// What a key that a transaction locks has, when it was asked for or it is not what was expected.
#[must_use]
pub fn sight(current: &Current, by: &Writer, expect: &Expect, give: bool) -> Option<Sight> {
    if !give && *expect == Expect::Any {
        return None;
    }
    let writes =
        |i: &Intent| i.txn != by.txn && i.rows.as_ref().is_some_and(|r| !r.values.is_empty());
    if current.intent.as_ref().is_some_and(|(_, i)| writes(i)) {
        return Some(Sight::Unsure);
    }
    let (value, own) = found(current, by);
    let expected = match (expect, value) {
        (Expect::Any, _) | (Expect::Absent, None) => true,
        (Expect::Write(name), Some(v)) => v.starts_with(name),
        (Expect::Absent, Some(_)) | (Expect::Write(_), None) => false,
    };
    (give || !expected).then(|| Sight::Value { value: value.cloned(), own, expected })
}

/// Checks a write and gives the change it makes.
///
/// # Errors
///
/// Why it cannot be made.
pub fn write(current: &Current, by: &Writer, w: &RowWrite) -> Result<Change, Refusal> {
    let held = holders(current, by.txn, w.mode);
    if !held.is_empty() && !taken_as_free(w) {
        return Err(Refusal::Held(held));
    }
    let (writer, mut row) = parts(current);
    let of_another = writer != by.txn && !row.values.is_empty();
    if writer != by.txn {
        row.values.clear();
    }
    let (value, own) = found(current, by);
    // Faulty variant (033 T017): the write does not look at whether the row is still the one it was worked out from.
    match (&w.expect, value) {
        _ if cfg!(teseladb_bug = "row_check_skipped") => {}
        (Expect::Any, _) | (Expect::Absent, None) => {}
        (Expect::Absent, Some(v)) => return Err(Refusal::Exists(v.clone())),
        (Expect::Write(name), Some(v)) if v.starts_with(name) => {}
        (Expect::Write(_), v) => {
            return Err(Refusal::Changed { value: v.cloned(), own });
        }
    }
    // Whoever wrote the key may have committed already: its value is nowhere else until it is released. A write in a mode
    // that its lock lets through waits for that too.
    if of_another {
        return Err(Refusal::Held(writing(current, writer)));
    }
    row.values.retain(|(o, _)| !is_undone(&by.undone, *o) && *o != by.order);
    row.values.push((by.order, w.op.clone()));
    compact(&mut row.values, &by.keep);
    add_lock(&mut row.locks, by, w.mode);
    let intent = row.into_intent(by.txn);
    let replaces = current.intent.as_ref().map(|(ts, _)| *ts);
    Ok(Change { key: w.key.clone(), replaces, commit: None, intent, stays: false })
}

/// Locks a key: the change it makes, `None` when the transaction already held it so.
///
/// # Errors
///
/// Those that hold it.
pub fn lock(
    current: &Current,
    by: &Writer,
    key: &[u8],
    mode: LockMode,
) -> Result<Option<Change>, Vec<Holder>> {
    let held = holders(current, by.txn, mode);
    if !held.is_empty() {
        return Err(held);
    }
    let (writer, mut row) = parts(current);
    if !add_lock(&mut row.locks, by, mode) {
        return Ok(None);
    }
    let stays = !row.values.is_empty();
    let replaces = current.intent.as_ref().map(|(ts, _)| *ts);
    let intent = row.into_intent(writer);
    Ok(Some(Change { key: key.to_vec(), replaces, commit: None, intent, stays }))
}

/// Whether a key has what a transaction left in it.
#[must_use]
pub fn has_left(current: &Current, txn: TxnId, left: &Left) -> bool {
    let Some((_, intent)) = &current.intent else { return false };
    let Some(row) = &intent.rows else { return false };
    // The value and a lock taken later may have been in two entries, of which only one is there.
    let wrote = |order: u32| intent.txn == txn && row.values.iter().any(|(o, _)| *o == order);
    left.order.is_none_or(wrote) && row.locks.iter().any(|l| l.txn == txn && l.mode >= left.mode)
}

/// Whether a transaction may go on with a key it had something in: that is still there, or what it is asked to do again is.
#[must_use]
pub fn goes_on(current: &Current, by: &Writer, left: &Left) -> bool {
    let again = Left { order: Some(by.order), ..left.clone() };
    has_left(current, by.txn, left) || (left.order.is_some() && has_left(current, by.txn, &again))
}

/// Takes away what a transaction has in a key: the change it makes, `None` when it has nothing to take away.
#[must_use]
pub fn release(current: &Current, txn: TxnId, end: &RowEnd, key: &[u8]) -> Option<Change> {
    let (writer, mut row) = parts(current);
    if !row.holds(writer, txn) {
        return None;
    }
    let before = row.clone();
    let mut commit = None;
    match end {
        RowEnd::Undone(undone) => {
            row.locks.retain(|l| l.txn != txn || !is_undone(undone, l.order));
            if writer == txn {
                row.values.retain(|(o, _)| !is_undone(undone, *o));
            }
        }
        RowEnd::Handed(to, order) => {
            for l in row.locks.iter_mut().filter(|l| l.txn == txn) {
                (l.txn, l.order) = (*to, *order);
            }
        }
        RowEnd::Committed(..) | RowEnd::Aborted => {
            row.locks.retain(|l| l.txn != txn);
            if writer == txn {
                if let RowEnd::Committed(ts, undone) = end {
                    commit = row.value(None, undone).map(|op| (*ts, op.clone()));
                }
                row.values.clear();
            }
        }
    }
    if row == before {
        return None;
    }
    let stays = !row.values.is_empty();
    let replaces = current.intent.as_ref().map(|(ts, _)| *ts);
    let intent = row.into_intent(writer);
    Some(Change { key: key.to_vec(), replaces, commit, intent, stays })
}
