//! What the store asks of the ranges (032, contracts/kv.md). 033 implements it over the transactions and the router;
//! [`memory`] is the double of the tests. A method that waits does so inside.

pub mod memory;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_keys::Hlc;
use teseladb_lsm::Columns;
use teseladb_range::pushdown::{Page, Program};
use teseladb_rel_core::services::{Direction, RowLock, WaitPolicy};
use teseladb_rel_core::usage::Usage;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_types::sampling::Reservoir;

use crate::index::derived::Derived;

pub use teseladb_keys::rel::whole;

/// Which writes a read sees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum See {
    /// Those committed at or before the mark, and those the transaction made in orders before `order`.
    #[default]
    Snapshot,
    /// The last one committed, or the last one of the transaction itself.
    Latest,
    /// The same, and those other transactions have not committed yet, which come with who is writing them.
    Dirty,
}

/// Where a read or a write is in time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadAt {
    /// The transaction, 0 outside any.
    pub txn: u64,
    /// The mark of its snapshot.
    pub mark: Hlc,
    /// The order of the command inside the transaction. What it writes takes this order.
    pub order: u32,
    /// Which writes are seen.
    pub see: See,
}

impl ReadAt {
    /// The same moment, seeing other writes.
    #[must_use]
    pub fn seeing(self, see: See) -> ReadAt {
        ReadAt { see, ..self }
    }
}

/// The name of a write: two reads that give the same version of a key read the same write. Its bytes mean nothing here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Version(pub [u8; 16]);

/// A value read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvValue {
    /// Its bytes.
    pub bytes: Rc<[u8]>,
    /// The write that left it.
    pub version: Version,
    /// The transaction that is writing it, when it is another one and has not finished. Only [`See::Dirty`] gives one.
    pub pending: Option<u64>,
}

/// An interval of keys, without its end.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    /// The first key.
    pub start: Vec<u8>,
    /// The first key out.
    pub end: Vec<u8>,
}

impl Span {
    /// The keys that start with a prefix.
    pub fn prefix(prefix: Vec<u8>) -> Span {
        let (start, end) = whole(prefix);
        Span { start, end }
    }

    /// Whether it has no key.
    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }

    /// Whether a key is in it.
    pub fn contains(&self, key: &[u8]) -> bool {
        self.start.as_slice() <= key && key < self.end.as_slice()
    }
}

/// How a span is read.
#[derive(Clone, Debug, Default)]
pub struct ScanOpts {
    /// The direction.
    pub direction: Direction,
    /// About how many keys will be read, to ask for no more at a time; 0 is unknown.
    pub limit: u64,
}

/// A scan of a span.
pub trait KvCursor {
    /// The next key with its value.
    fn next(&mut self) -> SqlResult<Option<(Vec<u8>, KvValue)>>;
}

/// What a scan by columns gives.
#[derive(Clone, Debug)]
pub enum KvPiece {
    /// A row by itself.
    Row(Vec<u8>, KvValue),
    /// The rows of a block, by their columns ([`Columns::rows`]).
    Columns(Columns),
}

/// A scan by columns of a span, in the order of its keys.
pub trait KvPieces {
    /// What comes next.
    fn next(&mut self) -> SqlResult<Option<KvPiece>>;
}

/// What a program makes of the rows of a span, by pages in the order of its keys. The place to go on from that a page says is
/// for whoever reads them, not for whoever asks.
pub trait KvPages {
    /// The next page.
    fn next(&mut self) -> SqlResult<Option<Page>>;
}

/// A key that changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvChange {
    /// The key.
    pub key: Vec<u8>,
    /// Its value now, `None` when it was removed.
    pub value: Option<KvValue>,
    /// Whether the transaction itself wrote it: others do not see it, and it may be undone.
    pub own: bool,
}

/// How far goes what someone keeps of a span, as [`KvChanges::upto`] gave it; the default one is of who has nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// Every change up to this mark is there. It may be below the mark it was read at: a transaction that had not ended wrote
    /// before it, and may commit after.
    pub from: Hlc,
    /// Nothing there is of after this mark: a snapshot of before may not see it all.
    pub seen: Hlc,
}

