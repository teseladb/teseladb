//! What the sessions of the cluster share of the replication: its slots and its origins. Each list is a key of the cluster,
//! which is read and written again when nobody did meanwhile, and how far an origin was replayed is another one, which the
//! transactions write with their changes.

use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::host::{RangeError, Reply, TxnOp};
use teseladb_range::intents::{TxnId, TxnStatus, record_key};
use teseladb_range::rows::{LockMode, RowOp, RowReply};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_store::kv::KvValue;
use teseladb_rel_txn::client::{Client, Name, Put, Waits, Wants, Written};
use teseladb_rel_txn::port::{Ask as RangeAsk, Cluster};
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::origin::Origin;
use super::slots::Slot;
use super::{Lsn, position};
use crate::channel;
use crate::node::leases::{Part, key, number};
use crate::node::shared::put;
use crate::node::{Answer, Ask, peers};
use crate::txn::Beats;

/// Where the cluster keeps it.
pub(crate) struct Shared {
    pub(super) cluster: Rc<dyn Cluster>,
    pub(super) root: Vec<u8>,
}

#[derive(Default)]
struct Place(Option<Rc<Shared>>);

/// Gives a session the keys of the cluster.
pub(crate) fn attach(s: &mut Session, cluster: Rc<dyn Cluster>, root: Vec<u8>) {
    s.slot::<Place>().0 = Some(Rc::new(Shared { cluster, root }));
}

pub(super) fn shared(s: &mut Session) -> SqlResult<Rc<Shared>> {
    let shared = s.slot::<Place>().0.clone();
    shared.ok_or_else(|| SqlError::internal("the session has no cluster"))
}

/// The number of the session.
pub(super) fn own(s: &mut Session) -> SqlResult<i32> {
    Ok(channel::of(s)?.port().backend())
}

/// Up to where there are changes.
pub(crate) fn end_of_log(s: &mut Session) -> SqlResult<Lsn> {
    Ok(position(shared(s)?.cluster.now()))
}

/// The number that tells this cluster from every other. It is made as the reference does, of the time and of who makes it,
/// the first time that somebody asks for it.
pub(super) fn system_identifier(s: &mut Session) -> SqlResult<u64> {
    /// Between 1970 and 2000, in microseconds.
    const EPOCH: i64 = 946_684_800_000_000;
    const MICROS: u64 = 1_000_000;
    let shared = shared(s)?;
    let key = key(&shared.root, Part::System, Oid::INVALID, &[]);
    let end = [&key[..], &[0]].concat();
    loop {
        s.check()?;
        let (rows, _) = Client::new(shared.cluster.clone()).latest((&key, &end), 1, false)?;
        if let Some((_, row)) = rows.into_iter().next() {
            return number(&row.bytes);
        }
        let now = (s.env().now() + EPOCH).cast_unsigned();
        let own = u64::from(own(s)?.cast_unsigned()) & 0xfff;
        let made = ((now / MICROS) << 32) | ((now % MICROS) << 12) | own;
        put(&shared.cluster, key.clone(), Some(made.to_be_bytes().to_vec()), Wants::Absent)?;
    }
}

