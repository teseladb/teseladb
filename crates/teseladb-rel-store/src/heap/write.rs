//! Changing rows, together with their entries in the indexes.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::row::Head;
use teseladb_rel_core::services::{RowId, RowLock, StoredRow, WaitPolicy, WriteOutcome};
use teseladb_rel_core::{HashSet, Oid, Row, Session, Severity, SqlError, SqlResult, states};

use super::{
    Changed, Counter, KeptRows, Reader, count_changes, decode, forwarded, next_number, row_id,
    split_id,
};
use crate::index::{search, size, tree, unique};
use crate::kv::{
    Expect, KvHandle, KvValue, KvWrite, LockedAs, ScanOpts, See, Span, Version, WriteBatch,
};
use crate::large;
use crate::row::Encoded;
use crate::table::{Entry, Index, MOVED, Table, entry_row, is_entry};

/// Entries of a row by their key, each with its index.
type Entries = BTreeMap<Vec<u8>, (Oid, Entry)>;

/// What changes the rows of a table for a statement.
pub struct Writer {
    /// The table, at the moment of the statement.
    pub reader: Reader,
    /// The transaction.
    pub xid: u64,
    /// What the sessions of the core have changed.
    pub(crate) changed: Rc<Changed>,
}

/// A batch in which each write knows whose it is.
#[derive(Default)]
pub(super) struct Plan {
    batch: WriteBatch,
    /// The index of each write that nobody else can have made, with the key of the row it is of.
    owners: BTreeMap<usize, Oid>,
}

/// Adds the pieces of the values a row keeps apart.
pub fn large_ops(batch: &mut WriteBatch, space: TableSpace, row: &Encoded) {
    for (number, bytes) in &row.external {
        large::put(batch, space, *number, bytes);
    }
}

/// Adds entries that nobody has to look at.
pub fn put_entries(batch: &mut WriteBatch, entries: Vec<Entry>) {
    entries.into_iter().for_each(|e| batch.put(e.key, e.value));
}

/// Whether an error is of the statement and not of what it was working out: it was cancelled, there is no room, or the
/// transaction has to begin again.
pub(super) fn stops(error: &SqlError) -> bool {
    ["40", "53", "57"].iter().any(|class| error.code.as_str().starts_with(class))
}

fn serialization() -> SqlError {
    SqlError::new(states::T_R_SERIALIZATION_FAILURE, "could not serialize access to a row")
}

impl Plan {
    pub(super) fn at(reader: &Reader) -> Plan {
        let batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
        Plan { batch, owners: BTreeMap::new() }
    }

    /// Whether no two writes are of the same key.
    pub(super) fn has_each_key_once(&self) -> bool {
        let mut keys: HashSet<&[u8]> = HashSet::default();
        self.batch.ops.iter().all(|op| keys.insert(op.key.as_slice()))
    }

    /// Adds an entry; only of a unique index can it find another.
    fn entry(&mut self, index: Oid, entry: Entry) {
        let expect = if entry.unique { Expect::Absent } else { Expect::Any };
        if entry.unique {
            self.owners.insert(self.batch.ops.len(), index);
        }
        self.batch.add(entry.key, Some(entry.value), expect);
    }
}

/// The entries of a new row in an index, which has to take its values.
fn new_entries(
    s: &mut Session,
    index: &Index,
    space: TableSpace,
    name: (&[u8], u64),
    row: &Row,
) -> SqlResult<Vec<Entry>> {
    let entries = index.entries(s, space, name, row)?;
    if index.is_tree() && !entries.is_empty() {
        tree::check(s, index, row)?;
    }
    Ok(entries)
}

impl Writer {
    pub(super) fn table(&self) -> &Rc<Table> {
        &self.reader.table
    }

    pub(super) fn kv(&self) -> &KvHandle {
        &self.reader.kv
    }

    fn encode(&self, s: &mut Session, row: &Row, number: u64) -> SqlResult<Encoded> {
        let (kv, table) = (self.kv(), self.table());
        let mut value = |s: &mut Session| next_number(s, kv, table.space, Counter::Values);
        table.format.encode(s, Head { xid: self.xid, number }, row, &mut value)
    }

