//! Changing rows, together with their entries in the indexes.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::row::Head;
use teseladb_rel_core::services::{RowId, RowLock, StoredRow, WaitPolicy, WriteOutcome};
use teseladb_rel_core::{Oid, Row, Session, Severity, SqlError, SqlResult, states};

use super::{Counter, Reader, count_change, decode, forwarded, next_number, row_id, split_id};
use crate::index::{size, tree, unique};
use crate::kv::{
    Expect, KvHandle, KvValue, KvWrite, LockOutcome, ScanOpts, See, Span, Version, WriteBatch,
};
use crate::large;
use crate::row::Encoded;
use crate::table::{Entry, Index, MOVED, Table, entry_row, is_entry};

/// What changes the rows of a table for a statement.
pub struct Writer {
    /// The table, at the moment of the statement.
    pub reader: Reader,
    /// The transaction.
    pub xid: u64,
}

/// A batch in which each write knows whose it is.
#[derive(Default)]
struct Plan {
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
fn stops(error: &SqlError) -> bool {
    ["40", "53", "57"].iter().any(|class| error.code.as_str().starts_with(class))
}

fn serialization() -> SqlError {
    SqlError::new(states::T_R_SERIALIZATION_FAILURE, "could not serialize access to a row")
}

impl Plan {
    fn at(reader: &Reader) -> Plan {
        let batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
        Plan { batch, owners: BTreeMap::new() }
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
    fn table(&self) -> &Rc<Table> {
        &self.reader.table
    }

    fn kv(&self) -> &KvHandle {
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

    fn put(&self, s: &mut Session, row: &Row, first: &[Oid]) -> SqlResult<WriteOutcome> {
        let table = self.table().clone();
        table.check_order()?;
        let number = next_number(s, self.kv(), table.space, Counter::Rows)?;
        count_change(s, self.kv(), table.space)?;
        let suffix = table.layout.encode(s, row, number)?;
        let encoded = self.encode(s, row, number)?;
        let mut plan = Plan::at(&self.reader);
        let mut entries = Vec::new();
        for index in self.indexes(first).iter().filter(|i| i.writes) {
            for entry in new_entries(s, index, table.space, (&suffix, number), row)? {
                size::check(s, &table, index, row, &entry, number)?;
                entries.push((index.oid, entry));
            }
        }
        let (before, after): (Vec<_>, Vec<_>) = if first.contains(&table.layout.owner) {
            (Vec::new(), entries)
        } else {
            entries.into_iter().partition(|(index, _)| first.contains(index))
        };
        before.into_iter().for_each(|(index, entry)| plan.entry(index, entry));
        plan.owners.insert(plan.batch.ops.len(), table.layout.owner);
        plan.batch.add(table.row_key(&suffix), Some(encoded.bytes.clone()), Expect::Absent);
        after.into_iter().for_each(|(index, entry)| plan.entry(index, entry));
        large_ops(&mut plan.batch, table.space, &encoded);
        match self.run(plan)? {
            Ran::Done(version) => Ok(WriteOutcome::Done(row_id(version, &suffix))),
            Ran::Duplicate { index, existing } => Ok(WriteOutcome::Duplicate { index, existing }),
            Ran::Changed { .. } => Err(serialization()),
            Ran::Blocked => Ok(WriteOutcome::WouldBlock),
        }
    }

    /// Makes the writes of a plan. What a row that moved left at a key does not count as a row.
    fn run(&self, mut plan: Plan) -> SqlResult<Ran> {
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
                    let existing = self.existing(index, key, &value)?;
                    return Ok(Ran::Duplicate { index, existing });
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
    fn existing(&self, index: Oid, key: &[u8], value: &KvValue) -> SqlResult<Option<RowId>> {
        let table = self.table();
        if index == table.layout.owner {
            let suffix = &key[table.row_key(&[]).len()..];
            return Ok(Some(row_id(value.version, suffix)));
        }
        let (suffix, _) = entry_row(key, &value.bytes)?;
        let row = self.reader.seeing(See::Latest).value(suffix)?;
        Ok(row.map(|r| row_id(r.version, suffix)))
    }

    /// What happened to a row whose version is no longer the one of its identifier.
    fn lost(&self, suffix: &[u8], value: Option<KvValue>, own: bool) -> SqlResult<WriteOutcome> {
        if own {
            return Ok(WriteOutcome::SelfModified);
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
        let same = |v: &KvValue| v.version == version;
        // A row that has already changed is not locked: it would hold others for nothing.
        let before = self.kv().borrow_mut().get(&key, latest)?;
        if before.as_ref().is_some_and(same) {
            let keys = std::slice::from_ref(&key);
            let locked = self.kv().borrow_mut().lock(keys, latest, lock, wait)?;
            if locked.contains(&LockOutcome::Blocked) {
                return Ok(Err(WriteOutcome::WouldBlock));
            }
            let value = self.kv().borrow_mut().get(&key, latest)?;
            if let Some(value) = value.filter(same) {
                let reader = Reader { at: latest, columns: None, ..self.reader.clone() };
                let row = decode(s, &reader, suffix, &value)?.ok_or_else(serialization)?;
                return Ok(Ok((row, value)));
            }
        }
        // A write that expects the version it had is refused, and says who made the last one.
        let mut probe = WriteBatch { at: self.reader.at, wait, ..WriteBatch::default() };
        probe.add(key, None, Expect::Version(version));
        probe.ops[0].lock = RowLock::KeyShare;
        let refused = self.kv().borrow_mut().write(probe)?;
        match refused {
            KvWrite::Changed { value, own, .. } => self.lost(suffix, value, own).map(Err),
            KvWrite::Blocked { .. } => Ok(Err(WriteOutcome::WouldBlock)),
            _ => Err(serialization()),
        }
    }

    /// Locks a row.
    pub fn lock(
        &self,
        s: &mut Session,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        Ok(match self.take(s, id, lock, wait)? {
            Ok(_) => WriteOutcome::Done(id.clone()),
            Err(WriteOutcome::Updated(now)) if lock == RowLock::KeyShare => {
                self.lock_key(s, id, now, wait)?
            }
            Err(outcome) => outcome,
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
    ) -> SqlResult<WriteOutcome> {
        let (version, suffix) = split_id(id)?;
        let read = self.reader.value(suffix)?.filter(|v| v.version == version);
        let whole = Reader { columns: None, ..self.reader.clone() };
        let read = match read {
            Some(value) => decode(s, &whole, suffix, &value)?,
            None => None,
        };
        let Some(read) = read else { return Ok(WriteOutcome::Updated(now)) };
        loop {
            match self.take(s, &now, RowLock::KeyShare, wait)? {
                Ok((row, _)) if self.table().keeps_identity(&read.row, &row.row) => {
                    return Ok(WriteOutcome::Done(id.clone()));
                }
                Ok(_) => return Ok(WriteOutcome::Updated(now)),
                Err(WriteOutcome::Updated(later)) => now = later,
                Err(outcome) => return Ok(outcome),
            }
        }
    }

    /// The entries a row has in the indexes that nobody has dropped.
    fn entries(
        &self,
        s: &mut Session,
        suffix: (&[u8], u64),
        row: &Row,
        writes_only: bool,
    ) -> SqlResult<BTreeMap<Vec<u8>, (Oid, Entry)>> {
        let mut out = BTreeMap::new();
        for index in self.table().indexes.iter().filter(|i| i.writes || !writes_only) {
            let space = self.table().space;
            let entries = if writes_only {
                new_entries(s, index, space, suffix, row)?
            } else if index.public || !index.computes() {
                index.entries(s, space, suffix, row)?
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
        match index.entries(s, space, suffix, row) {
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
    fn left(
        &self,
        s: &mut Session,
        suffix: &[u8],
        row: &Row,
    ) -> SqlResult<BTreeMap<Vec<u8>, (Oid, Entry)>> {
        let mut out = self.entries(s, (suffix, 0), row, false)?;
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

    /// Changes a row and its entries.
    pub fn update(
        &self,
        s: &mut Session,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        let table = self.table().clone();
        table.check_order()?;
        let (version, suffix) = split_id(id)?;
        let number = next_number(s, self.kv(), table.space, Counter::Rows)?;
        count_change(s, self.kv(), table.space)?;
        let (old, stored) = match self.take(s, id, RowLock::NoKeyUpdate, wait)? {
            Ok(taken) => taken,
            Err(outcome) => return Ok(outcome),
        };
        let same = table.layout.key.iter().all(|k| old.row.get(k.attnum) == row.get(k.attnum));
        let new_suffix =
            if same { suffix.to_vec() } else { table.layout.encode(s, row, number)? };
        let encoded = self.encode(s, row, number)?;
        let mut plan = Plan::at(&self.reader);
        let lock = if table.keeps_identity(&old.row, row) {
            RowLock::NoKeyUpdate
        } else {
            RowLock::Update
        };
        let expect = Expect::Version(version);
        if new_suffix == suffix {
            plan.batch.add(table.row_key(suffix), Some(encoded.bytes.clone()), expect);
        } else {
            let mut trail = vec![MOVED];
            trail.extend_from_slice(&new_suffix);
            plan.batch.add(table.row_key(suffix), Some(trail), expect);
            plan.owners.insert(plan.batch.ops.len(), table.layout.owner);
            let key = table.row_key(&new_suffix);
            plan.batch.add(key, Some(encoded.bytes.clone()), Expect::Absent);
        }
        plan.batch.ops[0].lock = lock;
        plan.batch.wait = wait;
        let before = self.left(s, suffix, &old.row)?;
        let after = self.entries(s, (&new_suffix, number), row, true)?;
        for (oid, entry) in after.values() {
            if let Some(index) = table.indexes.iter().find(|i| i.oid == *oid) {
                size::check(s, &table, index, row, entry, number)?;
            }
        }
        for key in before.keys().filter(|k| !after.contains_key(*k)) {
            plan.batch.delete(key.clone());
        }
        for (key, (index, entry)) in after {
            match before.get(&key) {
                Some((_, old)) if old.value == entry.value => {}
                Some(_) => plan.batch.put(key, entry.value),
                None => plan.entry(index, entry),
            }
        }
        self.remove_large(&mut plan, &stored)?;
        large_ops(&mut plan.batch, table.space, &encoded);
        let outcome = self.finish(plan, suffix, &new_suffix)?;
        if !matches!(outcome, WriteOutcome::Done(_)) {
            return Ok(outcome);
        }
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
        let (old, stored) = match self.take(s, id, RowLock::Update, wait)? {
            Ok(taken) => taken,
            Err(outcome) => return Ok(outcome),
        };
        let mut plan = Plan::at(&self.reader);
        plan.batch.wait = wait;
        plan.batch.add(self.table().row_key(suffix), trail, Expect::Version(version));
        for key in self.left(s, suffix, &old.row)?.into_keys() {
            plan.batch.delete(key);
        }
        self.remove_large(&mut plan, &stored)?;
        let outcome = self.finish(plan, suffix, suffix)?;
        if matches!(outcome, WriteOutcome::Done(_)) {
            count_change(s, self.kv(), self.table().space)?;
        }
        Ok(outcome)
    }

    fn finish(&self, plan: Plan, suffix: &[u8], new_suffix: &[u8]) -> SqlResult<WriteOutcome> {
        Ok(match self.run(plan)? {
            Ran::Done(version) => WriteOutcome::Done(row_id(version, new_suffix)),
            Ran::Duplicate { index, existing } => WriteOutcome::Duplicate { index, existing },
            Ran::Changed { value, own } => self.lost(suffix, value, own)?,
            Ran::Blocked => WriteOutcome::WouldBlock,
        })
    }
}

/// What came of a plan.
enum Ran {
    Done(Version),
    Duplicate {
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
