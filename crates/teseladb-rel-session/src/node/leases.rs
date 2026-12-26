//! The leases of the versions of the schema, kept in a table of the cluster (031 FR-003, 036 FR-009), and the numbers
//! that the nodes reserve.
//!
//! A lease is written first and the version is read again after: a lease is only of use once it was there while its version
//! was still the committed one, so that the change after the next one finds it.
//!
//! Its key says which core has it, in which of the times that its node ran, and the number of its row: two leases of a core
//! never share a key, not even with those it left when its node fell.

use std::rc::Rc;

use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::rows::sequence::Options;
use teseladb_range::rows::{RowOp, RowReply};
use teseladb_rel_catalog::lease::{Host, Lease, Leases, Notices, Versions};
use teseladb_rel_catalog::syscache::prepared_change;
use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_store::kv::{Expect, KvSource, KvWrite, ReadAt, See, WriteBatch};
use teseladb_rel_txn::client::Wants;
use teseladb_rel_txn::deadlock::Older;
use teseladb_rel_txn::port::{Ask as RangeAsk, Cluster};
use teseladb_rel_txn::stall::Whom;

use super::{Ask, Peers, shared, waits};
use crate::channel;

/// The storage of the table of the leases, which no relation has: the identifiers of the storage go up from the first
/// ones.
pub const TABLE: u32 = 0xFFFF_FFF0;

/// What a key is of.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Part {
    Version = 1,
    Lease = 3,
    /// The numbers of the transactions.
    Xids = 4,
    /// The identifiers of the objects.
    Oids = 5,
    /// Where the queue of the notifications ends, and where it begins.
    Head = 6,
    Tail = 7,
    /// A notification.
    Notice = 8,
    /// The settings of the cluster.
    Settings = 9,
    /// Until when a node is there.
    Node = 10,
    /// What a node counted, while it is stopped.
    Kept = 11,
    /// The replication slots.
    Slots = 12,
    /// The origins that are replayed, and who does it.
    Origins = 13,
    /// How far each origin was replayed.
    Progress = 14,
    /// What the transactions did that their rows do not tell.
    Log = 15,
    /// The number that tells the cluster from every other.
    System = 16,
}

/// A core among those of the cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seat {
    /// Its number, the same every time that its node starts.
    pub holder: u64,
    /// A number that its node had in no other of the times that it ran.
    pub run: u64,
}

/// The versions of a core, in the cluster.
pub struct ClusterLeases {
    cluster: Rc<dyn Cluster>,
    peers: Rc<dyn Peers>,
    source: Rc<dyn KvSource>,
    seat: Seat,
    root: Vec<u8>,
}

pub(crate) fn number(bytes: &[u8]) -> SqlResult<u64> {
    let bytes = bytes.try_into().map_err(|_| unreadable())?;
    Ok(u64::from_be_bytes(bytes))
}

fn unreadable() -> SqlError {
    SqlError::internal("a lease that cannot be read")
}

/// Several numbers, one after another.
fn numbers<const N: usize>(bytes: &[u8]) -> SqlResult<[u64; N]> {
    let (words, rest) = bytes.as_chunks::<8>();
    let words: &[[u8; 8]; N] = words.try_into().map_err(|_| unreadable())?;
    if !rest.is_empty() {
        return Err(unreadable());
    }
    Ok(words.map(u64::from_be_bytes))
}

/// Takes out the leases that some cores left in the other times that their node ran, of every database: nobody works under
/// them, and a change of a schema would wait until they run out. Those that were still being written go too, once they are
/// there. The node calls it when no range can do any more what it asked for in those times, until it can.
///
/// # Errors
///
/// The ranges do not answer. Some can be out.
pub fn clean(
    cluster: &Rc<dyn Cluster>,
    root: &[u8],
    run: u64,
    is_mine: &dyn Fn(u64) -> bool,
) -> SqlResult<()> {
    let prefix = [root, &[Part::Lease as u8]].concat();
    for rest in shared::keys(cluster, &prefix)? {
        let (_, key) = rest.split_at_checked(size_of::<u32>()).ok_or_else(unreadable)?;
        let [holder, left, _] = numbers(key)?;
        if is_mine(holder) && left != run {
            shared::put(cluster, [&prefix[..], &rest].concat(), None, Wants::Any)?;
        }
    }
    Ok(())
}

/// The key of something of a database, under the keys that start with `root`.
pub(crate) fn key(root: &[u8], part: Part, database: Oid, rest: &[u64]) -> Vec<u8> {
    let mut key = [root, &[part as u8], &database.0.to_be_bytes()].concat();
    rest.iter().for_each(|n| key.extend_from_slice(&n.to_be_bytes()));
    key
}