    /// The indexes a row goes in, those of the caller first, so that their duplicates are the ones found.
    fn indexes(&self, first: &[Oid]) -> Vec<Rc<Index>> {
        let (mut out, rest): (Vec<_>, Vec<_>) =
            self.table().indexes.iter().cloned().partition(|i| first.contains(&i.oid));
        out.extend(rest);
        out
    }

    /// The first row that cannot be with one, in the indexes of a list whose keys do not tell it.
    fn against(
        &self,
        s: &mut Session,
        indexes: &[Rc<Index>],
        row: &Row,
        own: Option<&[u8]>,
    ) -> SqlResult<Option<WriteOutcome>> {
        for index in indexes {
            if let Some(other) = unique::conflict(s, &self.reader, index, row, own)? {
                let existing = Some(other.id);
                return Ok(Some(WriteOutcome::Duplicate { index: index.oid, existing }));
            }
        }
        Ok(None)
    }

    /// Adds a row and its entries. The caller handles the duplicates of the indexes in `first`: when there is one,
    /// nothing is written.
    pub fn insert(&self, s: &mut Session, row: &Row, first: &[Oid]) -> SqlResult<WriteOutcome> {
        let mut looked = self.indexes(first);
        looked.retain(|i| unique::looks_now(i));
        let handled = looked.iter().take_while(|i| first.contains(&i.oid)).count();
        loop {
            s.check()?;
            if let Some(outcome) = self.against(s, &looked[..handled], row, None)? {
                return Ok(outcome);
            }
            let id = match self.put(s, row, first)? {
                WriteOutcome::Done(id) => id,
                outcome => return Ok(outcome),
            };
            let own = split_id(&id)?.1;
            match self.against(s, &looked, row, Some(own))? {
                None => return Ok(WriteOutcome::Done(id)),
                Some(WriteOutcome::Duplicate { index, .. }) if first.contains(&index) => {
                    // Another one came between the look and the write: this one never was.
                    self.delete(s, &id, WaitPolicy::Block)?;
                }
                Some(outcome) => return Ok(outcome),
            }
        }
    }

    /// Adds rows and their entries in one batch: where each one is, or the place of the first that could not be added with
    /// what came of it.
    pub fn insert_all(
        &self,
        s: &mut Session,
        rows: &[Row],
    ) -> SqlResult<Result<Vec<RowId>, (usize, WriteOutcome)>> {
        // An index that is looked at for each row has to have the ones before it.
        if rows.len() < 2 || self.table().indexes.iter().any(|i| unique::looks_now(i)) {
            return self.insert_each(s, rows);
        }
        let mut plan = Plan::at(&self.reader);
        // The key of each row, and where its writes end in the batch.
        let mut placed = Vec::with_capacity(rows.len());
        for row in rows {
            s.check()?;
            let suffix = match self.plan_row(s, row, &[], &mut plan) {
                Ok(suffix) => suffix,
                Err(error) if stops(&error) => return Err(error),
                // Those before it may fail first.
                Err(_) => return self.insert_each(s, rows),
            };
            placed.push((suffix, plan.batch.ops.len()));
        }
        if !plan.has_each_key_once() {
            // Two of them have the same key: one by one, the second finds the first.
            return self.insert_each(s, rows);
        }
        self.count(rows.len())?;
        Ok(match self.run(s, plan)? {
            Ran::Done(version) => {
                Ok(placed.iter().map(|(suffix, _)| row_id(version, suffix)).collect())
            }
            Ran::Duplicate { op, index, existing } => {
                let at = placed.partition_point(|(_, end)| *end <= op);
                Err((at, WriteOutcome::Duplicate { index, existing }))
            }
            Ran::Changed { .. } => return Err(serialization()),
            Ran::Blocked => Err((0, WriteOutcome::WouldBlock)),
        })
    }

