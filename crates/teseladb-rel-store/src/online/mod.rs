//! Making and dropping an index while the rows of its table change (FR-009, D-257). The model is
//! `spec/tla/OnlineSchemaChange.tla`.
//!
//! The index goes through states that its row of `pg_index` tells, each in a transaction of its own, and the next one
//! waits until every node has the last. The rows that were there get their entries by batches: a batch locks its rows,
//! reads them as they are and writes their entries with a note of how far it went, so whoever starts again goes on from
//! there. Whoever fills an index never waits while it holds rows of others, so it is in no deadlock with who changes them.
//! These functions run outside any transaction, as the commands with `CONCURRENTLY` do.

#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_keys::rel::row::RowView;
use teseladb_keys::rel::{DESCRIPTOR, PART_LEN, TableSpace, tag};
use teseladb_rel_catalog::lock;
use teseladb_rel_core::ids::{pg_class, pg_index};
use teseladb_rel_core::relation::IndexInfo;
use teseladb_rel_core::services::{Built, Isolation, RowLock, WaitPolicy};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult};

use crate::build::{duplicated, holder, renew_index, verify, write_version};
use crate::heap::{Reader, decode};
use crate::index::{brin, distance, size, tree};
use crate::key::corrupted;
use crate::kv::{Expect, KvWrite, LockOutcome, ScanOpts, See, Span, WriteBatch};
use crate::store::RelStore;
use crate::table::{Entry, Index, Method, entry_row, forget};
use teseladb_rel_ddl::index::note_built;
use teseladb_rel_ddl::restricted::as_owner;

/// The rows of a batch.
const BATCH: usize = 512;
/// What follows the number of the part of an index in the key of the note of how far its rows go.
const PROGRESS: u8 = 1;

/// Where an index is between not being there and being read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Who changes a row removes its old entry.
    DeleteOnly,
    /// Who changes a row writes the new one too.
    WriteOnly,
    /// It is read.
    Public,
    /// Nobody touches it.
    Gone,
}

impl State {
    /// That of an index.
    pub fn of(info: &IndexInfo) -> SqlResult<State> {
        let flag = |column: i16| info.row.get(column).map_or(Ok(true), Datum::as_bool);
        Ok(if !flag(pg_index::INDISLIVE)? {
            State::Gone
        } else if !flag(pg_index::INDISREADY)? {
            State::DeleteOnly
        } else if !flag(pg_index::INDISVALID)? {
            State::WriteOnly
        } else {
            State::Public
        })
    }

    /// Leaves it in a row of `pg_index`.
    pub fn write(self, row: &Row) -> Row {
        let is = |states: &[State]| Some(states.contains(&self).into());
        row.with(pg_index::INDISLIVE, is(&[State::DeleteOnly, State::WriteOnly, State::Public]))
            .with(pg_index::INDISREADY, is(&[State::WriteOnly, State::Public]))
            .with(pg_index::INDISVALID, is(&[State::Public]))
    }
}

/// Runs something at a new snapshot of the transaction.
pub(crate) fn at_a_snapshot<T>(
    s: &mut Session,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let txn = s.txn();
    // The number goes before the moment, as the first one gives the transaction its place in the ranges.
    txn.xid(s)?;
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let done = run(s);
    txn.pop_snapshot(s);
    done
}

/// Runs something in a transaction of its own, with a snapshot for what it reads.
pub fn alone<T>(s: &mut Session, run: impl FnOnce(&mut Session) -> SqlResult<T>) -> SqlResult<T> {
    let txn = s.txn();
    if txn.depth(s) > 0 {
        return Err(SqlError::internal("a change of the schema by states inside a transaction"));
    }
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    let done = RelStore::of(s).and_then(|store| store.counted(s, |s| at_a_snapshot(s, run)));
    let ended = done.and_then(|done| txn.commit(s).map(|()| done));
    if ended.is_err() {
        // What did not commit is still open, and the first error is the one that counts.
        let _ = txn.rollback(s);
    }
    ended
}

/// The same, as the owner of the table of an index: the functions of the index are not to run as who makes it.
fn alone_as_owner<T>(
    s: &mut Session,
    index: Oid,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    alone(s, |s| {
        let table = s.relation(index)?.table;
        let owner = s.relation(table)?.row.oid(pg_class::RELOWNER)?;
        as_owner(s, owner, run)
    })
}

