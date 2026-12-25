//! The transactions that changed the tables, one after the other as they were committed. The reference takes them out of its
//! log and puts their changes together (replication/logical/decode.c and reorderbuffer.c); here the ranges keep every version
//! of a row for a time, so a transaction is what was written at a mark, and only what is left of a row is told: a row that a
//! transaction changes twice changed once.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::changes::Versioned;
use teseladb_rel_catalog::forms::{Form, PgIndex};
use teseladb_rel_catalog::relcache::key_indexes;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{
    CacheId, HashMap, HashSet, Oid, Relation, Row, Session, SqlError, SqlResult,
};
use teseladb_rel_store::heap::{self, Reader};
use teseladb_rel_store::kv::{KvValue, ReadAt, Version, whole};
use teseladb_rel_store::table::{Table, space_of};
use teseladb_rel_txn::client::{Client, Mark, Name};
use teseladb_rel_txn::port::{History, before};

use super::history;
use super::log::{self, Entry};
use super::node::{self, Shared, shared};
use super::past::{Past, Schema};
use super::{Lsn, position};
use crate::node::leases::{Part, key};

/// The rows of a read of what was there before.
const PAGE: usize = 1_000;
/// Between 1970 and 2000, in milliseconds.
const EPOCH_MS: i64 = 946_684_800_000;

/// What a transaction did.
#[derive(Clone, Debug)]
pub(super) enum Event {
    /// A row of a table is new.
    Insert(Rc<Relation>, Row),
    /// It changed. What it was goes when it is needed to find it.
    Update(Rc<Relation>, Option<Row>, Row),
    /// It is gone. Without what tells it apart nobody can find it.
    Delete(Rc<Relation>, Option<Row>),
    /// Some tables were emptied, maybe with those that point to them and with their sequences.
    Truncate { tables: Vec<Rc<Relation>>, cascade: bool, restart: bool },
    /// A program says something.
    Message { transactional: bool, prefix: String, content: Vec<u8> },
}

/// A transaction that was committed.
#[derive(Clone, Debug)]
pub(super) struct Commit {
    /// Its mark.
    pub(super) at: Hlc,
    /// Its number, 0 for one that only removed rows: what is removed does not keep who did it.
    pub(super) xid: u32,
    /// The origin it was replayed from and where it was committed there.
    pub(super) origin: Option<(Oid, Lsn)>,
    /// What it did.
    pub(super) events: Vec<Event>,
}

impl Commit {
    /// Where it was committed.
    pub(super) fn position(&self) -> Lsn {
        position(self.at)
    }

    /// When it was committed, in microseconds since 2000.
    pub(super) fn time(&self) -> i64 {
        timestamp(self.at)
    }
}

/// A mark as microseconds since 2000.
pub(super) fn timestamp(at: Hlc) -> i64 {
    (at.physical.cast_signed() - EPOCH_MS) * 1_000
}

/// What says which tables are read.
pub(super) trait Wanted {
    /// The schema changed: this is the session of the new one. The tables whose rows are read come back.
    fn tables(&mut self, past: &mut Session) -> SqlResult<Vec<Rc<Relation>>>;
}

/// Reads the transactions in the order of their marks.
pub(super) struct Changes {
    /// Up to where they were read.
    pub(super) upto: Hlc,
    past: Option<Past>,
    tables: Vec<Rc<Relation>>,
}

/// The keys whose changes are read, between two marks.
struct Window<'a> {
    shared: &'a Shared,
    from: Hlc,
    to: Hlc,
}

impl Window<'_> {
    /// The versions of an interval, and no more than what is known of it from now on.
    fn read(&mut self, span: &(Vec<u8>, Vec<u8>)) -> SqlResult<Vec<Versioned>> {
        if self.to <= self.from {
            return Ok(Vec::new());
        }
        let History { rows, resolved } =
            self.shared.cluster.history((&span.0, &span.1), self.from, self.to)?;
        history::check(self.shared, (&span.0, &span.1), self.from)?;
        self.to = resolved;
        Ok(rows)
    }
}

fn only(key: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
    let end = [&key[..], &[0]].concat();
    (key, end)
}

fn number(bytes: &[u8]) -> SqlResult<u64> {
    let bytes = bytes.try_into().map_err(|_| SqlError::internal("a version that is no number"))?;
    Ok(u64::from_be_bytes(bytes))
}

