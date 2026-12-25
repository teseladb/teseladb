//! What a node does with a whole database for the commands that make and drop them (031 FR-013): who uses it, the copy of
//! its keys and the note that frees them.
//!
//! The keys of a copy are committed as they go, in transactions of their own, so that a big database does not need one as
//! big as it is. What makes it be there is its row, which the transaction of the command commits at the end. The note
//! that says that the keys are to be freed is committed before the first of them, and that same transaction takes it out:
//! if it is undone, or its node stops, the note is still there and the sweep frees what was copied.

use std::rc::Rc;

use teseladb_keys::rel::{COUNTERS, DESCRIPTOR, TableSpace, split};
use teseladb_range::rows::LockMode;
use teseladb_rel_catalog::lease::Host;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_ddl::links::DatabaseUse;
use teseladb_rel_store::kv::{
    Expect, KvHandle, KvSource, KvWrite, ReadAt, ScanOpts, See, Span, WriteBatch,
};
use teseladb_rel_store::maintenance::{database_note, database_span, sweep_databases};
use teseladb_rel_store::online::alone;
use teseladb_rel_txn::client::{Client, Put, Wants};
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::prepared;

use super::{Ask, activity, peers, shared};
use crate::channel::{self, Stop};
use crate::logical::slots;
use crate::stat;
use crate::stat::pending::Fate;
use crate::stat::table::{Key, Kind};

/// The first of the tables that no relation has: the locks and the leases, which are not copied.
const NO_RELATION: u32 = 0xFFFF_FFF0;
/// The most rows of a transaction of the copy, and the most bytes.
const ROWS: usize = 512;
const BYTES: usize = 1 << 20;
/// How long the keys of a database that is not there stay, in microseconds: whoever reads or writes them without a
/// connection of its own, as the background work of another node does, has ended by then.
pub const GRACE: i64 = 3_600_000_000;

/// Where the databases of a session are. In its slot.
#[derive(Clone)]
pub(crate) struct Place {
    pub cluster: Rc<dyn Cluster>,
    pub source: Rc<dyn KvSource>,
    pub host: Rc<dyn Host>,
}

#[derive(Default)]
struct Slot(Option<Place>);

pub(crate) fn attach(s: &mut Session, place: Place) {
    s.slot::<Slot>().0 = Some(place);
}

pub(super) fn place(s: &mut Session) -> SqlResult<Place> {
    let place = s.slot::<Slot>().0.clone();
    place.ok_or_else(|| SqlError::internal("the session has no databases"))
}

/// The other sessions of a database, and how many transactions are prepared in it: what `CountOtherDBBackends` counts,
/// with the slots of the database that are in use.
pub(crate) fn users(s: &mut Session, database: Oid) -> SqlResult<DatabaseUse> {
    let me = channel::of(s)?.port().backend();
    let sessions = activity::all(&peers(s)?)?.into_iter();
    let sessions = sessions.filter(|a| a.database == database && a.backend != me);
    let sessions = sessions.map(|a| (a.backend, a.user)).collect();
    let prepared = prepared::list(&place(s)?.cluster)?;
    let prepared = prepared.iter().filter(|(_, p)| p.database == database.0).count();
    let slots = slots::active_of(s, database)?;
    Ok(DatabaseUse { sessions, prepared, slots })
}

/// Ends a session.
pub(crate) fn stop(s: &mut Session, backend: i32) -> SqlResult<()> {
    peers(s)?.ask(&Ask::Stop(backend, Stop::Terminate)).map(drop)
}

/// Leaves in the ranges the note of a database that is going to be made, and takes it out in the transaction of the
/// session, which has its key from here on.
fn begin(s: &mut Session, place: &Place, database: Oid) -> SqlResult<()> {
    let (key, value) = database_note(database.0, s.env().now());
    let at = ReadAt { see: See::Latest, ..ReadAt::default() };
    loop {
        s.check()?;
        shared::put(&place.cluster, key.clone(), Some(value.clone()), Wants::Any)?;
        let kv = place.source.kv(s)?;
        let there = kv.borrow_mut().get(&key, at)?;
        // The sweep may have taken it already.
        let Some(there) = there else { continue };
        let mut batch = WriteBatch { at, wait: WaitPolicy::Block, ..WriteBatch::default() };
        batch.add(key.clone(), None, Expect::Version(there.version));
        if matches!(kv.borrow_mut().write(batch)?, KvWrite::Done(_)) {
            return Ok(());
        }
    }
}

/// The keys of a copy on their way.
struct Copy<'a> {
    place: &'a Place,
    kv: KvHandle,
    at: ReadAt,
    to: Oid,
    puts: Vec<Put>,
    bytes: usize,
}

