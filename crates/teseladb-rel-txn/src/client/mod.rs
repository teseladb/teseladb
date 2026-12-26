//! A transaction over the ranges (033 FR-001 to FR-004, FR-009): what it wrote, what it undid, what it read and how it
//! ends. It knows nothing of the session: the levels of isolation and the blocks are above it.

pub(crate) mod attempt;
mod flying;
pub mod ids;
mod mark;
pub mod orders;
mod prepared;
mod pulse;
mod read;
pub mod reads;
pub mod stamps;
mod wait;
mod write;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::{Bound, Range};
use std::rc::{Rc, Weak};

use teseladb_hlc::Hlc;
use teseladb_range::host::{RangeError, Reply, TxnOp};
use teseladb_range::intents::{ABANDONED_AFTER_MS, TxnId, TxnRecord, TxnStatus, record_key, succ};
use teseladb_range::push::{Known, RowView, TxnView};
use teseladb_range::rows::record::RecordChange;
use teseladb_range::rows::{RowEnd, RowOp, RowReply, Span, Undone};
use teseladb_rel_core::error::{SqlError, SqlResult};
use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::states;

use crate::port::{Ask, Cluster, CommitWay};
use crate::size::Measurer;
use crate::stall::Stall;
use flying::Flying;
use ids::{holder_id, txn_id};
use orders::{Exhausted, Orders};

pub use mark::Mark;
pub use pulse::{Pulse, Pulses};
pub(crate) use read::value;
pub use read::{Rows, Value};
pub use wait::{Taken, Waits};
pub use write::{Locked, Name, Put, Wants, Written};

/// The most keys of one request: its entry has to fit in the log.
const KEYS: usize = 1_000;
/// How many times something that has to be tried again is, before the statement fails.
const TRIES: usize = 10_000;
/// For how long after its record heard of it nobody can have undone the transaction, whatever the clocks differ.
const STANDS_MS: u64 = ABANDONED_AFTER_MS / 2;

/// The transaction once it has a number.
#[derive(Clone, Copy, Debug)]
struct Own {
    /// Its number, 0 for one that holds what outlives the transactions of its session.
    xid: u64,
    id: TxnId,
}

/// A transaction.
pub struct Client {
    cluster: Rc<dyn Cluster>,
    own: Option<Own>,
    /// The orders of its writes.
    pub orders: Orders,
    /// The keys with something of its own, with the order of the last thing.
    keys: BTreeMap<Vec<u8>, u32>,
    /// What its record has to hear, which has the same keys as the record keeps them.
    pulse: Rc<Pulse>,
    /// What it left in them that may still be lost with a leader.
    flying: Flying,
    /// Whether something of it may be in the logs of the ranges, and not only in the memory of their leaders.
    in_log: bool,
    /// Where it may have committed with one entry, once that was sent.
    may_be_done: Option<Vec<u8>>,
    /// The way of that commit: with an entry in its only range, or with one in each of several (FR-022).
    way: CommitWay,
    /// The last one that it was told of that ended without a record.
    over: Option<u64>,
    /// Whether it wrote something, and not only took locks.
    wrote: bool,
    /// Whether it wrote something since its reads were last looked at.
    unproved: bool,
    /// The highest mark of what it wrote: it commits at it or above.
    floor: Hlc,
    /// The lowest one: a write sent again only goes up.
    first: Option<Hlc>,
    /// What it learned of others, and the mark up to which those pushed commit above.
    known: BTreeMap<TxnId, Known>,
    pushed_to: Hlc,
    undone: BTreeMap<TxnId, Undone>,
    /// How many the session had before this one, if it is not a transaction of SQL: it holds what outlives them.
    holder: Option<u32>,
    /// The number of the transaction it reads for, 0 if that one has none: it does nothing else.
    reads_for: Option<u64>,
    /// When the record of that one had last heard of it.
    heard: Hlc,
    /// The other one of the session, which has to go on while this one waits.
    partner: Weak<RefCell<Client>>,
    /// The wait in course.
    stall: Stall,
    /// The attempt to end a prepared transaction that it is.
    trying: Option<attempt::Trying>,
    /// The versions of the schemas its session works at, which it tells when it waits.
    schema: SchemaInUse,
}

fn serialization(message: &str) -> SqlError {
    SqlError::new(states::T_R_SERIALIZATION_FAILURE, message)
}

/// The error of one whose reads do not stand.
pub(crate) fn dependencies() -> SqlError {
    let message = "could not serialize access due to read/write dependencies among transactions";
    serialization(message).hint("The transaction might succeed if retried.")
}