/// Something of a list that the cluster keeps.
pub(super) trait Kept: Sized + Clone + PartialEq {
    const PART: Part;
    fn encode(&self, e: &mut Encoder);
    fn decode(d: &mut Decoder<'_>) -> Result<Self, DecodeError>;
    /// The sessions that hold it.
    fn holders(&self) -> Vec<i32>;
    /// A session that held it is gone. Whether it stays.
    fn left_by(&mut self, backend: i32, now: i64) -> bool;
}

fn unreadable(_: DecodeError) -> SqlError {
    SqlError::internal("what the cluster keeps of the replication cannot be read")
}

fn decode<K: Kept>(bytes: &[u8]) -> Result<Vec<K>, DecodeError> {
    let mut d = Decoder::new(bytes);
    let mut out = Vec::new();
    while d.remaining() > 0 {
        out.push(K::decode(&mut d)?);
    }
    Ok(out)
}

/// Reads a list and changes it. Nobody else sees it meanwhile, and what is left is kept only if it goes well: `with` may
/// be called again when another session wrote in between.
pub(super) fn change<K: Kept, T>(
    s: &mut Session,
    with: &mut dyn FnMut(&mut Vec<K>) -> SqlResult<T>,
) -> SqlResult<T> {
    let shared = shared(s)?;
    let key = key(&shared.root, K::PART, Oid::INVALID, &[]);
    let end = [&key[..], &[0]].concat();
    loop {
        s.check()?;
        let (rows, _) = Client::new(shared.cluster.clone()).latest((&key, &end), 1, false)?;
        let (wants, before) = match rows.into_iter().next() {
            Some((_, row)) => (Wants::Name(row.name), decode::<K>(&row.bytes).map_err(unreadable)?),
            None => (Wants::Absent, Vec::new()),
        };
        let mut after = before.clone();
        let done = with(&mut after)?;
        if after == before {
            return Ok(done);
        }
        let mut e = Encoder::new();
        after.iter().for_each(|one| one.encode(&mut e));
        if put(&shared.cluster, key.clone(), Some(e.finish()), wants)? {
            return Ok(done);
        }
    }
}

/// The list as it is.
pub(super) fn all<K: Kept>(s: &mut Session) -> SqlResult<Vec<K>> {
    change(s, &mut |all| Ok(all.clone()))
}

/// Takes away what the sessions that are gone without a word had.
pub(super) fn sweep<K: Kept>(s: &mut Session) -> SqlResult<()> {
    let own = own(s)?;
    let mut holders: Vec<i32> = all::<K>(s)?.iter().flat_map(K::holders).collect();
    holders.retain(|h| *h != own);
    if holders.is_empty() {
        return Ok(());
    }
    for answer in peers(s)?.ask(&Ask::Activity(None))? {
        let Answer::Activity(sessions) = answer else { continue };
        holders.retain(|h| !sessions.iter().any(|a| a.backend == *h));
    }
    if holders.is_empty() {
        return Ok(());
    }
    let now = s.env().now();
    change::<K, ()>(s, &mut |all| {
        all.retain_mut(|one| {
            let gone: Vec<i32> =
                one.holders().into_iter().filter(|h| holders.contains(h)).collect();
            gone.into_iter().all(|h| one.left_by(h, now))
        });
        Ok(())
    })
}

/// How far an origin was replayed: there and here. The part here is the mark of the commit that wrote it, unless it says.
fn progress_value(remote: Lsn, local: Lsn) -> Vec<u8> {
    [remote.to_be_bytes(), local.to_be_bytes()].concat()
}

fn progress_key(shared: &Shared, origin: Oid) -> Vec<u8> {
    key(&shared.root, Part::Progress, Oid::INVALID, &[u64::from(origin.0)])
}

/// How far an origin was replayed, there and here, both 0 when nobody said.
pub(super) fn progress(s: &mut Session, origin: Oid) -> SqlResult<(Lsn, Lsn)> {
    let shared = shared(s)?;
    let at = progress_key(&shared, origin);
    let span = (at.clone(), [&at[..], &[0]].concat());
    let op = TxnOp::Rows(Box::new(RowOp::Peek { span, limit: 1 }));
    let reply = shared.cluster.send(vec![RangeAsk { at, op }])?.pop();
    let Some(Ok(Reply::Rows(rows))) = reply else {
        return Err(SqlError::internal(format!(
            "the origins of the cluster are not there: {reply:?}"
        )));
    };
    let RowReply::Peeked(keys, _) = *rows else {
        return Err(SqlError::internal(format!("unexpected {rows:?}")));
    };
    let Some(found) = keys.into_iter().next() else { return Ok((0, 0)) };
    // What a transaction wrote stays as its intent for a while after it commits.
    let ended = match &found.writing {
        Some((txn, _)) => committed_at(&shared, *txn)?,
        None => None,
    };
    let last = match (ended, found.writing) {
        (Some(at), Some((_, mut values))) => values.pop().map(|(_, value)| (at, value)),
        _ => found.committed,
    };
    let Some((at, Some(stored))) = last else { return Ok((0, 0)) };
    let mut d = Decoder::new(stored.get(Name::LEN..).unwrap_or_default());
    let half = |d: &mut Decoder<'_>| {
        let bytes = d.raw(size_of::<Lsn>()).map_err(unreadable)?;
        bytes.try_into().map(Lsn::from_be_bytes).map_err(|_| SqlError::internal("half a position"))
    };
    let (remote, local) = (half(&mut d)?, half(&mut d)?);
    Ok((remote, if local == COMMIT { position(at) } else { local }))
}