/// The keys of the versions of the schema: that of the database, and that of what all of them share.
fn version_keys(shared: &Shared, database: Oid) -> [Vec<u8>; 2] {
    [database, Oid::INVALID].map(|of| key(&shared.root, Part::Version, of, &[]))
}

/// The schema there was at a mark.
fn schema(shared: &Shared, database: Oid, mark: Hlc) -> SqlResult<Schema> {
    let mut client = Client::new(shared.cluster.clone());
    let found = client.get(&Mark::of(mark), None, &version_keys(shared, database))?;
    let mut found = found.into_iter().map(|v| v.map_or(Ok(0), |v| number(&v.bytes)));
    let mut next = || found.next().unwrap_or(Ok(0));
    Ok(Schema { own: next()?, shared: next()? })
}

/// What was written at a key.
fn value_of(row: &Versioned) -> SqlResult<Option<KvValue>> {
    let Some((_, stored)) = &row.value else { return Ok(None) };
    let (name, bytes) = stored
        .split_first_chunk::<{ Name::LEN }>()
        .ok_or_else(|| SqlError::internal("a value without the write that left it"))?;
    Ok(Some(KvValue { bytes: Rc::from(bytes), version: Version(*name), pending: None }))
}

/// The number of the transaction of a write.
fn xid_of(version: &Version) -> u32 {
    let [.., a, b, c, d] = version.0[..8] else { return 0 };
    u32::from_be_bytes([a, b, c, d])
}

/// What a key had before a transaction and what it left there.
type Pair = (Option<KvValue>, Option<KvValue>);

/// The place of an event in its transaction: what was removed has none, and goes first, so that nothing new finds its key
/// taken.
type Order = (Version, usize);

/// The transactions of a window as they are put together.
#[derive(Default)]
struct Drafts(BTreeMap<Hlc, Vec<(Order, Event)>>);

/// A table whose changes are read.
struct Source {
    reader: Reader,
    /// Whether the whole row that was goes with its changes.
    full: bool,
    /// The columns that tell its rows apart.
    identity: Vec<i16>,
}

/// The columns that tell the rows of a table apart for a replica.
pub(super) fn identity(s: &mut Session, relation: &Relation) -> SqlResult<Vec<i16>> {
    let (_, index) = key_indexes(s, relation)?;
    if !index.is_valid() {
        return Ok(Vec::new());
    }
    let index = PgIndex::of(&*s.need(CacheId::Indexrelid, &[index.into()])?)?;
    let mut columns = index.indkey.0;
    columns.truncate(index.indnkeyatts as usize);
    Ok(columns)
}

impl Source {
    fn row(&self, s: &mut Session, at: Hlc, suffix: &[u8], value: &KvValue) -> SqlResult<Row> {
        let reader = Reader { at: ReadAt { mark: at, ..self.reader.at }, ..self.reader.clone() };
        let row = heap::decode(s, &reader, suffix, value)?;
        row.map(|r| r.row).ok_or_else(|| SqlError::internal("a row that went to another key"))
    }

    fn table(&self) -> Rc<Relation> {
        self.reader.table.rel.clone()
    }

    /// What of an old row tells it apart: all of it, only its key, or nothing.
    fn key_of(&self, old: Row) -> Option<Row> {
        if self.full {
            return Some(old);
        }
        let kept = |(n, v): (i16, Option<_>)| v.filter(|_| self.identity.contains(&n));
        let key = (1i16..).zip(old.0).map(kept).collect();
        (!self.identity.is_empty()).then_some(Row(key))
    }

    fn update(&self, old: Row, new: Row) -> Event {
        let same = !self.full && self.identity.iter().all(|c| old.get(*c) == new.get(*c));
        let old = if same { None } else { self.key_of(old) };
        Event::Update(self.table(), old, new)
    }