/// Reserves `count` numbers in a row of a sequence that begins at `start` and gives the first. One with an end begins
/// again after it.
///
/// # Errors
///
/// The statement was cancelled, or the range of the sequence does not answer.
fn reserve(
    cluster: &dyn Cluster,
    key: &[u8],
    (start, max): (i64, i64),
    count: u32,
) -> SqlResult<i64> {
    let options = Options { start, increment: 1, min: start, max, cycle: true };
    loop {
        let op = RowOp::Next { key: key.to_vec(), options, cache: count };
        let ask = RangeAsk { at: key.to_vec(), op: TxnOp::Rows(Box::new(op)) };
        let reply = cluster.send(vec![ask])?.pop();
        let Some(Ok(Reply::Rows(r))) = reply else {
            let message = format!("the numbers of the cluster are not there: {reply:?}");
            return Err(SqlError::internal(message));
        };
        match *r {
            // Fewer than asked for: those before the end, which are lost.
            RowReply::Numbers { first, last } if last - first + 1 >= i64::from(count) => {
                return Ok(first);
            }
            RowReply::Numbers { .. } => {}
            other => return Err(SqlError::internal(format!("unexpected {other:?}"))),
        }
    }
}

/// The leases of the schema as the statements of a session use them.
pub trait Leased {
    /// A statement starts: it works at the newest version until it ends.
    fn start(&self, s: &mut Session);
    /// It ends.
    fn end(&self, s: &mut Session);
    /// Fails if the lease it runs under ended.
    fn check(&self, s: &mut Session) -> SqlResult<()>;
    /// Whether the versions the statement works at are surely the last ones.
    fn is_newest(&self, s: &mut Session) -> bool;
    /// Statements no longer work at some versions.
    fn free(&self, versions: Vec<(Oid, u64)>);
    /// Waits until nobody works at a version older than the committed one. The session no longer does either: from here on
    /// its statement reads the newest one.
    fn wait_for_committed(&self, s: &mut Session, database: Oid) -> SqlResult<()>;
    /// Moves the version of a database in the transaction of the session, once nobody works at an older one.
    fn change(&self, s: &mut Session, database: Oid) -> SqlResult<()>;
}

/// The leases of a core with where they are kept.
pub struct CoreLeases {
    /// The leases.
    pub leases: Rc<Leases<ClusterLeases>>,
    /// Where they are.
    pub host: Rc<ClusterLeases>,
}

impl CoreLeases {
    /// The leases of a core.
    pub fn new(leases: Rc<Leases<ClusterLeases>>, host: Rc<ClusterLeases>) -> CoreLeases {
        CoreLeases { leases, host }
    }

    /// The node was told something of the schema of a database. It is about to change, and the core gives back what no
    /// statement of it uses, so that whoever changes it after waits only for those in course. Or it changed, and somebody
    /// waits for what the core took or kept of the versions before.
    ///
    /// # Errors
    ///
    /// The ranges do not answer.
    pub fn told(&self, s: &mut Session, ask: &Ask) -> SqlResult<()> {
        match ask {
            Ask::Changing(database, _) => self.leases.leave(s, *database),
            Ask::Changed(database, _) => self.leases.leave_older(s, *database),
            _ => Ok(()),
        }
    }

    /// Renews the leases and gives back what nobody uses any more. The node calls it every second.
    ///
    /// # Errors
    ///
    /// The ranges do not answer.
    pub fn renew(&self, s: &mut Session) -> SqlResult<()> {
        self.leases.renew(s)
    }

    /// Gives back the leases of every database that no statement uses. The node calls it as it stops, after its sessions
    /// ended and nothing renews them any more, while the ranges still answer.
    ///
    /// # Errors
    ///
    /// The ranges do not answer: what could not be given back lasts until it runs out.
    pub fn leave_all(&self, s: &mut Session) -> SqlResult<()> {
        self.leases.leave_all(s)
    }
}

impl Leased for CoreLeases {
    fn start(&self, s: &mut Session) {
        self.leases.start(s);
    }

    fn end(&self, s: &mut Session) {
        self.leases.end(s);
    }

    fn check(&self, s: &mut Session) -> SqlResult<()> {
        self.leases.check(s)
    }

    fn is_newest(&self, s: &mut Session) -> bool {
        self.leases.is_newest(s)
    }

    fn free(&self, versions: Vec<(Oid, u64)>) {
        self.leases.free(versions);
    }

    fn change(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        self.leases.change(s, database)
    }

    fn wait_for_committed(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        self.leases.wait_for_committed(s, database)
    }
}

/// The leases of a session, in its slot. One without them works by itself.
#[derive(Default)]
struct Slot {
    leases: Option<Rc<dyn Leased>>,
    /// The versions its statement works at.
    schema: SchemaInUse,
}