    /// Counts rows that change, for the statistics.
    pub(super) fn count(&self, rows: usize) -> SqlResult<()> {
        count_changes(&self.changed, self.kv(), self.table().space, rows)
    }

    fn insert_each(
        &self,
        s: &mut Session,
        rows: &[Row],
    ) -> SqlResult<Result<Vec<RowId>, (usize, WriteOutcome)>> {
        let mut ids = Vec::with_capacity(rows.len());
        for (at, row) in rows.iter().enumerate() {
            match self.insert(s, row, &[])? {
                WriteOutcome::Done(id) => ids.push(id),
                outcome => return Ok(Err((at, outcome))),
            }
        }
        Ok(Ok(ids))
    }

    fn put(&self, s: &mut Session, row: &Row, first: &[Oid]) -> SqlResult<WriteOutcome> {
        let mut plan = Plan::at(&self.reader);
        let suffix = self.plan_row(s, row, first, &mut plan)?;
        self.count(1)?;
        match self.run(s, plan)? {
            Ran::Done(version) => Ok(WriteOutcome::Done(row_id(version, &suffix))),
            Ran::Duplicate { index, existing, .. } => {
                Ok(WriteOutcome::Duplicate { index, existing })
            }
            Ran::Changed { .. } => Err(serialization()),
            Ran::Blocked => Ok(WriteOutcome::WouldBlock),
        }
    }

    /// Adds to a plan the writes of a new row and gives its key. Those of the indexes in `first` go before the others and each part
    /// goes by the number of its indexes, also the one the table itself is, so that the first repeated key is the one told.
    pub(super) fn plan_row(
        &self,
        s: &mut Session,
        row: &Row,
        first: &[Oid],
        plan: &mut Plan,
    ) -> SqlResult<Vec<u8>> {
        let table = self.table().clone();
        table.check_order()?;
        let number = next_number(s, self.kv(), table.space, Counter::Rows)?;
        let suffix = table.layout.encode(s, row, number)?;
        let encoded = self.encode(s, row, number)?;
        let mut entries = Vec::new();
        for index in self.indexes(first).iter().filter(|i| i.writes) {
            for entry in new_entries(s, index, table.space, (&suffix, number), row)? {
                size::check(s, &table, index, row, &entry, number)?;
                entries.push((index.oid, entry));
            }
        }
        let rank = |index: &Oid| (!first.contains(index), *index);
        let own = rank(&table.layout.owner);
        let (before, after): (Vec<_>, Vec<_>) =
            entries.into_iter().partition(|(index, _)| rank(index) < own);
        before.into_iter().for_each(|(index, entry)| plan.entry(index, entry));
        plan.owners.insert(plan.batch.ops.len(), table.layout.owner);
        plan.batch.add(table.row_key(&suffix), Some(encoded.bytes.clone()), Expect::Absent);
        after.into_iter().for_each(|(index, entry)| plan.entry(index, entry));
        large_ops(&mut plan.batch, table.space, &encoded);
        Ok(suffix)
    }

    /// Makes the writes of a plan. What a row that moved left at a key does not count as a row.
    pub(super) fn run(&self, s: &mut Session, mut plan: Plan) -> SqlResult<Ran> {
        loop {
            let written = self.kv().borrow_mut().write(plan.batch.clone())?;
            match written {
                KvWrite::Done(version) => return Ok(Ran::Done(version)),
                KvWrite::Exists { op, value } if forwarded(&value).is_some() => {
                    plan.batch.ops[op].expect = Expect::Version(value.version);
                }
                KvWrite::Exists { op, value } => {
                    let index = plan.owners.get(&op).copied().unwrap_or_default();
                    let key = &plan.batch.ops[op].key;
                    let existing = self.existing(s, index, key, &value)?;
                    return Ok(Ran::Duplicate { op, index, existing });
                }
                // Someone took the key a row had left.
                KvWrite::Changed { op, .. } if plan.owners.contains_key(&op) => {
                    plan.batch.ops[op].expect = Expect::Absent;
                }
                KvWrite::Changed { value, own, .. } => return Ok(Ran::Changed { value, own }),
                KvWrite::Blocked { .. } => return Ok(Ran::Blocked),
            }
        }
    }