    /// What a transaction did to the rows of the table, from what it did to their keys.
    fn events(
        &self,
        s: &mut Session,
        at: Hlc,
        keys: &BTreeMap<Vec<u8>, Pair>,
        out: &mut Vec<(Order, Event)>,
    ) -> SqlResult<()> {
        let was = before(at);
        let is_row = |v: &&KvValue| heap::forwarded(v).is_none();
        // Where the rows that were there went.
        let mut moved: HashSet<&Vec<u8>> = HashSet::default();
        for (suffix, (old, new)) in keys {
            let Some(old) = old.as_ref().filter(is_row) else { continue };
            let mut to = (suffix, new.as_ref());
            while let Some(next) = to.1.and_then(heap::forwarded) {
                let Some((suffix, (_, new))) = keys.get_key_value(next) else {
                    return Err(SqlError::internal("a row went to a key that was not written"));
                };
                to = (suffix, new.as_ref());
            }
            let old = self.row(s, was, suffix, old)?;
            let place = out.len();
            match to {
                (suffix, Some(new)) => {
                    moved.insert(suffix);
                    let row = self.row(s, at, suffix, new)?;
                    out.push(((new.version, place), self.update(old, row)));
                }
                (_, None) => {
                    let event = Event::Delete(self.table(), self.key_of(old));
                    out.push(((Version::default(), place), event));
                }
            }
        }
        for (suffix, (_, new)) in keys {
            let Some(new) = new.as_ref().filter(is_row) else { continue };
            if !moved.contains(suffix) {
                let row = self.row(s, at, suffix, new)?;
                out.push(((new.version, out.len()), Event::Insert(self.table(), row)));
            }
        }
        Ok(())
    }
}

impl Changes {
    /// From above a mark on.
    pub(super) fn new(upto: Hlc) -> Changes {
        Changes { upto, past: None, tables: Vec::new() }
    }

    /// The session of the schema of the transactions that were read last.
    pub(super) fn past(&mut self) -> SqlResult<&mut Session> {
        let past = self.past.as_mut();
        past.map(|p| &mut p.s).ok_or_else(|| SqlError::internal("nothing was read yet"))
    }

    /// Goes on with the schema of a mark.
    fn use_schema(
        &mut self,
        s: &mut Session,
        shared: &Shared,
        mark: Hlc,
        wanted: &mut dyn Wanted,
    ) -> SqlResult<()> {
        let there = schema(shared, s.database, mark)?;
        if let Some(past) = &mut self.past
            && past.schema() == there
        {
            return Ok(());
        }
        let mut past = Past::open(s, mark, there)?;
        self.tables = wanted.tables(&mut past.s)?;
        self.past = Some(past);
        Ok(())
    }

    /// The next transactions, of those committed up to a mark. All of them were made with the same schema, that of
    /// [`Changes::past`]. None may come back though there are more: `upto` says how far it got.
    pub(super) fn next(
        &mut self,
        s: &mut Session,
        to: Hlc,
        wanted: &mut dyn Wanted,
    ) -> SqlResult<Vec<Commit>> {
        let shared = shared(s)?;
        let mut window = Window { shared: &shared, from: self.upto, to };
        let mut turns = BTreeSet::new();
        for key in version_keys(&shared, s.database) {
            turns.extend(window.read(&only(key))?.into_iter().map(|row| row.ts));
        }
        let mut turns = turns.into_iter().filter(|at| *at <= window.to);
        let first = turns.next();
        let (mark, end) = match first {
            // The first thing that is read is a change of the schema.
            Some(at) if before(at) <= self.upto => (at, turns.next().map(before)),
            _ => (self.upto, first.map(before)),
        };
        window.to = window.to.min(end.unwrap_or(window.to));
        if window.to <= self.upto {
            return Ok(Vec::new());
        }
        let mut spaces: HashMap<Oid, _> = HashMap::default();
        if mark != self.upto {
            self.use_schema(s, &shared, self.upto, wanted)?;
            for table in self.tables.clone() {
                spaces.insert(table.oid, space_of(self.past()?, &table)?);
            }
        }
        self.use_schema(s, &shared, mark, wanted)?;
        let origins = window.read(&whole(key(&shared.root, Part::Progress, Oid::INVALID, &[])))?;
        let mut drafts = Drafts::default();
        let emptied = self.log(&mut window, s.database, &mut drafts)?;
        for table in self.tables.clone() {
            let rewritten = |now: &Table| {
                spaces.get(&table.oid).is_some_and(|was| *was != now.space)
                    && !emptied.contains(&(mark, table.oid))
            };
            self.read(&mut window, &table, &rewritten, &mut drafts)?;
        }
        self.upto = window.to;
        drafts.0.retain(|at, _| *at <= window.to);
        drafts.0.into_iter().map(|(at, events)| commit(at, events, &origins)).collect()
    }