/// The state of an index, read in a transaction: the catalogs are not read outside one.
fn state_of(s: &mut Session, index: Oid) -> SqlResult<State> {
    alone(s, |s| {
        let rel = s.relation(index)?;
        let info = rel.index.as_ref();
        let missing = || SqlError::internal(format!("{} is not an index", rel.name));
        State::of(info.ok_or_else(missing)?)
    })
}

/// Waits until every node uses the state an index has, and the transactions that have something of its table that conflicts
/// with a lock end: `WaitForLockers`. It waits in a transaction of its own, so that the others see it.
fn wait_for_users(s: &mut Session, index: Oid, mode: i32) -> SqlResult<()> {
    let table = alone(s, |s| Ok(s.relation(index)?.table))?;
    let txn = s.txn();
    txn.wait_for_schema(s)?;
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    match txn.wait_for_lockers(s, table, mode) {
        Ok(()) => txn.commit(s),
        Err(error) => {
            // The first error is the one that counts.
            let _ = txn.rollback(s);
            Err(error)
        }
    }
}

/// Puts an index in a state, in the transaction.
fn set(s: &mut Session, index: Oid, state: State) -> SqlResult<()> {
    let row = s.need(CacheId::Indexrelid, &[index.into()])?;
    let catalog = s.catalog();
    catalog.update(s, pg_index::INDEX_RELATION_ID, state.write(&row))?;
    forget(s);
    Ok(())
}

/// An index of its table, open to write in it.
fn open(s: &mut Session, index: Oid) -> SqlResult<(Reader, Rc<Index>)> {
    let table = s.relation(index)?.table;
    let table = s.relation(table)?;
    let reader = RelStore::of(s)?.reader(s, &table, None)?;
    let found = reader.table.indexes.iter().find(|i| i.oid == index).cloned();
    let index = found.ok_or_else(|| {
        SqlError::internal(format!("index {index} is not of the table {}", table.name))
    })?;
    Ok((reader, index))
}

/// The key of the note of how far the rows of an index go.
pub fn note_key(space: TableSpace, part: u32) -> Vec<u8> {
    let mut key = space.part(DESCRIPTOR);
    key.extend_from_slice(&part.to_be_bytes());
    key.push(PROGRESS);
    key
}

/// Makes ready an index that has just been written in the catalog in the state [`State::DeleteOnly`], in the same
/// transaction.
pub fn prepare(s: &mut Session, index: Oid) -> SqlResult<()> {
    let (reader, index) = open(s, index)?;
    if index.method == Method::Distance {
        distance::check(&index)?;
    }
    write_version(s, &reader, &index)?;
    forget(s);
    Ok(())
}

/// Takes an index from the state it is in to being read, and fills it. When it fails, the index is empty again and nobody
/// writes in it, so that what is wrong in a row does not keep others from changing it. If the node stops in the middle, the
/// index stays as it was in its last state. Calling it again goes on from there.
pub fn build(s: &mut Session, index: Oid) -> SqlResult<()> {
    let state = state_of(s, index)?;
    match state {
        State::Public => return Ok(()),
        State::Gone => return Err(SqlError::internal(format!("index {index} is being dropped"))),
        State::DeleteOnly | State::WriteOnly => {}
    }
    complete(s, index, state).inspect_err(|_| {
        // The first error is the one that counts. Without this the index stays being written, as when the node stops.
        let _ = take_back(s, index);
    })
}

/// Leaves an index that could not be filled as when it began: empty, and with nobody writing in it. It is emptied once
/// no statement uses the table as it was, so that no entry goes to the storage it leaves.
fn take_back(s: &mut Session, index: Oid) -> SqlResult<()> {
    if state_of(s, index)? != State::WriteOnly {
        return Ok(());
    }
    alone(s, |s| {
        let (reader, open) = open(s, index)?;
        // Rows that come from now on have no entry: who fills it again begins with the first one.
        let mut first = WriteBatch { at: reader.at, ..WriteBatch::default() };
        first.delete(note_key(reader.table.space, open.part));
        reader.kv.borrow_mut().write(first)?;
        set(s, index, State::DeleteOnly)
    })?;
    s.txn().wait_for_schema(s)?;
    alone(s, |s| {
        renew_index(s, index)?;
        prepare(s, index)
    })
}