    /// The row that already has a key of an index.
    fn existing(
        &self,
        s: &mut Session,
        index: Oid,
        key: &[u8],
        value: &KvValue,
    ) -> SqlResult<Option<RowId>> {
        let table = self.table();
        if index == table.layout.owner {
            self.keep(s, key, value);
            let suffix = &key[table.row_key(&[]).len()..];
            return Ok(Some(row_id(value.version, suffix)));
        }
        let (suffix, _) = entry_row(key, &value.bytes)?;
        let row = self.reader.seeing(See::Latest).value(suffix)?;
        if let Some(row) = &row {
            self.keep(s, &table.row_key(suffix), row);
        }
        Ok(row.map(|r| row_id(r.version, suffix)))
    }

    /// Keeps a row that was read as it is now, if the statement keeps those it changes.
    fn keep(&self, s: &mut Session, key: &[u8], value: &KvValue) {
        if let Some(kept) = KeptRows::of(s, self.table().rel.oid) {
            kept.add(key, self.reader.at.seeing(See::Latest), value);
        }
    }

    /// The value a write left at the key of a row, if the statement read it.
    pub(super) fn kept(&self, s: &mut Session, key: &[u8], version: Version) -> Option<KvValue> {
        KeptRows::of(s, self.table().rel.oid)?.left_by(key, version)
    }

    /// A row of the table from its value, which others may have written after the statement started.
    fn decoded(&self, s: &mut Session, suffix: &[u8], value: &KvValue) -> SqlResult<StoredRow> {
        let at = self.reader.at.seeing(See::Latest);
        let reader = Reader { at, columns: None, ..self.reader.clone() };
        decode(s, &reader, suffix, value)?.ok_or_else(serialization)
    }

    /// What happened to a row whose version is no longer the one of its identifier.
    fn lost(
        &self,
        s: &mut Session,
        suffix: &[u8],
        (value, own): (Option<KvValue>, bool),
    ) -> SqlResult<WriteOutcome> {
        if own {
            return Ok(WriteOutcome::SelfModified);
        }
        // Whoever goes on from what the others left has it.
        if let Some(value) = value.as_ref().filter(|v| forwarded(v).is_none()) {
            self.keep(s, &self.table().row_key(suffix), value);
        }
        self.reader.follow(suffix, value)
    }