/// What changed in a span since it was kept, in the order of the keys. A key may come again with the value it already had. One that
/// others changed and the transaction itself wrote comes twice, its own value the last.
pub trait KvChanges {
    /// The next key.
    fn next(&mut self) -> SqlResult<Option<KvChange>>;
    /// Once it has given all, how far it goes with what was kept before, to ask with the next time. `None` when the history
    /// was collected while it was read: what it gave is not all.
    fn upto(&self) -> Option<Kept>;
}

/// What a write needs to find.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Expect {
    /// Anything.
    #[default]
    Any,
    /// No value: neither committed nor of the transaction itself.
    Absent,
    /// The value this write left.
    Version(Version),
}

/// A write of a key.
#[derive(Clone, Debug)]
pub struct Op {
    /// The key.
    pub key: Vec<u8>,
    /// Its new value; `None` removes it.
    pub value: Option<Rc<[u8]>>,
    /// What it needs to find.
    pub expect: Expect,
    /// The lock it takes against those who lock the key: a change that leaves the key of a row is `NoKeyUpdate`.
    pub lock: RowLock,
}

/// Writes that go together: all of them or none.
#[derive(Clone, Debug, Default)]
pub struct WriteBatch {
    /// Who writes and when. `see` is not looked at.
    pub at: ReadAt,
    /// The writes, a key once at most.
    pub ops: Vec<Op>,
    /// What to do when another transaction holds one of the keys.
    pub wait: WaitPolicy,
    /// Whether it commits by itself and at once, whatever becomes of the transaction. If that one already holds one of the
    /// keys, the batch goes with it.
    pub apart: bool,
}

impl WriteBatch {
    /// Adds a value without conditions.
    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.add(key, Some(value), Expect::Any);
    }

    /// Removes a key.
    pub fn delete(&mut self, key: Vec<u8>) {
        self.add(key, None, Expect::Any);
    }

    /// Adds a write with a condition.
    pub fn add(&mut self, key: Vec<u8>, value: Option<Vec<u8>>, expect: Expect) {
        self.ops.push(Op { key, value: value.map(Rc::from), expect, lock: RowLock::Update });
    }
}

/// What came of a batch. `op` is the place of the first write, in order, that could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KvWrite {
    /// All of it is written, with this version.
    Done(Version),
    /// The key already had a value, committed or of the transaction itself.
    Exists {
        /// The write.
        op: usize,
        /// The value.
        value: KvValue,
    },
    /// Another write came after the version expected.
    Changed {
        /// The write.
        op: usize,
        /// The value now; `None` when it was removed.
        value: Option<KvValue>,
        /// Whether the transaction itself made that write.
        own: bool,
    },
    /// Another transaction holds the key and the caller does not wait.
    Blocked {
        /// The write.
        op: usize,
    },
}

/// What came of locking a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockOutcome {
    /// The transaction holds it.
    Locked,
    /// Another transaction does and the caller does not wait.
    Blocked,
}

/// What came of locking a key that has to be as a write left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockedAs {
    /// The transaction holds it, and it is as that write left it.
    Same,
    /// The transaction holds it, and this is what it has.
    Other(Option<KvValue>),
    /// Another transaction does and the caller does not wait.
    Blocked,
}

/// Where a span is and how much it holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpanStats {
    /// The node that leads each of its ranges, in the order of the keys.
    pub leaders: Vec<u64>,
    /// The node of the session; 0 when it is not known.
    pub here: u64,
    /// About how many keys.
    pub keys: u64,
    /// Their bytes in the disks, of one copy.
    pub bytes: u64,
}

/// The part of a span that a range has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KvPart {
    /// Its first key.
    pub start: Vec<u8>,
    /// Where it ends.
    pub end: Vec<u8>,
    /// The node that leads it, as far as this one knows.
    pub leader: Option<u64>,
    /// Whether that node is the one of the session.
    pub here: bool,
    /// How many pieces of about a block it has, one at least.
    pub pieces: u64,
}