/// The error of a transaction another node undid because it said nothing for too long.
fn lost() -> SqlError {
    serialization("the transaction was undone because its node did not answer")
}

/// The error of who undoes a transaction whose commit was made, though its answer was lost.
fn already_committed() -> SqlError {
    let message = "the transaction had already committed";
    SqlError::new(states::TRANSACTION_RESOLUTION_UNKNOWN, message)
}

/// The error of what the range could not do, once trying again is of no use.
fn failed(e: &RangeError) -> SqlError {
    match e {
        RangeError::NoSuchTransaction => lost(),
        // The history of its mark is gone: with a new one it can go on.
        RangeError::SnapshotTooOld => serialization("snapshot too old"),
        RangeError::TooLarge => {
            SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "the write does not fit in one entry")
        }
        RangeError::ExceededMemory { .. } => SqlError::new(states::OUT_OF_MEMORY, "out of memory"),
        other => SqlError::new(
            states::CANNOT_CONNECT_NOW,
            format!("the range did not answer: {other:?}"),
        ),
    }
}

/// Whether a request may be sent again as it is, once the routes are looked up again if it says so.
fn again(e: &RangeError) -> bool {
    matches!(
        e,
        RangeError::NotLeader { .. }
            | RangeError::Timeout
            | RangeError::Overloaded
            | RangeError::OutOfRange
            | RangeError::EntryLost
            | RangeError::Unavailable
    )
}

impl From<Exhausted> for SqlError {
    fn from(_: Exhausted) -> SqlError {
        SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            "cannot have more than 2^32-2 commands in a transaction",
        )
    }
}

impl Client {
    /// A transaction that has done nothing.
    pub fn new(cluster: Rc<dyn Cluster>) -> Client {
        Client {
            cluster,
            own: None,
            orders: Orders::default(),
            keys: BTreeMap::new(),
            pulse: Rc::default(),
            flying: Flying::default(),
            in_log: false,
            may_be_done: None,
            way: CommitWay::OneRange,
            over: None,
            wrote: false,
            unproved: false,
            floor: Hlc { physical: 0, logical: 0 },
            first: None,
            known: BTreeMap::new(),
            pushed_to: Hlc { physical: 0, logical: 0 },
            undone: BTreeMap::new(),
            holder: None,
            reads_for: None,
            heard: Hlc { physical: 0, logical: 0 },
            partner: Weak::new(),
            stall: Stall::default(),
            trying: None,
            schema: SchemaInUse::default(),
        }
    }

    /// One that holds what outlives the transactions of its session. It has no number.
    pub fn holder(cluster: Rc<dyn Cluster>) -> Client {
        Client { holder: Some(0), ..Client::new(cluster) }
    }

    /// One that only reads, as another transaction does: what that one wrote below an order is its own.
    pub fn reader(cluster: Rc<dyn Cluster>, xid: u64, orders: Orders) -> Client {
        Client { reads_for: Some(xid), orders, ..Client::new(cluster) }
    }

    /// Whether it only reads for another transaction.
    pub fn is_reader(&self) -> bool {
        self.reads_for.is_some()
    }

    /// Whose writes are its own.
    fn whose(&self) -> Option<TxnId> {
        let other = || self.reads_for.filter(|xid| *xid != 0).map(txn_id);
        self.own.map(|o| o.id).or_else(other)
    }

    /// Joins the two of a session: while one waits or works, the other goes on.
    pub fn pair(a: &Rc<RefCell<Client>>, b: &Rc<RefCell<Client>>) {
        a.borrow_mut().partner = Rc::downgrade(b);
        b.borrow_mut().partner = Rc::downgrade(a);
    }

    /// A short transaction in the middle of another of the session, which goes on while this one waits.
    pub fn within(outer: &Rc<RefCell<Client>>) -> Client {
        let (cluster, schema) = {
            let outer = outer.borrow();
            (outer.cluster.clone(), outer.schema.clone())
        };
        Client { partner: Rc::downgrade(outer), schema, ..Client::new(cluster) }
    }

    /// Whether it wrote or locked a key, though it may have undone it.
    pub fn has_touched(&self, key: &[u8]) -> bool {
        self.keys.contains_key(key)
    }

    /// Whether it wrote or locked a key of an interval, up to the last one without an end.
    fn has_touched_in(&self, (start, end): (&[u8], &[u8])) -> bool {
        let next = self.keys.range::<[u8], _>((Bound::Included(start), Bound::Unbounded)).next();
        next.is_some_and(|(key, _)| end.is_empty() || key.as_slice() < end)
    }