    /// Reads what the rows do not tell, and gives when each table was emptied.
    fn log(
        &mut self,
        window: &mut Window<'_>,
        database: Oid,
        drafts: &mut Drafts,
    ) -> SqlResult<HashSet<(Hlc, Oid)>> {
        let mut emptied = HashSet::default();
        for row in window.read(&whole(log::prefix(window.shared, database)))? {
            let Some(value) = value_of(&row)? else { continue };
            let event = match Entry::decode(&value.bytes)? {
                Entry::Message { transactional, prefix, content } => {
                    Event::Message { transactional, prefix, content }
                }
                Entry::Truncate { tables, cascade, restart } => {
                    emptied.extend(tables.iter().map(|table| (row.ts, *table)));
                    let past = self.past()?;
                    let mut there = Vec::new();
                    for table in tables {
                        there.extend(past.catalog().relation(past, table)?);
                    }
                    Event::Truncate { tables: there, cascade, restart }
                }
            };
            let events = drafts.0.entry(row.ts).or_default();
            events.push(((value.version, events.len()), event));
        }
        Ok(emptied)
    }

    fn source(&mut self, table: &Rc<Relation>) -> SqlResult<Source> {
        let past = self.past.as_mut();
        let past = past.ok_or_else(|| SqlError::internal("there is no schema to read with"))?;
        let at = ReadAt { mark: past.mark, ..ReadAt::default() };
        let kv = past.kv.clone();
        let table = Table::open(&mut past.s, table, &kv, at)?;
        let how = table.rel.row.char(pg_class::RELREPLIDENT)?;
        let identity = identity(&mut past.s, &table.rel)?;
        let reader = Reader { table, kv, at, columns: None, division: None };
        Ok(Source { reader, full: how == pg_class::REPLICA_IDENTITY_FULL, identity })
    }

    /// Reads the changes of a table.
    fn read(
        &mut self,
        window: &mut Window<'_>,
        table: &Rc<Relation>,
        rewritten: &dyn Fn(&Table) -> bool,
        drafts: &mut Drafts,
    ) -> SqlResult<()> {
        let source = self.source(table)?;
        let open = source.reader.table.clone();
        let prefix = open.space.part(open.layout.part);
        let versions = window.read(&whole(prefix.clone()))?;
        let first = first_values(&source, window.from, &versions)?;
        let mut commits: BTreeMap<Hlc, BTreeMap<Vec<u8>, Pair>> = BTreeMap::new();
        for (i, row) in versions.iter().enumerate() {
            // The versions of a key come from the newest.
            let old = match versions.get(i + 1).filter(|older| older.key == row.key) {
                Some(older) => value_of(older)?,
                None => first.get(row.key.as_slice()).cloned(),
            };
            let suffix = row.key[prefix.len()..].to_vec();
            commits.entry(row.ts).or_default().insert(suffix, (old, value_of(row)?));
        }
        // A command that writes a table again, as one that changes the type of a column, does not change its rows.
        let skipped = (rewritten(&open) && self.is_turn()).then_some(self.turn());
        let s = self.past()?;
        for (at, keys) in commits {
            if at <= window.to && Some(at) != skipped {
                source.events(s, at, &keys, drafts.0.entry(at).or_default())?;
            }
        }
        Ok(())
    }

    /// The mark of the schema in use.
    fn turn(&self) -> Hlc {
        self.past.as_ref().map(|p| p.mark).unwrap_or_default()
    }

    /// Whether what is read begins with the change that made it.
    fn is_turn(&self) -> bool {
        self.turn() > self.upto
    }
}

/// What the keys had when the window began.
fn first_values<'a>(
    source: &Source,
    from: Hlc,
    versions: &'a [Versioned],
) -> SqlResult<HashMap<&'a [u8], KvValue>> {
    let mut keys: Vec<&[u8]> = versions.iter().map(|v| v.key.as_slice()).collect();
    keys.dedup();
    let mut found = HashMap::default();
    let at = ReadAt { mark: from, ..ReadAt::default() };
    for page in keys.chunks(PAGE) {
        let asked: Vec<Vec<u8>> = page.iter().map(|k| k.to_vec()).collect();
        let values = source.reader.kv.borrow_mut().get_many(&asked, at)?;
        found.extend(page.iter().copied().zip(values).filter_map(|(k, v)| v.map(|v| (k, v))));
    }
    Ok(found)
}

fn commit(at: Hlc, mut events: Vec<(Order, Event)>, origins: &[Versioned]) -> SqlResult<Commit> {
    events.sort_by_key(|(order, _)| *order);
    let xid = events.last().map_or(0, |((version, _), _)| xid_of(version));
    let origin = origins.iter().find(|row| row.ts == at && row.value.is_some());
    let origin = origin.map(|row| node::replayed(&row.key, value_of(row)?)).transpose()?.flatten();
    Ok(Commit { at, xid, origin, events: events.into_iter().map(|(_, event)| event).collect() })
}