fn complete(s: &mut Session, index: Oid, state: State) -> SqlResult<()> {
    let txn = s.txn();
    // Also when there are no rows. If it fails nobody has written in the index yet.
    let ready = |s: &mut Session| open(s, index)?.1.ready(s).map(|_| ());
    match state {
        State::DeleteOnly => {
            wait_for_users(s, index, lock::SHARE)?;
            alone_as_owner(s, index, ready)?;
            alone(s, |s| set(s, index, State::WriteOnly))?;
        }
        State::WriteOnly | State::Public | State::Gone => {}
    }
    wait_for_users(s, index, lock::SHARE)?;
    let mut built = Some(Built::default());
    loop {
        let filled = alone_as_owner(s, index, |s| batch(s, index, built))?;
        built = filled.built;
        match filled.then {
            Then::Next => {}
            Then::After(key) => {
                alone_as_owner(s, index, |s| wait_for_entry(s, index, key))?;
                continue;
            }
            Then::Nothing => break,
        }
        alone_as_owner(s, index, |s| gather(s, index, None))?;
    }
    alone_as_owner(s, index, |s| gather(s, index, Some(1)))?;
    // The entries are from after the rows: who still reads at a moment before them would not find its rows by the index.
    txn.wait_for_older_snapshots(s)?;
    alone_as_owner(s, index, |s| {
        let (reader, open) = open(s, index)?;
        verify(s, &reader, &open)?;
        if open.method == Method::Distance {
            distance::note_little_data(s, &reader, &open)?;
        }
        let mut last = WriteBatch { at: reader.at, ..WriteBatch::default() };
        last.delete(note_key(reader.table.space, open.part));
        reader.kv.borrow_mut().write(last)?;
        set(s, index, State::Public)?;
        if open.method == Method::Brin
            && let Some(built) = &mut built
        {
            // Its entries are the runs.
            let (source, rel) = (RelStore::of(s)?.source, s.relation(index)?);
            built.index = crate::size::keys(&source, s, &rel)?;
        }
        note_built(s, (reader.table.rel.oid, index), built)
    })?;
    txn.wait_for_schema(s)
}

/// Takes an index out of use, so that it can be dropped in a transaction that waits for nobody.
pub fn leave(s: &mut Session, index: Oid) -> SqlResult<()> {
    let state = state_of(s, index)?;
    if state == State::Public {
        alone(s, |s| set(s, index, State::WriteOnly))?;
        wait_for_users(s, index, lock::ACCESS_EXCLUSIVE)?;
    }
    if state != State::Gone {
        alone(s, |s| set(s, index, State::Gone))?;
    }
    wait_for_users(s, index, lock::ACCESS_EXCLUSIVE)
}

/// Puts the loose entries of an index in its trees or its runs.
pub(crate) fn gather(s: &mut Session, index: Oid, least: Option<usize>) -> SqlResult<()> {
    let (reader, index) = open(s, index)?;
    if index.is_tree() {
        let source = RelStore::of(s)?.source;
        tree::merge(&source, s, &reader, &index, least)?;
    } else if index.method == Method::Brin {
        brin::build::merge(s, &reader, &index, least.unwrap_or(tree::LEAST_LOOSE))?;
    }
    Ok(())
}

/// What comes after a batch.
enum Then {
    /// The next one.
    Next,
    /// The same rows again, once nobody holds the key of this entry: nothing was written.
    After(Vec<u8>),
    /// There are no more rows.
    Nothing,
}

/// What a batch has done.
struct Filled {
    /// What to do now.
    then: Then,
    /// What there is with it since the first row; `None` when others were done before by who did not end.
    built: Option<Built>,
}

/// Waits until nobody holds the key of an entry. Its transaction has nothing else that others may want.
fn wait_for_entry(s: &mut Session, index: Oid, key: Vec<u8>) -> SqlResult<()> {
    let (reader, _) = open(s, index)?;
    reader.kv.borrow_mut().lock(&[key], reader.at, RowLock::Update, WaitPolicy::Block)?;
    Ok(())
}

/// Locks the first rows of some, and leaves out from the first one that another transaction holds. It waits only for the
/// first of all, when it holds none yet.
fn lock_first(reader: &Reader, keys: &mut Vec<Vec<u8>>) -> SqlResult<()> {
    let mut kv = reader.kv.borrow_mut();
    let Some((first, rest)) = keys.split_first() else { return Ok(()) };
    kv.lock(std::slice::from_ref(first), reader.at, RowLock::Share, WaitPolicy::Block)?;
    let locked = kv.lock(rest, reader.at, RowLock::Share, WaitPolicy::Skip)?;
    let free = locked.iter().take_while(|l| matches!(l, LockOutcome::Locked)).count();
    keys.truncate(1 + free);
    Ok(())
}