/// Some keys of a span chosen at random.
#[derive(Clone, Debug, Default)]
pub struct KvSample {
    /// The keys with their values, in their order.
    pub keys: Vec<(Vec<u8>, KvValue)>,
    /// About how many keys the span has.
    pub total: f64,
}

/// Chooses at random some of the keys of a scan: how many, and with which seed.
pub fn choose(cursor: &mut dyn KvCursor, (most, seed): (usize, u64)) -> SqlResult<KvSample> {
    let mut chosen = Reservoir::new(seed, most);
    let mut keys: Vec<(Vec<u8>, KvValue)> = Vec::new();
    while let Some(entry) = cursor.next()? {
        match chosen.place() {
            Some(place) if place < keys.len() => keys[place] = entry,
            Some(_) => keys.push(entry),
            None => {}
        }
    }
    keys.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(KvSample { keys, total: chosen.seen() })
}

/// The place of a write in a transaction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// The transaction.
    pub txn: u64,
    /// Its order.
    pub order: u32,
    /// The orders something may still read before: the savepoints, the snapshots open and the command in course. `None`
    /// is any of them.
    pub keep: Option<Vec<u32>>,
}

/// The ranges, as one session sees them.
pub trait Kv {
    /// The value of a key.
    fn get(&mut self, key: &[u8], at: ReadAt) -> SqlResult<Option<KvValue>>;
    /// The values of several, each in its place.
    fn get_many(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<Option<KvValue>>>;
    /// The keys of a span with their values.
    fn scan(&mut self, span: Span, at: ReadAt, opts: ScanOpts) -> SqlResult<Box<dyn KvCursor>>;
    /// The rows of a span, those the ranges have by columns in whole blocks. `None` when they only give them one by one.
    fn scan_columns(&mut self, span: Span, at: ReadAt) -> SqlResult<Option<Box<dyn KvPieces>>>;
    /// What a program makes of the rows of a span where they are (FR-008). `None` when it has to be done here.
    fn work(
        &mut self,
        span: Span,
        at: ReadAt,
        program: &Rc<Program>,
    ) -> SqlResult<Option<Box<dyn KvPages>>>;
    /// The keys of a span whose value at the snapshot is of after it was kept: all there are, for who has nothing. What the
    /// transaction itself wrote comes whole every time. `at.see` is not looked at. `None` when the history from there on was
    /// collected, or the snapshot is of before what was kept: never for who has nothing.
    fn changes(
        &mut self,
        span: Span,
        since: Kept,
        at: ReadAt,
    ) -> SqlResult<Option<Box<dyn KvChanges>>>;
    /// The rows of the indexes of a search that the sessions of the core share; `None` where they share none, and each search
    /// makes its own.
    fn derived(&mut self) -> Option<Rc<Derived>> {
        None
    }
    /// Writes a batch.
    fn write(&mut self, batch: WriteBatch) -> SqlResult<KvWrite>;
    /// Locks keys until the transaction ends.
    fn lock(
        &mut self,
        keys: &[Vec<u8>],
        at: ReadAt,
        mode: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<Vec<LockOutcome>>;
    /// Locks a key until the transaction ends, and says whether its last value is still the one of a write: whoever has that
    /// value does not read it again.
    fn lock_as(
        &mut self,
        key: &[u8],
        at: ReadAt,
        (mode, wait): (RowLock, WaitPolicy),
        version: Version,
    ) -> SqlResult<LockedAs> {
        if self.lock(&[key.to_vec()], at, mode, wait)?.contains(&LockOutcome::Blocked) {
            return Ok(LockedAs::Blocked);
        }
        let value = self.get(key, at.seeing(See::Latest))?;
        Ok(match value {
            Some(value) if value.version == version => LockedAs::Same,
            value => LockedAs::Other(value),
        })
    }
    /// Lets go of the last lock taken of a key, before the transaction ends: there was nothing to hold.
    fn unlock(&mut self, _key: &[u8], _: ReadAt) -> SqlResult<()> {
        Ok(())
    }
    /// Waits for another transaction to finish; `false` when it has not and the caller does not wait.
    fn wait_for(&mut self, at: ReadAt, txn: u64, wait: WaitPolicy) -> SqlResult<bool>;
    /// Adds to the counter of a key, outside any transaction, and gives what it had: the caller has the numbers from there
    /// on for itself, also if its transaction is undone.
    fn reserve(&mut self, key: &[u8], count: u64) -> SqlResult<u64>;
    /// What the counter of a key has. To ask takes no number.
    fn counted(&mut self, key: &[u8]) -> SqlResult<u64>;
    /// What some counters have, or a little more: all of them in one read, for who only needs to know that they are low.
    fn counted_at_most(&mut self, keys: &[Vec<u8>], _: ReadAt) -> SqlResult<Vec<u64>> {
        keys.iter().map(|key| self.counted(key)).collect()
    }
    /// Removes what a span has, outside any transaction, once nobody reads it any more. The ranges remove each key with a
    /// version of its own, so a read at a mark of before still finds it while they keep their history; the store in
    /// memory of the tests keeps none.
    fn clear(&mut self, span: Span) -> SqlResult<()>;
    /// Asks for the ranges that are cut inside a span that [`Kv::clear`] left without anything to be joined, and gives how
    /// many of those cuts are still there: whoever frees the span comes back until there are none (FR-018). A store that
    /// is not cut into ranges has none.
    fn join_ranges(&mut self, _: &Span) -> SqlResult<usize> {
        Ok(0)
    }
    /// Some keys of a span chosen at random with their values, `most` or all if there are fewer, in the order of the keys.
    /// Ranges with many blocks give those of some of them; the same seed chooses the same ones.
    fn sample(&mut self, span: Span, at: ReadAt, how: (usize, u64)) -> SqlResult<KvSample> {
        choose(&mut *self.scan(span, at, ScanOpts::default())?, how)
    }
    /// The next place of the transaction for a write that is not of the ranges: the tables of the session take it, and the
    /// commands after see what was written with it, so it cannot be the order at which the command in course reads.
    fn place(&mut self, at: ReadAt) -> SqlResult<Place>;
    /// The blocks read and written, and what went to the log, since the last time this was asked: the store adds it to the
    /// [`Usage`] of the session.
    fn used(&mut self) -> Usage {
        Usage::default()
    }
    /// Where a span is and how much it holds.
    fn stats(&mut self, span: &Span) -> SqlResult<SpanStats>;
    /// The same for a plan, which needs its pages and not each row: it may be of a while ago, when nothing written since
    /// changes the plan.
    fn about(&mut self, span: &Span) -> SqlResult<SpanStats> {
        self.stats(span)
    }
    /// The nodes that lead the ranges of a span ([`SpanStats::leaders`]), for who does not ask how much it holds.
    fn leaders(&mut self, span: &Span) -> SqlResult<Vec<u64>> {
        Ok(self.about(span)?.leaders)
    }
    /// The parts of a span that each range has, in order; none when it is not known.
    fn parts(&mut self, _: &Span) -> SqlResult<Vec<KvPart>> {
        Ok(Vec::new())
    }
    /// The keys where some pieces of a part start, by their places in it, which go up. One that is no longer there is left out.
    fn part_cuts(&mut self, _: &KvPart, _places: &[u64]) -> SqlResult<Vec<Vec<u8>>> {
        Ok(Vec::new())
    }
}

/// The ranges as a session shares them between the calls of the store.
pub type KvHandle = Rc<RefCell<dyn Kv>>;

/// Adds what the ranges have read and written to what the session has.
pub fn account(s: &mut Session, kv: &KvHandle) {
    let used = kv.borrow_mut().used();
    if used != Usage::default() {
        let all = s.slot::<Usage>();
        *all = all.plus(used);
    }
}

/// Gives the store the ranges of a session and where its statement is in time.
pub trait KvSource {
    /// The ranges. Each session has its own handle, which a wait can hold.
    fn kv(&self, s: &mut Session) -> SqlResult<KvHandle>;
    /// The active snapshot, with the order of the command in course.
    fn at(&self, s: &mut Session) -> SqlResult<ReadAt>;
}