impl Copy<'_> {
    /// The key of the same thing in the new database.
    fn moved(&self, key: &[u8]) -> SqlResult<Vec<u8>> {
        let (space, part, rest) =
            split(key).ok_or_else(|| SqlError::internal("a key of a database without its part"))?;
        let mut out = TableSpace { database: self.to.0, ..space }.part(part);
        out.extend_from_slice(rest);
        Ok(out)
    }

    fn write(&mut self) -> SqlResult<()> {
        self.bytes = 0;
        let puts = std::mem::take(&mut self.puts);
        if puts.is_empty() || shared::put_all(&self.place.cluster, &puts)? {
            return Ok(());
        }
        Err(SqlError::internal("a key of a new database was not written"))
    }

    /// Copies the rows of an interval, as they are at the snapshot.
    fn rows(&mut self, s: &mut Session, span: Span) -> SqlResult<()> {
        let options = ScanOpts { limit: ROWS as u64, ..ScanOpts::default() };
        let mut cursor = self.kv.borrow_mut().scan(span, self.at, options)?;
        while let Some((key, value)) = cursor.next()? {
            self.bytes += key.len() + value.bytes.len();
            let key = self.moved(&key)?;
            let value = Some(value.bytes.to_vec());
            self.puts.push(Put { key, value, wants: Wants::Any, mode: LockMode::Update });
            if self.puts.len() >= ROWS || self.bytes >= BYTES {
                s.check()?;
                self.write()?;
            }
        }
        Ok(())
    }

    /// Copies the numbers of a table, which are outside the transactions.
    fn numbers(&mut self, space: TableSpace) -> SqlResult<()> {
        let (mut from, end) = space.part_span(COUNTERS);
        loop {
            let client = Client::new(self.place.cluster.clone());
            let (keys, next) = client.peek((&from, &end), ROWS as u32)?;
            for found in keys {
                if let (Some(state), _) = client.last_number(&found.key)? {
                    client.set_number(&self.moved(&found.key)?, state)?;
                }
            }
            match next {
                Some(next) => from = next,
                None => return Ok(()),
            }
        }
    }

    /// Copies a table with its indexes.
    fn table(&mut self, s: &mut Session, space: TableSpace) -> SqlResult<()> {
        let (start, end) = space.span();
        self.rows(s, Span { start, end: space.part(COUNTERS) })?;
        self.numbers(space)?;
        self.rows(s, Span { start: space.part(DESCRIPTOR), end })
    }

    /// Copies every table of a database.
    fn database(&mut self, s: &mut Session, from: Oid) -> SqlResult<()> {
        let Span { start: mut from, end } = database_span(from.0);
        while from < end {
            s.check()?;
            let client = Client::new(self.place.cluster.clone());
            let (keys, next) = client.peek((&from, &end), 1)?;
            from = match (keys.first(), next) {
                (Some(found), _) => {
                    let (space, ..) = split(&found.key).ok_or_else(|| {
                        SqlError::internal("a key of a database without its part")
                    })?;
                    if space.table >= NO_RELATION {
                        break;
                    }
                    self.table(s, space)?;
                    space.span().1
                }
                (None, Some(next)) => next,
                (None, None) => break,
            };
        }
        self.write()
    }
}

/// Copies what is in a database to a new one, at a snapshot, and gives its schema the first version. The new one is there
/// when the transaction of the session commits. The caller has both of them locked, and nobody else uses the first.
pub(crate) fn copy(s: &mut Session, from: Oid, to: Oid) -> SqlResult<()> {
    let place = place(s)?;
    begin(s, &place, to)?;
    // One with its number that did not come to be may have left some.
    let Span { start, end } = database_span(to.0);
    place.cluster.clear((&start, &end))?;
    let version = place.host.committed(s, to)?;
    if !place.host.advance(s, to, version)? {
        return Err(SqlError::internal("another session is making the same database"));
    }
    let txn = s.txn();
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let done = copy_at(s, &place, from, to);
    txn.pop_snapshot(s);
    done
}

fn copy_at(s: &mut Session, place: &Place, from: Oid, to: Oid) -> SqlResult<()> {
    let (kv, at) = (place.source.kv(s)?, place.source.at(s)?);
    Copy { place, kv, at, to, puts: Vec::new(), bytes: 0 }.database(s, from)
}

/// Notes, in the transaction of the session, that a database goes with what is in it.
pub(crate) fn forget(s: &mut Session, database: Oid) -> SqlResult<()> {
    let place = place(s)?;
    let (key, value) = database_note(database.0, s.env().now());
    let mut batch = WriteBatch { at: place.source.at(s)?, ..WriteBatch::default() };
    batch.put(key, value);
    if !matches!(place.source.kv(s)?.borrow_mut().write(batch)?, KvWrite::Done(_)) {
        return Err(SqlError::internal("the note of a database was not written"));
    }
    slots::drop_of(s, database)?;
    stat::fated(s, Key { kind: Kind::Database, database, object: 0 }, Fate::Dropped);
    Ok(())
}

/// Frees the keys of the databases that are not there, some time after they went, and gives how many they were. The
/// background work of a node calls it, outside any transaction.
///
/// # Errors
///
/// The ranges do not answer.
pub fn sweep(s: &mut Session) -> SqlResult<usize> {
    let before = s.env().now() - GRACE;
    alone(s, |s| {
        let place = place(s)?;
        let (kv, at) = (place.source.kv(s)?, place.source.at(s)?);
        sweep_databases(&kv, at, before)
    })
}