impl Drop for Slot {
    /// A session can end in the middle of a statement, by an error at its start or by an order. Its versions would be in
    /// use for ever, renewed by its core, and every change of the schema would wait for them.
    fn drop(&mut self) {
        self.schema.let_go();
    }
}

/// Gives a session the leases of its core.
pub fn attach(s: &mut Session, leases: Rc<dyn Leased>) {
    let counts = leases.clone();
    let channel = channel::of(s).ok();
    let backend = channel.as_ref().map(|c| c.port().backend());
    let seen = backend.and_then(|b| super::peers(s).ok()?.schema_of(b));
    let schema = s.slot::<SchemaInUse>();
    schema.free = Some(Rc::new(move |versions| counts.free(versions)));
    schema.seen = seen;
    let schema = schema.clone();
    if let Some(channel) = channel {
        channel.works_at(schema.clone());
    }
    let slot = s.slot::<Slot>();
    (slot.leases, slot.schema) = (Some(leases), schema);
}

/// A statement starts.
pub(crate) fn start(s: &mut Session) {
    if let Some(leases) = s.slot::<Slot>().leases.clone() {
        leases.start(s);
    }
}

/// The statement ended.
pub(crate) fn end(s: &mut Session) {
    if let Some(leases) = s.slot::<Slot>().leases.clone() {
        leases.end(s);
    }
}

/// Before what it did commits.
pub(crate) fn check(s: &mut Session) -> SqlResult<()> {
    s.slot::<Slot>().leases.clone().map_or(Ok(()), |leases| leases.check(s))
}

/// Ends a prepared transaction that changed the schema: its version moves with its commit.
pub(crate) fn end_prepared(s: &mut Session, left: &[u8], commits: bool) -> SqlResult<()> {
    if !commits {
        return Ok(());
    }
    let leases = s.slot::<Slot>().leases.clone();
    let leases = leases.ok_or_else(|| SqlError::internal("a session without its leases"))?;
    prepared_change(left)?.into_iter().try_for_each(|database| leases.change(s, database))
}

/// The statement has the lock of a table: if the schema changed since it took its versions, or is about to, it leaves them.
pub(crate) fn learn(s: &mut Session) {
    if s.slot::<Slot>().leases.clone().is_some_and(|leases| !leases.is_newest(s)) {
        s.slot::<SchemaInUse>().let_go();
    }
}

/// Waits until every node works at the last version of the schema of the database of the session.
pub(crate) fn wait_for_newest(s: &mut Session) -> SqlResult<()> {
    let leases = s.slot::<Slot>().leases.clone();
    leases.map_or(Ok(()), |leases| leases.wait_for_committed(s, s.database))
}

/// Reserves a block of numbers for the transactions of a node.
///
/// # Errors
///
/// The statement was cancelled, or the range of the numbers does not answer.
pub fn reserve_xids(cluster: &dyn Cluster, root: &[u8], count: u32) -> SqlResult<u64> {
    let first = i64::try_from(teseladb_rel_txn::xid::FIRST_GIVEN).unwrap_or(i64::MAX);
    let key = [root, &[Part::Xids as u8]].concat();
    Ok(reserve(cluster, &key, (first, i64::MAX), count)?.cast_unsigned())
}

/// The first number of a transaction that no node has reserved.
///
/// # Errors
///
/// The statement was cancelled, or the range of the numbers does not answer.
pub fn next_xid(cluster: &dyn Cluster, root: &[u8]) -> SqlResult<u64> {
    next(cluster, root, Part::Xids, teseladb_rel_txn::xid::FIRST_GIVEN)
}

/// The first number of a kind that no node has reserved: `first` while none has.
pub(crate) fn next(cluster: &dyn Cluster, root: &[u8], part: Part, first: u64) -> SqlResult<u64> {
    let key = [root, &[part as u8]].concat();
    let op = TxnOp::Rows(Box::new(RowOp::Last { key: key.clone() }));
    match cluster.send(vec![RangeAsk { at: key, op }])?.pop() {
        Some(Ok(Reply::Rows(r))) => match *r {
            RowReply::At(Some(state), _) if state.called => Ok(state.value.cast_unsigned() + 1),
            RowReply::At(Some(state), _) => Ok(state.value.cast_unsigned()),
            RowReply::At(None, _) => Ok(first),
            other => Err(SqlError::internal(format!("unexpected {other:?}"))),
        },
        other => Err(SqlError::internal(format!("unexpected {other:?}"))),
    }
}

impl ClusterLeases {
    /// The leases that a core takes, under the keys that start with `root`.
    pub fn new(
        cluster: Rc<dyn Cluster>,
        peers: Rc<dyn Peers>,
        source: Rc<dyn KvSource>,
        seat: Seat,
        root: Vec<u8>,
    ) -> ClusterLeases {
        ClusterLeases { cluster, peers, source, seat, root }
    }