/// When a transaction committed, if it did.
fn committed_at(shared: &Shared, txn: TxnId) -> SqlResult<Option<Hlc>> {
    let ask = RangeAsk { at: record_key(txn), op: TxnOp::ReadRecord { txn } };
    match shared.cluster.send(vec![ask])?.pop() {
        Some(Ok(Reply::Record(r))) => Ok((r.status == TxnStatus::Committed).then_some(r.commit_ts)),
        Some(Err(RangeError::NoSuchTransaction)) => Ok(None),
        other => {
            Err(SqlError::internal(format!("the origins of the cluster are not there: {other:?}")))
        }
    }
}

/// The origin of a write of how far it was replayed, and up to where, when a transaction that was replayed made it.
pub(super) fn replayed(key: &[u8], value: Option<KvValue>) -> SqlResult<Option<(Oid, Lsn)>> {
    let Some(value) = value else { return Ok(None) };
    let id = key.last_chunk().map(|bytes| u64::from_be_bytes(*bytes) as u32);
    let half = |at: usize| value.bytes.get(at..at + size_of::<Lsn>())?.try_into().ok();
    let halves = half(0).zip(half(size_of::<Lsn>()));
    let (Some(id), Some((remote, local))) = (id, halves) else {
        return Err(SqlError::internal("how far an origin was replayed cannot be read"));
    };
    let is_commit = Lsn::from_be_bytes(local) == COMMIT;
    Ok(is_commit.then_some((Oid(id), Lsn::from_be_bytes(remote))))
}

/// What says that the position here is the one of the commit.
const COMMIT: Lsn = Lsn::MAX;

/// Says how far an origin was replayed, or forgets it, whatever happens to the transaction in course.
pub(super) fn set_progress(s: &mut Session, origin: Oid, to: Option<(Lsn, Lsn)>) -> SqlResult<()> {
    let shared = shared(s)?;
    let value = to.map(|(remote, local)| progress_value(remote, local));
    put(&shared.cluster, progress_key(&shared, origin), value, Wants::Any).map(drop)
}

/// The same, with the transaction in course: whoever sees its changes sees it.
pub(super) fn commit_progress(s: &mut Session, origin: Oid, remote: Lsn) -> SqlResult<()> {
    let shared = shared(s)?;
    write(s, progress_key(&shared, origin), progress_value(remote, COMMIT))
}

/// Writes a key with the transaction in course.
pub(super) fn write(s: &mut Session, key: Vec<u8>, value: Vec<u8>) -> SqlResult<()> {
    let txns = s.slot::<Beats>().0.clone();
    let txns = txns.ok_or_else(|| SqlError::internal("the session has no transactions"))?;
    let put = Put { key, value: Some(value), wants: Wants::Any, mode: LockMode::Update };
    let waits = Waits { block: true, deadlock_timeout_ms: 1_000, ..Waits::default() };
    match txns.client(s)?.borrow_mut().write(&[put], &[], waits)? {
        Written::Done(_) => Ok(()),
        other => Err(SqlError::internal(format!(
            "what is of the replication was not written: {other:?}"
        ))),
    }
}

/// Whether the transaction of the session wrote something.
pub(super) fn has_written(s: &mut Session) -> SqlResult<bool> {
    let Some(txns) = s.slot::<Beats>().0.clone() else { return Ok(false) };
    let client = txns.client(s)?;
    let written = client.borrow().xid_if_any().is_some();
    Ok(written)
}

/// Whether the history of the tables goes back to a position.
pub(super) fn has_history(now: Hlc, from: Lsn) -> bool {
    teseladb_range::gc::threshold(now.physical).is_none_or(|oldest| position(oldest) < from)
}

/// Changes the slots.
pub(super) fn slots<T>(
    s: &mut Session,
    with: &mut dyn FnMut(&mut Vec<Slot>) -> SqlResult<T>,
) -> SqlResult<T> {
    change(s, with)
}

/// Changes the origins in use.
pub(super) fn origins<T>(
    s: &mut Session,
    with: &mut dyn FnMut(&mut Vec<Origin>) -> SqlResult<T>,
) -> SqlResult<T> {
    change(s, with)
}