    /// [`Client::view`] for what an interval holds: where it wrote nothing, nobody looks for it. One that reads for another
    /// does not know where that one wrote.
    pub(crate) fn view_in(&self, span: (&[u8], &[u8])) -> TxnView {
        let mut view = self.view(None);
        view.rows.elsewhere = self.own.is_some() && !self.has_touched_in(span);
        view
    }

    /// The transaction and what it undid, if it wrote or locked something in an interval.
    pub(crate) fn whose_in(&self, span: (&[u8], &[u8])) -> Option<Measurer> {
        let id = self.whose().filter(|_| self.has_touched_in(span))?;
        Some((id, self.orders.undone().clone()))
    }

    fn beat_partner(&self) -> SqlResult<()> {
        // One that is borrowed is doing something, which already says that it goes on.
        match self.partner.upgrade().as_ref().and_then(|p| p.try_borrow_mut().ok()) {
            Some(mut partner) => partner.beat(),
            None => Ok(()),
        }
    }

    /// Shares the versions of the schemas its session works at, which it lets go of before it waits.
    pub(crate) fn works_at(&mut self, schema: SchemaInUse) {
        self.schema = schema;
    }

    /// The cluster.
    pub fn cluster(&self) -> &dyn Cluster {
        &*self.cluster
    }

    /// Its number, if it has one.
    pub fn xid_if_any(&self) -> Option<u64> {
        self.own.map(|o| o.xid).or(self.reads_for).filter(|xid| *xid != 0)
    }

    /// Its number, taken on first use.
    pub fn xid(&mut self) -> SqlResult<u64> {
        Ok(self.own()?.xid)
    }

    /// The transaction with its number.
    fn own(&mut self) -> SqlResult<Own> {
        if let Some(own) = self.own {
            return Ok(own);
        }
        if self.is_reader() {
            let message = "cannot assign transaction IDs during a parallel operation";
            return Err(SqlError::new(states::INVALID_TRANSACTION_STATE, message));
        }
        let (xid, id) = match self.holder {
            Some(nth) => (0, holder_id(self.cluster.session(), nth)),
            None => {
                let xid = self.cluster.assign_xid()?;
                (xid, txn_id(xid))
            }
        };
        let now = self.cluster.now();
        // From here on the number is of this transaction: whatever fails, its end gives it back.
        let own = Own { xid, id };
        self.goes_on(own, now, None);
        if self.may_fly() { Ok(own) } else { self.has_record() }
    }

    /// The transaction with its number and its record, which it makes the first time that something needs it.
    ///
    /// # Errors
    ///
    /// Another node undid it.
    fn has_record(&mut self) -> SqlResult<Own> {
        let own = self.own()?;
        if self.pulse.is_recorded() {
            return Ok(own);
        }
        // If it is lost with its leader, the commit finds no record. A holder has no commit.
        let (begin, soon) = (self.pulse.first(), self.may_fly());
        let r = self.record_of(own.id, begin, soon)?.map_err(|e| failed(&e))?;
        if r.status != TxnStatus::Pending {
            return Err(lost());
        }
        self.pulse.recorded();
        Ok(own)
    }

    /// From here on it is a transaction, which has to say that it goes on: the cluster does, whatever it waits for.
    fn goes_on(&mut self, own: Own, now: Hlc, attempt: Option<u32>) {
        self.own = Some(own);
        self.pulse.begin(own.id, now, attempt);
        self.cluster.keep_alive(&self.pulse);
    }

    /// The keys with something of its own and what it undid, for a change of its record that is about to go.
    fn left(&self) -> (Vec<Span>, Undone) {
        let undone = self.orders.undone().clone();
        self.pulse.undid(&undone);
        (self.pulse.spans().intervals(), undone)
    }

    /// Waits until nothing that says that it goes on is on its way to its record.
    fn unsaid(&self) -> SqlResult<()> {
        while self.pulse.is_sent() {
            self.cluster.sleep_ms(1)?;
        }
        Ok(())
    }

    /// Changes its record. A change sent twice leaves it as one does.
    fn record(&mut self, op: RecordChange) -> SqlResult<Result<TxnRecord, RangeError>> {
        let Some(own) = self.own else {
            return Err(SqlError::internal("a transaction without a number has no record"));
        };
        self.record_of(own.id, op, false)
    }