    /// Takes a row for the transaction. The row as it is, or what happened to it.
    fn take(
        &self,
        s: &mut Session,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<Result<(StoredRow, KvValue), WriteOutcome>> {
        let (version, suffix) = split_id(id)?;
        let key = self.table().row_key(suffix);
        let latest = self.reader.at.seeing(See::Latest);
        // A row that is known to have changed is not locked: it would hold others for nothing.
        let read = match self.kept(s, &key, version) {
            Some(value) => Some(value),
            None => self.kv().borrow_mut().get(&key, latest)?.filter(|v| v.version == version),
        };
        if let Some(value) = read {
            let locked = self.kv().borrow_mut().lock_as(&key, latest, (lock, wait), version)?;
            match locked {
                LockedAs::Blocked => return Ok(Err(WriteOutcome::WouldBlock)),
                LockedAs::Same => {
                    self.keep(s, &key, &value);
                    return Ok(Ok((self.decoded(s, suffix, &value)?, value)));
                }
                // Whoever had it removed the row: a new one with its key waits for nobody.
                LockedAs::Other(None) => self.kv().borrow_mut().unlock(&key, latest)?,
                LockedAs::Other(Some(_)) => {}
            }
        }
        self.gone(s, &key, version, wait).map(Err)
    }

    /// What happened to a row that is no longer as a write left it, once whoever is changing it has ended.
    fn gone(
        &self,
        s: &mut Session,
        key: &[u8],
        version: Version,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        let suffix = &key[self.table().row_key(&[]).len()..];
        // A write that expects the version it had is refused, and says who made the last one.
        let mut probe = WriteBatch { at: self.reader.at, wait, ..WriteBatch::default() };
        probe.add(key.to_vec(), None, Expect::Version(version));
        probe.ops[0].lock = RowLock::KeyShare;
        let refused = self.kv().borrow_mut().write(probe)?;
        match refused {
            KvWrite::Changed { value, own, .. } => self.lost(s, suffix, (value, own)),
            KvWrite::Blocked { .. } => Ok(WriteOutcome::WouldBlock),
            _ => Err(serialization()),
        }
    }

    /// The row to change, or what happened to it. It is not locked: the write is refused if the row is no longer that one,
    /// and what it writes in other ranges waits for nobody while it does not have the row.
    fn read(
        &self,
        s: &mut Session,
        id: &RowId,
        (lock, wait): (RowLock, WaitPolicy),
    ) -> SqlResult<Result<(StoredRow, KvValue), WriteOutcome>> {
        // Its entries in these are worked out by functions, or looked for: nobody changes the row meanwhile.
        if self.table().indexes.iter().any(|i| i.computes() || !i.public) {
            return self.take(s, id, lock, wait);
        }
        let (version, suffix) = split_id(id)?;
        let key = self.table().row_key(suffix);
        let value = match self.kept(s, &key, version) {
            Some(value) => Some(value),
            None => {
                let latest = self.reader.at.seeing(See::Latest);
                self.kv().borrow_mut().get(&key, latest)?.filter(|v| v.version == version)
            }
        };
        match value {
            Some(value) => Ok(Ok((self.decoded(s, suffix, &value)?, value))),
            None => self.gone(s, &key, version, wait).map(Err),
        }
    }

    /// Locks a row, and gives it as it is then.
    pub fn lock(
        &self,
        s: &mut Session,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<(WriteOutcome, Option<StoredRow>)> {
        Ok(match self.take(s, id, lock, wait)? {
            Ok((row, _)) => (WriteOutcome::Done(id.clone()), Some(row)),
            Err(WriteOutcome::Updated(now)) if lock == RowLock::KeyShare => {
                self.lock_key(s, id, now, wait)?
            }
            Err(outcome) => (outcome, None),
        })
    }

    /// Locks the key of a row that others changed. While it has the key it was read with, it is still the row that was
    /// asked for, whatever they did to the rest of it.
    fn lock_key(
        &self,
        s: &mut Session,
        id: &RowId,
        mut now: RowId,
        wait: WaitPolicy,
    ) -> SqlResult<(WriteOutcome, Option<StoredRow>)> {
        let (version, suffix) = split_id(id)?;
        let read = self.reader.value(suffix)?.filter(|v| v.version == version);
        let whole = Reader { columns: None, ..self.reader.clone() };
        let read = match read {
            Some(value) => decode(s, &whole, suffix, &value)?,
            None => None,
        };
        let Some(read) = read else { return Ok((WriteOutcome::Updated(now), None)) };
        loop {
            match self.take(s, &now, RowLock::KeyShare, wait)? {
                Ok((row, _)) if self.table().keeps_identity(&read.row, &row.row) => {
                    return Ok((WriteOutcome::Done(id.clone()), Some(row)));
                }
                Ok(_) => return Ok((WriteOutcome::Updated(now), None)),
                Err(WriteOutcome::Updated(later)) => now = later,
                Err(outcome) => return Ok((outcome, None)),
            }
        }
    }

    /// The entries a row gets in the indexes that are written, in the place of a row that has those of `before`.
    fn entries_after(
        &self,
        s: &mut Session,
        suffix: (&[u8], u64),
        row: &Row,
        before: &Entries,
    ) -> SqlResult<Entries> {
        let (mut out, space) = (BTreeMap::new(), self.table().space);
        let is_there = |entry: &Entry| {
            before.get(&entry.key).is_some_and(|(_, there)| there.value == entry.value)
        };
        for index in self.table().indexes.iter().filter(|i| i.writes) {
            let named = match search::asks(index) {
                true => Some(index.entries_there(s, space, suffix, row)?),
                false => None,
            };
            let entries = match named.filter(|named| named.iter().all(is_there)) {
                Some(named) => named,
                None => new_entries(s, index, space, suffix, row)?,
            };
            for entry in entries {
                out.insert(entry.key.clone(), (index.oid, entry));
            }
        }
        Ok(out)
    }

    /// The entries a row has in the indexes that nobody has dropped.
    fn entries(&self, s: &mut Session, suffix: (&[u8], u64), row: &Row) -> SqlResult<Entries> {
        let mut out = BTreeMap::new();
        for index in &self.table().indexes {
            let space = self.table().space;
            let entries = if index.public || !index.computes() {
                index.entries_there(s, space, suffix, row)?
            } else {
                self.old_entries(s, index, suffix, row)?
            };
            for entry in entries {
                out.insert(entry.key.clone(), (index.oid, entry));
            }
        }
        Ok(out)
    }

    /// The entries a row has in an index that is being made, whose expressions may fail for the rows there were before it:
    /// that does not keep a row from being changed. Then they are looked for one by one, as a function that is not what it
    /// says may have given one before.
    fn old_entries(
        &self,
        s: &mut Session,
        index: &Index,
        suffix: (&[u8], u64),
        row: &Row,
    ) -> SqlResult<Vec<Entry>> {
        let (txn, space) = (s.txn(), self.table().space);
        txn.sub_begin(s)?;
        match index.entries_there(s, space, suffix, row) {
            Ok(entries) => {
                txn.sub_commit(s)?;
                return Ok(entries);
            }
            Err(error) if error.severity == Severity::Fatal => return Err(error),
            Err(error) => {
                txn.sub_abort(s)?;
                if stops(&error) {
                    return Err(error);
                }
            }
        }
        let latest = self.reader.at.seeing(See::Latest);
        let span = Span::prefix(space.part(index.part));
        let mut cursor = self.kv().borrow_mut().scan(span, latest, ScanOpts::default())?;
        let mut found = Vec::new();
        while let Some((key, value)) = cursor.next()? {
            s.check()?;
            if is_entry(&value.bytes) && entry_row(&key, &value.bytes)?.0 == suffix.0 {
                let value = value.bytes.to_vec();
                found.push(Entry { key, value, unique: index.unique, ordered: false });
            }
        }
        Ok(found)
    }

    /// The entries a row that is taken leaves behind. While a unique index is not read, two rows can have the same key:
    /// the entry is of the one it names, and the other row has none.
    fn left(&self, s: &mut Session, suffix: &[u8], row: &Row) -> SqlResult<Entries> {
        let mut out = self.entries(s, (suffix, 0), row)?;
        let latest = self.reader.at.seeing(See::Latest);
        for index in self.table().indexes.iter().filter(|i| i.unique && !i.public) {
            let of =
                |(_, (oid, entry)): &(&Vec<u8>, &(Oid, Entry))| *oid == index.oid && entry.unique;
            let keys: Vec<_> = out.iter().filter(of).map(|(key, _)| key.clone()).collect();
            for key in keys {
                let stored = self.kv().borrow_mut().get(&key, latest)?;
                let own = match &stored {
                    Some(value) => entry_row(&key, &value.bytes)?.0 == suffix,
                    None => false,
                };
                if !own {
                    out.remove(&key);
                }
            }
        }
        Ok(out)
    }

    fn remove_large(&self, plan: &mut Plan, old: &KvValue) -> SqlResult<()> {
        for external in self.table().format.externals(&old.bytes)? {
            large::remove(&mut plan.batch, self.table().space, external);
        }
        Ok(())
    }

    /// The row as it is, without taking it, or what happened to it.
    fn look(
        &self,
        s: &mut Session,
        id: &RowId,
    ) -> SqlResult<Result<(StoredRow, KvValue), WriteOutcome>> {
        let (version, suffix) = split_id(id)?;
        let latest = self.reader.at.seeing(See::Latest);
        let value = self.kv().borrow_mut().get(&self.table().row_key(suffix), latest)?;
        match value {
            Some(value) if value.version == version => {
                Ok(Ok((self.decoded(s, suffix, &value)?, value)))
            }
            value => self.reader.follow(suffix, value).map(Err),
        }
    }

    /// Changes a row and its entries.
    pub fn update(
        &self,
        s: &mut Session,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.change(s, id, row, (wait, false))
    }

    /// The same outside the transaction, which does not hold the row afterwards.
    pub fn update_in_place(
        &self,
        s: &mut Session,
        id: &RowId,
        row: &Row,
    ) -> SqlResult<WriteOutcome> {
        self.change(s, id, row, (WaitPolicy::Block, true))
    }

    fn change(
        &self,
        s: &mut Session,
        id: &RowId,
        row: &Row,
        (wait, apart): (WaitPolicy, bool),
    ) -> SqlResult<WriteOutcome> {
        let table = self.table().clone();
        table.check_order()?;
        let (version, suffix) = split_id(id)?;
        let number = next_number(s, self.kv(), table.space, Counter::Rows)?;
        self.count(1)?;
        let held = match apart {
            true => self.look(s, id)?,
            false => self.read(s, id, (RowLock::NoKeyUpdate, wait))?,
        };
        let held = match held {
            Ok(held) => held,
            Err(outcome) => return Ok(outcome),
        };
        let mut plan = Plan::at(&self.reader);
        (plan.batch.wait, plan.batch.apart) = (wait, apart);
        let new_suffix = self.plan_change(s, (version, suffix), &held, (row, number), &mut plan)?;
        let outcome = self.finish(s, plan, (suffix, &new_suffix))?;
        if !matches!(outcome, WriteOutcome::Done(_)) {
            return Ok(outcome);
        }
        let old = &held.0;
        let mut looked = Vec::new();
        for index in table.indexes.iter().filter(|i| unique::looks_now(i)) {
            // What was not against any row is still not.
            let count = index.info.key_columns;
            if !index.takes(s, &old.row)?
                || index.values(s, &old.row, count)? != index.values(s, row, count)?
            {
                looked.push(index.clone());
            }
        }
        Ok(self.against(s, &looked, row, Some(&new_suffix))?.unwrap_or(outcome))
    }

    /// Adds to a plan the writes of a row that changes, and gives its key.
    pub(super) fn plan_change(
        &self,
        s: &mut Session,
        (version, suffix): (Version, &[u8]),
        (old, stored): &(StoredRow, KvValue),
        (row, number): (&Row, u64),
        plan: &mut Plan,
    ) -> SqlResult<Vec<u8>> {
        let table = self.table().clone();
        let same = table.layout.key.iter().all(|k| old.row.get(k.attnum) == row.get(k.attnum));
        let new_suffix =
            if same { suffix.to_vec() } else { table.layout.encode(s, row, number)? };
        let encoded = self.encode(s, row, number)?;
        let lock = if table.keeps_identity(&old.row, row) {
            RowLock::NoKeyUpdate
        } else {
            RowLock::Update
        };
        let before = self.left(s, suffix, &old.row)?;
        let after = self.entries_after(s, (&new_suffix, number), row, &before)?;
        for (oid, entry) in after.values() {
            if let Some(index) = table.indexes.iter().find(|i| i.oid == *oid) {
                size::check(s, &table, index, row, entry, number)?;
            }
        }
        let gone: Vec<_> = before.keys().filter(|k| !after.contains_key(*k)).cloned().collect();
        let (mut added, mut changed) = (Vec::new(), Vec::new());
        for (key, (index, entry)) in after {
            match before.get(&key) {
                Some((_, old)) if old.value == entry.value => {}
                Some(_) => changed.push((key, entry.value)),
                None => added.push((index, entry)),
            }
        }
        // The first repeated key is told by the number of its index.
        added.sort_by_key(|(index, _)| *index);
        let expect = Expect::Version(version);
        let first = plan.batch.ops.len();
        if new_suffix == suffix {
            plan.batch.add(table.row_key(suffix), Some(encoded.bytes.clone()), expect);
        } else {
            let mut trail = vec![MOVED];
            trail.extend_from_slice(&new_suffix);
            plan.batch.add(table.row_key(suffix), Some(trail), expect);
            let after = added.split_off(added.partition_point(|(i, _)| *i < table.layout.owner));
            added.into_iter().for_each(|(index, entry)| plan.entry(index, entry));
            plan.owners.insert(plan.batch.ops.len(), table.layout.owner);
            let key = table.row_key(&new_suffix);
            plan.batch.add(key, Some(encoded.bytes.clone()), Expect::Absent);
            added = after;
        }
        plan.batch.ops[first].lock = lock;
        added.into_iter().for_each(|(index, entry)| plan.entry(index, entry));
        gone.into_iter().for_each(|key| plan.batch.delete(key));
        changed.into_iter().for_each(|(key, value)| plan.batch.put(key, value));
        self.remove_large(plan, stored)?;
        large_ops(&mut plan.batch, table.space, &encoded);
        Ok(new_suffix)
    }

    /// Removes a row and its entries.
    pub fn delete(&self, s: &mut Session, id: &RowId, wait: WaitPolicy) -> SqlResult<WriteOutcome> {
        self.remove(s, id, wait, None)
    }

    /// The same for one that goes to another partition: it leaves a trail that leads nowhere.
    pub fn move_away(
        &self,
        s: &mut Session,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.remove(s, id, wait, Some(vec![MOVED]))
    }

    fn remove(
        &self,
        s: &mut Session,
        id: &RowId,
        wait: WaitPolicy,
        trail: Option<Vec<u8>>,
    ) -> SqlResult<WriteOutcome> {
        let (version, suffix) = split_id(id)?;
        let held = match self.read(s, id, (RowLock::Update, wait))? {
            Ok(held) => held,
            Err(outcome) => return Ok(outcome),
        };
        let mut plan = Plan::at(&self.reader);
        plan.batch.wait = wait;
        self.plan_removal(s, (version, suffix), &held, trail, &mut plan)?;
        let outcome = self.finish(s, plan, (suffix, suffix))?;
        if matches!(outcome, WriteOutcome::Done(_)) {
            self.count(1)?;
        }
        Ok(outcome)
    }

    /// Adds to a plan the writes of a row that goes.
    pub(super) fn plan_removal(
        &self,
        s: &mut Session,
        (version, suffix): (Version, &[u8]),
        (old, stored): &(StoredRow, KvValue),
        trail: Option<Vec<u8>>,
        plan: &mut Plan,
    ) -> SqlResult<()> {
        plan.batch.add(self.table().row_key(suffix), trail, Expect::Version(version));
        for key in self.left(s, suffix, &old.row)?.into_keys() {
            plan.batch.delete(key);
        }
        self.remove_large(plan, stored)
    }

    fn finish(
        &self,
        s: &mut Session,
        plan: Plan,
        (suffix, new_suffix): (&[u8], &[u8]),
    ) -> SqlResult<WriteOutcome> {
        Ok(match self.run(s, plan)? {
            Ran::Done(version) => WriteOutcome::Done(row_id(version, new_suffix)),
            Ran::Duplicate { index, existing, .. } => WriteOutcome::Duplicate { index, existing },
            Ran::Changed { value, own } => self.lost(s, suffix, (value, own))?,
            Ran::Blocked => WriteOutcome::WouldBlock,
        })
    }
}

/// What came of a plan.
pub(super) enum Ran {
    Done(Version),
    Duplicate {
        /// The write that found it.
        op: usize,
        index: Oid,
        existing: Option<RowId>,
    },
    Changed {
        value: Option<KvValue>,
        own: bool,
    },
    /// Someone else holds one of its keys and it does not wait.
    Blocked,
}