/// Writes the entries of the next rows, after those that were `built`.
fn batch(s: &mut Session, index: Oid, mut built: Option<Built>) -> SqlResult<Filled> {
    let (reader, index) = open(s, index)?;
    let reader = reader.seeing(See::Latest);
    let (space, at) = (reader.table.space, reader.at);
    let note = note_key(space, index.part);
    let mut span = Span::prefix(reader.table.row_key(&[]));
    if let Some(found) = reader.kv.borrow_mut().get(&note, at)? {
        let done = found.bytes.strip_prefix(&[tag::RECORD]);
        span.start = done.ok_or_else(|| corrupted("the note of an index"))?.to_vec();
        built = built.filter(|b| b.table > 0);
    }
    let opts = ScanOpts { limit: BATCH as u64, ..ScanOpts::default() };
    let mut cursor = reader.kv.borrow_mut().scan(span, at, opts)?;
    let mut keys = Vec::with_capacity(BATCH);
    while keys.len() < BATCH
        && let Some((key, _)) = cursor.next()?
    {
        keys.push(key);
    }
    drop(cursor);
    lock_first(&reader, &mut keys)?;
    let Some(last) = keys.last() else { return Ok(Filled { then: Then::Nothing, built }) };
    let next = [&[tag::RECORD][..], last, &[0]].concat();
    let values = reader.kv.borrow_mut().get_many(&keys, at)?;
    let mut now = built.unwrap_or_default();
    let empty = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
    let mut writes = Writes { batch: empty, rows: Vec::new() };
    for (key, value) in keys.iter().zip(values) {
        s.check()?;
        let Some(value) = value else { continue };
        let suffix = &key[PART_LEN..];
        let Some(row) = decode(s, &reader, suffix, &value)? else { continue };
        let number = RowView::open(&value.bytes).map_or(0, |v| v.head.number);
        let row = Rc::new(row.row);
        now.table += 1;
        for entry in index.entries(s, space, (suffix, number), &row)? {
            size::check(s, &reader.table, &index, &row, &entry, number)?;
            now.index += 1;
            if let Some(against) = writes.add(entry, suffix, &row) {
                return Err(duplicated(s, &reader.table, &index, &against));
            }
        }
    }
    writes.batch.put(note, next);
    Ok(match writes.make(s, &reader, &index)? {
        None => Filled { then: Then::Next, built: built.map(|_| now) },
        Some(held) => Filled { then: Then::After(held), built },
    })
}

/// The writes of a batch with the row of each one.
struct Writes {
    batch: WriteBatch,
    rows: Vec<(Vec<u8>, Rc<Row>)>,
}

impl Writes {
    /// Adds an entry; gives the row of the batch that already has its key.
    fn add(&mut self, entry: Entry, suffix: &[u8], row: &Rc<Row>) -> Option<Rc<Row>> {
        if entry.unique
            && let Some(at) = self.batch.ops.iter().position(|op| op.key == entry.key)
        {
            return self.rows.get(at).map(|(_, row)| row.clone());
        }
        let expect = if entry.unique { Expect::Absent } else { Expect::Any };
        self.batch.add(entry.key, Some(entry.value), expect);
        self.rows.push((suffix.to_vec(), row.clone()));
        None
    }

    /// Writes them all, or none when another transaction holds the key of one, which it gives.
    fn make(
        mut self,
        s: &mut Session,
        reader: &Reader,
        index: &Index,
    ) -> SqlResult<Option<Vec<u8>>> {
        loop {
            let written = reader.kv.borrow_mut().write(self.batch.clone())?;
            match written {
                KvWrite::Done(_) => return Ok(None),
                // Who changed the row since the index is written in has already left its entry.
                KvWrite::Exists { op, value } => {
                    let (suffix, row) = self.rows.get(op).ok_or_else(|| corrupted("an index"))?;
                    let key = &self.batch.ops[op].key;
                    if entry_row(key, &value.bytes)?.0 != suffix {
                        let first = holder(s, reader, index, row, &value)?;
                        let first = first.as_ref().unwrap_or(row);
                        return Err(duplicated(s, &reader.table, index, first));
                    }
                    self.batch.ops[op].expect = Expect::Version(value.version);
                }
                KvWrite::Changed { op, .. } => self.batch.ops[op].expect = Expect::Absent,
                KvWrite::Blocked { op } => return Ok(Some(self.batch.ops.swap_remove(op).key)),
            }
        }
    }
}