    /// Changes the record of a transaction; with `soon` it is enough that its leader has the change in its log.
    fn record_of(
        &self,
        txn: TxnId,
        op: RecordChange,
        soon: bool,
    ) -> SqlResult<Result<TxnRecord, RangeError>> {
        let ask = change_of(txn, op);
        match self.answered(ask, soon)? {
            Ok(Reply::Record(r)) => Ok(Ok(r)),
            Ok(other) => Err(unexpected(&other)),
            Err(e @ (RangeError::ReadUncertain { .. } | RangeError::NoSuchTransaction)) => {
                Ok(Err(e))
            }
            Err(e) => Err(failed(&e)),
        }
    }

    /// Sends a request that may be sent twice until it is answered.
    fn one(&self, at: Vec<u8>, op: TxnOp) -> SqlResult<Result<Reply, RangeError>> {
        self.answered(Ask { at, op }, false)
    }

    fn answered(&self, ask: Ask, soon: bool) -> SqlResult<Result<Reply, RangeError>> {
        for _ in 0..TRIES {
            let answer = match soon {
                true => self.cluster.send_soon(vec![ask.clone()])?.pop(),
                false => self.cluster.send(vec![ask.clone()])?.pop(),
            };
            match answer {
                Some(Err(e)) if again(&e) => self.pause(&ask.at, &e)?,
                Some(answer) => return Ok(answer),
                None => return Err(SqlError::internal("a request without an answer")),
            }
        }
        Err(failed(&RangeError::Timeout))
    }

    /// What to do before sending something again to the range of a key. A node may answer at once that a range has no
    /// leader: some time has to pass until there is one.
    fn pause(&self, at: &[u8], e: &RangeError) -> SqlResult<()> {
        match e {
            RangeError::OutOfRange => self.cluster.forget_route(at),
            _ => self.cluster.sleep_ms(1)?,
        }
        Ok(())
    }

    /// Cuts keys, in order, by the range that holds them.
    fn by_range(&self, keys: &[Vec<u8>]) -> SqlResult<Vec<Range<usize>>> {
        let mut parts = Vec::new();
        let mut start = 0;
        while let Some(first) = keys.get(start) {
            let end = self.cluster.range_end(first)?;
            let inside = |k: &Vec<u8>| end.is_empty() || *k < end;
            let n = keys[start..].iter().take(KEYS).take_while(|k| inside(k)).count().max(1);
            parts.push(start..start + n);
            start += n;
        }
        Ok(parts)
    }

    /// What a reader at a mark knows.
    pub(crate) fn view(&self, seen: Option<u32>) -> TxnView {
        let mut undone = self.undone.clone();
        let own = self.whose();
        if let Some(id) = own {
            undone.insert(id, self.orders.undone().clone());
        }
        let rows = RowView { below: seen, undone, elsewhere: false };
        TxnView { own, known: self.known.clone(), rows }
    }

    /// Keeps what a record says of a transaction.
    fn learn(&mut self, r: &TxnRecord) -> Known {
        let known = match r.status {
            TxnStatus::Pending => Known::Pushed,
            TxnStatus::Committed => Known::Committed(r.commit_ts),
            TxnStatus::Aborted => Known::Aborted,
        };
        self.known.insert(r.txn, known);
        if let Some(sql) = r.sql.as_ref().filter(|s| !s.undone.is_empty()) {
            self.undone.insert(r.txn, sql.undone.clone());
        }
        known
    }

    /// Forgets those pushed below a mark: they may commit at or below it.
    fn look_from(&mut self, at: Hlc) {
        if at > self.pushed_to {
            self.known.retain(|_, k| *k != Known::Pushed);
            self.pushed_to = at;
        }
    }

    /// Learns how a transaction is and makes it commit above a mark, if it does.
    fn push_above(&mut self, txn: TxnId, at: Hlc) -> SqlResult<TxnRecord> {
        let ask = self.push_of(txn, at);
        let answer = self.answered(ask, false)?;
        self.pushed(answer)
    }

    /// [`push_above`](Client::push_above) for some transactions at once, each one in its place.
    fn push_all_above(&mut self, txns: &[TxnId], at: Hlc) -> SqlResult<Vec<TxnRecord>> {
        if let [txn] = txns {
            return Ok(vec![self.push_above(*txn, at)?]);
        }
        let asks: Vec<Ask> = txns.iter().map(|txn| self.push_of(*txn, at)).collect();
        let answers = self.cluster.send(asks)?;
        let mut records = Vec::with_capacity(txns.len());
        for (txn, answer) in txns.iter().zip(answers) {
            records.push(match answer {
                Err(e) if again(&e) => self.push_above(*txn, at)?,
                answer => self.pushed(answer)?,
            });
        }
        Ok(records)
    }