    fn key(&self, part: Part, database: Oid, rest: &[u64]) -> Vec<u8> {
        key(&self.root, part, database, rest)
    }

    fn lease_key(&self, database: Oid, row: u64) -> Vec<u8> {
        self.key(Part::Lease, database, &[self.seat.holder, self.seat.run, row])
    }

    fn one(&self, part: Part, database: Oid) -> SqlResult<Option<u64>> {
        let key = self.key(part, database, &[]);
        shared::all(&self.cluster, &key)?.first().map(|(_, value)| number(value)).transpose()
    }

    /// Writes a lease in its row, or takes the row out, in a transaction of its own.
    fn put(&self, database: Oid, row: u64, lease: Option<(u64, i64)>) -> SqlResult<()> {
        let value =
            lease.map(|(version, expiry)| [version.to_be_bytes(), expiry.to_be_bytes()].concat());
        shared::put(&self.cluster, self.lease_key(database, row), value, Wants::Any).map(drop)
    }
}

impl Host for ClusterLeases {
    fn lease(&self, s: &mut Session, database: Oid, row: u64, expiry: i64) -> SqlResult<u64> {
        let mut version = self.committed(s, database)?;
        loop {
            self.put(database, row, Some((version, expiry)))?;
            let last = self.committed(s, database)?;
            if last == version {
                return Ok(version);
            }
            version = last;
        }
    }

    fn renew(
        &self,
        _: &mut Session,
        database: Oid,
        row: u64,
        version: u64,
        expiry: i64,
    ) -> SqlResult<()> {
        self.put(database, row, Some((version, expiry)))
    }

    fn wait_while(
        &self,
        s: &mut Session,
        older: Older,
        still: &mut dyn FnMut(&mut Session) -> SqlResult<bool>,
    ) -> SqlResult<()> {
        if !still(s)? {
            return Ok(());
        }
        waits::while_so(s, Whom::Older(older), still)
    }

    fn release(&self, _: &mut Session, database: Oid, row: u64) -> SqlResult<()> {
        self.put(database, row, None)
    }

    fn leases(&self, _: &mut Session, database: Oid) -> SqlResult<Vec<Lease>> {
        let rows = shared::all(&self.cluster, &self.key(Part::Lease, database, &[]))?;
        let lease = |(key, value): (Vec<u8>, Vec<u8>)| {
            let ([holder, _, _], [version, expiry]) = (numbers(&key)?, numbers(&value)?);
            Ok(Lease { holder, version, expiry: expiry.cast_signed() })
        };
        rows.into_iter().map(lease).collect()
    }

    fn committed(&self, _: &mut Session, database: Oid) -> SqlResult<u64> {
        Ok(self.one(Part::Version, database)?.unwrap_or(0))
    }

    fn advance(&self, s: &mut Session, database: Oid, from: u64) -> SqlResult<bool> {
        let key = self.key(Part::Version, database, &[]);
        let kv = self.source.kv(s)?;
        let at = ReadAt { see: See::Latest, ..ReadAt::default() };
        let now = kv.borrow_mut().get(&key, at)?;
        let version = now.as_ref().map(|v| number(&v.bytes)).transpose()?;
        if version.unwrap_or(0) != from {
            // What a transaction does as it ends, such as dropping its temporary tables, can change the schema after its
            // change was counted. It reads the version it wrote, which nobody else does yet.
            return Ok(version == Some(from + 1) && self.committed(s, database)? == from);
        }
        let expect = now.map_or(Expect::Absent, |v| Expect::Version(v.version));
        let mut batch = WriteBatch { at, ..WriteBatch::default() };
        batch.add(key, Some((from + 1).to_be_bytes().to_vec()), expect);
        let written = kv.borrow_mut().write(batch)?;
        Ok(matches!(written, KvWrite::Done(_)))
    }

    fn notify(&self, s: &mut Session, database: Oid, version: u64) -> SqlResult<()> {
        // A node that is gone is waited for: meanwhile the transaction says that it goes on, and the statement can stop.
        let peers = super::peers(s).unwrap_or_else(|_| self.peers.clone());
        peers.ask(&Ask::Changing(database, version)).map(|_| ())
    }

    fn want(&self, _: &mut Session, database: Oid, committed: u64) {
        self.peers.tell(&Ask::Changed(database, committed));
    }

    fn notices(&self, database: Oid) -> Notices {
        self.peers.changes(database)
    }

    fn reserve_oids(&self, _: &mut Session, count: u32) -> SqlResult<u32> {
        let key = [&self.root[..], &[Part::Oids as u8]].concat();
        let limits = (i64::from(Oid::FIRST_NORMAL.0), i64::from(u32::MAX));
        let first = reserve(&*self.cluster, &key, limits, count)?;
        u32::try_from(first).map_err(|_| SqlError::internal("an identifier out of its limits"))
    }
}