    fn push_of(&mut self, txn: TxnId, at: Hlc) -> Ask {
        self.look_from(at);
        Ask { at: record_key(txn), op: TxnOp::PushByRead { txn, at: self.pushed_to } }
    }

    /// Learns what a push found out.
    fn pushed(&mut self, answer: Result<Reply, RangeError>) -> SqlResult<TxnRecord> {
        match answer {
            Ok(Reply::Record(r)) => {
                self.learn(&r);
                Ok(r)
            }
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// Tells its record it goes on, when it is time, and that of the other one of its session. Whatever waits calls it.
    ///
    /// # Errors
    ///
    /// Another node undid one of them.
    pub fn beat(&mut self) -> SqlResult<()> {
        // The other one goes on even if this one was undone.
        self.beat_own().and(self.beat_partner())
    }

    fn beat_own(&mut self) -> SqlResult<()> {
        let now = self.cluster.now();
        if self.own.is_none() || !self.pulse.is_due(now) {
            return Ok(());
        }
        if self.trying.is_some() {
            self.attempting()?;
        } else {
            self.has_record()?;
            let (spans, undone) = self.left();
            match self.record(RecordChange::Heartbeat { spans, undone })? {
                Ok(r) if r.status == TxnStatus::Pending => {}
                Ok(_) => return Err(lost()),
                Err(e) => return Err(failed(&e)),
            }
        }
        // Only once its record has it: one that was undone finds it out each time that it is asked.
        self.pulse.beat(now);
        Ok(())
    }

    /// Says that the transaction goes on after something it did in the ranges, and finds out whether it does: what a read
    /// did not find may be what whoever undid the transaction took away.
    ///
    /// # Errors
    ///
    /// Another node undid it, so the answer does not count.
    pub(super) fn go_on(&mut self) -> SqlResult<()> {
        match self.reads_for.filter(|xid| *xid != 0) {
            Some(xid) => self.stands(txn_id(xid)),
            None => self.beat(),
        }
    }

    /// Whether the transaction it reads for goes on, which is the one that says so to its record.
    fn stands(&mut self, txn: TxnId) -> SqlResult<()> {
        if self.cluster.now().physical < self.heard.physical.saturating_add(STANDS_MS) {
            return Ok(());
        }
        match self.one(record_key(txn), TxnOp::ReadRecord { txn })? {
            Ok(Reply::Record(r)) if r.status != TxnStatus::Aborted => {
                self.heard = r.heartbeat_ts;
                Ok(())
            }
            Ok(Reply::Record(_)) => Err(lost()),
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// Goes back to its last savepoint: what was written and locked since goes.
    pub fn undo(&mut self) -> SqlResult<()> {
        let Some(gone) = self.orders.undo() else { return Ok(()) };
        self.take_away(gone)
    }

    /// Takes away what it left with some orders. The record has them first: whoever finds one of its values from then on
    /// knows it does not count (`spec/tla/Savepoints.tla`).
    fn take_away(&mut self, gone: (u32, u32)) -> SqlResult<()> {
        self.flying.forget(gone);
        if self.pulse.spans().is_empty() {
            return Ok(());
        }
        let (spans, undone) = self.left();
        // One that says less and comes later would bring back what it undoes here.
        self.unsaid()?;
        // Without a record its values are nobody's until its commit, which says what it undid.
        if self.pulse.is_recorded() {
            self.record(RecordChange::Heartbeat { spans, undone })?.map_err(|e| failed(&e))?;
        }
        let own = self.own.map_or(TxnId(0), |o| o.id);
        // What a key had from before is found again in it; the key stays among those to release.
        let since = |order: &u32| *order >= gone.0;
        let keys: Vec<Vec<u8>> =
            self.keys.iter().filter(|(_, o)| since(o)).map(|(k, _)| k.clone()).collect();
        self.release_keys(own, &RowEnd::Undone(vec![gone]), &keys)
    }

    /// Releases what a transaction has in some keys.
    fn release_keys(&self, txn: TxnId, end: &RowEnd, keys: &[Vec<u8>]) -> SqlResult<()> {
        let mut left: Vec<Vec<u8>> = keys.to_vec();
        for _ in 0..TRIES {
            let parts = self.by_range(&left)?;
            let answers = self.cluster.send(releases(txn, end, &left, &parts))?;
            let mut rest = Vec::new();
            for (part, answer) in parts.into_iter().zip(answers) {
                match answer {
                    Ok(_) => {}
                    Err(e) if again(&e) => {
                        self.pause(&left[part.start], &e)?;
                        rest.extend_from_slice(&left[part]);
                    }
                    Err(e) => return Err(failed(&e)),
                }
            }
            if rest.is_empty() {
                return Ok(());
            }
            left = rest;
        }
        Err(failed(&RangeError::Timeout))
    }

    /// Commits. With `reads`, only if nothing read at its mark changed up to the commit (SERIALIZABLE). With `soon` it does
    /// not wait for a majority to have it (033 FR-015).
    ///
    /// # Errors
    ///
    /// It could not: the transaction has to be undone.
    pub fn commit(&mut self, reads: Option<&Mark>, soon: bool) -> SqlResult<()> {
        let Some(own) = self.own else { return Ok(()) };
        // One that wrote nothing is as if it had been where it read, whatever it locked.
        let reads = reads.filter(|_| self.wrote);
        if reads.is_some() {
            self.guard()?;
        }
        // What says that it goes on would make a record that a commit of one entry leaves without an end.
        self.pulse.hold();
        self.unsaid()?;
        let there = if reads.is_some() { Ok(None) } else { self.commit_there(own, soon) };
        let there = match there {
            Ok(None) => self.land().map(|()| None),
            there => there,
        };
        let there = match there {
            Err(e) => Some(self.made_there(own, e)?),
            there => there?,
        };
        if let Some(at) = there {
            self.cluster.count_commit(self.way);
            if own.xid != 0 {
                self.cluster.committed(own.xid, at);
            }
            // The entry released what it had.
            self.ended(own, at);
            return self.cluster.reach(at);
        }
        // All it left is in the logs: it did not commit with one entry, and can no longer do it.
        self.may_be_done = None;
        let mut to = self.floor.max(self.cluster.mark()?);
        for _ in 0..TRIES {
            let validated = match reads {
                Some(mark) => {
                    self.validate(mark, to)?;
                    Some(to)
                }
                None => None,
            };
            let (spans, undone) = self.left();
            // At a mark of now: who took a snapshot before does not see it, though all of it was written before that.
            let change = RecordChange::Commit { ts: to, spans, undone: undone.clone(), validated };
            match self.record_of(own.id, change.clone(), soon)? {
                Ok(r) => {
                    self.cluster.count_commit(CommitWay::Record);
                    if own.xid != 0 {
                        self.cluster.committed(own.xid, r.commit_ts);
                    }
                    match soon {
                        true => self.leave_soon(own, r.commit_ts, change)?,
                        false => {
                            self.leave(own, r.commit_ts, RowEnd::Committed(r.commit_ts, undone))?
                        }
                    }
                    return self.cluster.reach(r.commit_ts);
                }
                Err(RangeError::ReadUncertain { ts }) => to = ts,
                Err(e) => return Err(failed(&e)),
            }
        }
        Err(failed(&RangeError::Timeout))
    }

    /// Undoes one that its record did not commit, and waits until nothing is left of it.
    fn abort_there(&mut self, own: Own) -> SqlResult<()> {
        let done = self.undo_there(own)?;
        if done.is_none() && !self.pulse.is_recorded() {
            // Whoever asks how it ended finds it, and so does who meets something of it that was still on its way.
            let abort = RecordChange::Abort { spans: Vec::new() };
            self.record_of(own.id, abort, true)?.map_err(|e| failed(&e))?;
        }
        self.ended(own, done.unwrap_or_else(|| self.cluster.now()));
        if done.is_none() {
            return Ok(());
        }
        // The answer to its commit was lost, and it was made.
        self.cluster.count_commit(self.way);
        Err(already_committed())
    }

    /// Undoes it.
    pub fn abort(&mut self) -> SqlResult<()> {
        let Some(own) = self.own else { return Ok(()) };
        if !self.pulse.is_recorded() {
            return self.abort_there(own);
        }
        let abort = RecordChange::Abort { spans: self.pulse.spans().intervals() };
        match self.record_of(own.id, abort, false)? {
            // The answer to its commit was lost, and it was made.
            Ok(r) if r.status == TxnStatus::Committed => {
                self.cluster.count_commit(CommitWay::Record);
                let end = RowEnd::Committed(r.commit_ts, self.orders.undone().clone());
                self.leave(own, r.commit_ts, end)?;
                return Err(already_committed());
            }
            Ok(_) | Err(RangeError::NoSuchTransaction) => {}
            Err(e) => return Err(failed(&e)),
        }
        // One that went on to its record may still have committed with one entry.
        if self.may_be_done.is_some() {
            return self.abort_there(own);
        }
        let now = self.cluster.now();
        self.leave(own, now, RowEnd::Aborted)
    }

    /// Ends it at a mark: from here on this is a transaction that has done nothing. What it has is released without
    /// waiting: whoever meets what is left resolves it by its record, and the reaper takes away the rest.
    fn leave(&mut self, own: Own, at: Hlc, end: RowEnd) -> SqlResult<()> {
        let keys = self.ended(own, at);
        let parts = self.by_range(&keys)?;
        self.cluster.post(releases(own.id, &end, &keys, &parts));
        Ok(())
    }

    /// Ends one whose commit may still be lost with its leader. What it wrote cannot stay without it: it is released once a
    /// majority has the commit, which is asked for again and leaves the record as it is, or commits it now if it was lost.
    fn leave_soon(&mut self, own: Own, at: Hlc, commit: RecordChange) -> SqlResult<()> {
        let keys = self.ended(own, at);
        let parts = self.by_range(&keys)?;
        let then = move |answer| match answer {
            Ok(Reply::Record(TxnRecord {
                status: TxnStatus::Committed, commit_ts, sql, ..
            })) => {
                let undone = sql.map(|s| s.undone).unwrap_or_default();
                releases(own.id, &RowEnd::Committed(commit_ts, undone), &keys, &parts)
            }
            _ => Vec::new(),
        };
        self.cluster.post_after(change_of(own.id, commit), Box::new(then));
        Ok(())
    }

    /// The transaction ended at a mark. What it has to release.
    fn ended(&mut self, own: Own, at: Hlc) -> Vec<Vec<u8>> {
        let keys = std::mem::take(&mut self.keys).into_keys().collect();
        self.renew();
        if own.xid != 0 {
            self.cluster.end_xid(own.xid, at);
        }
        keys
    }

    /// From here on this is a transaction that has done nothing.
    fn renew(&mut self) {
        *self = Client {
            holder: self.holder.map(|nth| nth.wrapping_add(1)),
            partner: std::mem::take(&mut self.partner),
            ..Client::new(self.cluster.clone())
        };
    }

    /// Fails if something read at a mark changed since, up to another one. From then on nobody writes there at or below
    /// it (`spec/tla/Serializable.tla`).
    fn validate(&mut self, mark: &Mark, to: Hlc) -> SqlResult<()> {
        self.unchanged(mark, to, false)?.map(drop).ok_or_else(dependencies)
    }

    /// Fails already if something read at a mark changed, once it wrote something: it could not commit.
    ///
    /// # Errors
    ///
    /// 40001.
    pub fn prove(&mut self, mark: &Mark) -> SqlResult<()> {
        if !std::mem::take(&mut self.unproved) {
            return Ok(());
        }
        let to = self.floor.max(self.cluster.mark()?);
        self.validate(mark, to)
    }

    /// Whether nothing that was read at a mark changed after it, up to another one: `None` if something did, and if not
    /// those that are changing it, which only commit above. With `ever` nobody is, at whatever mark.
    fn unchanged(&mut self, mark: &Mark, to: Hlc, ever: bool) -> SqlResult<Option<Vec<TxnId>>> {
        let from = mark.ts();
        let mut left = mark.reads.borrow_mut().intervals().to_vec();
        // Their values may be below the mark, where the ranges do not look.
        let mut above: Vec<TxnId> = mark.met.borrow().iter().copied().collect();
        for txn in &above {
            if self.stops(*txn, to, ever)? {
                return Ok(None);
            }
        }
        let txn = self.own.map_or(TxnId(0), |o| o.id);
        for _ in 0..TRIES {
            if left.is_empty() {
                return Ok(Some(above));
            }
            left = self.cut(left)?;
            let mut parts: Vec<Vec<Span>> = Vec::new();
            for span in left {
                match parts.last_mut() {
                    Some(p) if self.same_range(&p[0].0, &span.0)? => p.push(span),
                    _ => parts.push(vec![span]),
                }
            }
            let asks = parts.iter().map(|spans| {
                let at = spans[0].0.clone();
                let (spans, above) = (spans.clone(), above.clone());
                let op = RowOp::Refresh { txn, spans, from, to, above, ever };
                Ask { at, op: TxnOp::Rows(Box::new(op)) }
            });
            let answers = self.cluster.send(asks.collect())?;
            left = Vec::new();
            for (part, answer) in parts.into_iter().zip(answers) {
                match answer {
                    Ok(Reply::Rows(r)) => match *r {
                        RowReply::Fresh => {}
                        RowReply::Stale => return Ok(None),
                        RowReply::Meets(holders) => {
                            for h in &holders {
                                if self.stops(h.txn, to, ever)? {
                                    return Ok(None);
                                }
                                above.push(h.txn);
                            }
                            left.extend(part);
                        }
                        other => return Err(SqlError::internal(format!("unexpected {other:?}"))),
                    },
                    Ok(other) => return Err(unexpected(&other)),
                    Err(e) if again(&e) => {
                        self.pause(&part[0].0, &e)?;
                        left.extend(part);
                    }
                    Err(e) => return Err(failed(&e)),
                }
            }
        }
        Err(failed(&RangeError::Timeout))
    }

    /// Whether a transaction that wrote what was read is in the way: it committed at or below a mark, and if it has not it
    /// will only do so above it. With `ever`, any that was not undone is.
    fn stops(&mut self, txn: TxnId, to: Hlc, ever: bool) -> SqlResult<bool> {
        if ever {
            return Ok(self.state_of(txn)? != Known::Aborted);
        }
        let r = self.push_above(txn, to)?;
        Ok(r.status == TxnStatus::Committed && r.commit_ts <= to)
    }

    fn same_range(&self, a: &[u8], b: &[u8]) -> SqlResult<bool> {
        let end = self.cluster.range_end(a)?;
        Ok(a <= b && (end.is_empty() || b < end.as_slice()))
    }

    /// Cuts intervals where the ranges end.
    fn cut(&self, spans: Vec<Span>) -> SqlResult<Vec<Span>> {
        let mut out = Vec::with_capacity(spans.len());
        for (mut start, end) in spans {
            loop {
                let border = self.cluster.range_end(&start)?;
                if border.is_empty() || border >= end {
                    out.push((start, end));
                    break;
                }
                out.push((start, border.clone()));
                start = border;
            }
        }
        Ok(out)
    }

    /// Leaves all it did where the other sessions of a parallel query find it, with its record, by which they know that it
    /// goes on.
    pub fn land_for_others(&mut self) -> SqlResult<()> {
        self.land()
    }

    /// Makes a mark see every commit that was answered before now, wherever that was, so that others may read at it without
    /// moving it: whether it does. If it does not, it is as it was.
    pub fn make_certain(&mut self, mark: &Mark) -> SqlResult<bool> {
        if mark.uncertain_to.get() <= mark.ts() {
            return Ok(true);
        }
        let Some(top) = self.cluster.highest_clock()? else { return Ok(false) };
        if top > mark.ts() {
            let Some(above) = self.unchanged(mark, top, false)? else { return Ok(false) };
            mark.move_to(top, above);
        }
        mark.uncertain_to.set(mark.ts());
        Ok(true)
    }

    /// Moves the mark of a snapshot up to one where a version was found that may be from before it, if nothing it read
    /// changed in between.
    fn raise(&mut self, mark: &Mark, to: Hlc) -> SqlResult<()> {
        let Some(above) = self.unchanged(mark, to, false)? else {
            if mark.strict {
                return Err(serialization("could not serialize access due to concurrent update"));
            }
            mark.uncertain_to.set(mark.ts());
            return Ok(());
        };
        mark.move_to(to.max(succ(mark.ts())), above);
        Ok(())
    }
}

/// The request that changes the record of a transaction.
fn change_of(txn: TxnId, op: RecordChange) -> Ask {
    Ask { at: record_key(txn), op: TxnOp::Rows(Box::new(RowOp::Record { txn, op })) }
}

/// The requests that release some keys, a request for each part.
fn releases(txn: TxnId, end: &RowEnd, keys: &[Vec<u8>], parts: &[Range<usize>]) -> Vec<Ask> {
    let ask = |p: &Range<usize>| {
        let op = RowOp::Release { txn, end: end.clone(), keys: keys[p.clone()].to_vec() };
        Ask { at: keys[p.start].clone(), op: TxnOp::Rows(Box::new(op)) }
    };
    parts.iter().map(ask).collect()
}

fn unexpected(reply: &Reply) -> SqlError {
    let kind = match reply {
        Reply::Rows(_) => "rows",
        Reply::Record(_) => "a record",
        _ => "something else",
    };
    SqlError::internal(format!("a range answered {kind} to another question"))
}
