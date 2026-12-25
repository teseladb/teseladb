//! The tables of the session in memory. An index is an order worked out when it is read.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::columns::{BATCH_ROWS, ColumnBuilder, ColumnScan, RecordBatch, batch};
use teseladb_rel_core::ids::{pg_class, pg_index};
use teseladb_rel_core::pushed::{Call, Filter, GroupScan};
use teseladb_rel_core::relation::{ElementLayout, Relation, Storage};
use teseladb_rel_core::services::{
    Built, Change, Direction, Placement, RowId, RowLock, RowScan, SampleSpec, ScanKey, ScanSpec,
    StoredRow, TempFile, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, Store, states};

use crate::pushed::{groups, takes};
use crate::{ByColumns, Memory, Remote, Unserving};

#[derive(Clone)]
pub(crate) struct MemoryStore(pub Rc<Memory>);

/// How many rows came in each write of some together, for a test to count them. In a slot of the session.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WrittenTogether(pub Vec<usize>);

fn integer(of: &Datum) -> Option<i64> {
    match of {
        Datum::Int2(v) => Some((*v).into()),
        Datum::Int4(v) => Some((*v).into()),
        Datum::Int8(v) => Some(*v),
        _ => None,
    }
}

/// The order of two values of the same type, by number or by bytes, which is that of the scalar types and of the texts in
/// the collation `C`. The integers of different sizes have an order too, as in the family of their operators.
///
/// # Panics
/// If they are not of the same type.
pub fn compare(a: &Datum, b: &Datum) -> Ordering {
    if let (Some(a), Some(b)) = (integer(a), integer(b)) {
        return a.cmp(&b);
    }
    match (a, b) {
        (Datum::Bool(a), Datum::Bool(b)) => a.cmp(b),
        (Datum::Char(a), Datum::Char(b)) => a.cmp(b),
        (Datum::Oid(a), Datum::Oid(b)) => a.cmp(b),
        (Datum::Float4(a), Datum::Float4(b)) => a.total_cmp(b),
        (Datum::Float8(a), Datum::Float8(b)) => a.total_cmp(b),
        (Datum::Bytes(a), Datum::Bytes(b)) => a.cmp(b),
        _ => panic!("{a:?} and {b:?} are not of the same type"),
    }
}

/// The same with the nulls at the end.
pub(crate) fn compare_opt(a: Option<&Datum>, b: Option<&Datum>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => compare(a, b),
        (a, b) => a.is_none().cmp(&b.is_none()),
    }
}

/// Whether a value meets a condition of a B-tree: the strategies are `<`, `<=`, `=`, `>=` and `>`.
fn meets(value: Option<&Datum>, key: &ScanKey) -> SqlResult<bool> {
    let Some(argument) = &key.argument else { return Ok(value.is_none() == (key.strategy == 0)) };
    let Some(value) = value else { return Ok(false) };
    let test = |argument: &Datum| {
        let order = compare(value, argument);
        match key.strategy {
            1 => Ok(order.is_lt()),
            2 => Ok(order.is_le()),
            3 => Ok(order.is_eq()),
            4 => Ok(order.is_ge()),
            5 => Ok(order.is_gt()),
            n => Err(SqlError::internal(format!("the store in memory has no strategy {n}"))),
        }
    };
    if !key.any_of {
        return test(argument);
    }
    let layout = ElementLayout::builtin(key.subtype)
        .ok_or_else(|| SqlError::internal("no layout for the array of a condition"))?;
    Array::from_datum(argument, layout)?
        .values
        .iter()
        .flatten()
        .try_fold(false, |any, a| Ok(any || test(a)?))
}

fn id_of(id: &RowId) -> SqlResult<u64> {
    id.row()
        .try_into()
        .map(u64::from_be_bytes)
        .map_err(|_| SqlError::internal("the identifier of a row is of another store"))
}

/// Where the rows of a relation are: its `relfilenode`, or its identifier if the catalogs say none.
fn place(rel: &Relation) -> Oid {
    let place = rel.row.oid(pg_class::RELFILENODE).unwrap_or_default();
    if place.is_valid() { place } else { rel.oid }
}

/// A row with the columns that came after it was written.
fn whole(rel: &Relation, mut row: Row) -> Row {
    let had = row.0.len();
    row.0.extend(rel.desc.attributes.iter().skip(had).map(|a| a.missing.clone()));
    row
}

fn row_id(id: u64) -> RowId {
    RowId(Rc::from(id.to_be_bytes()))
}

/// The scan is worked out when it starts, so a statement does not see what it writes.
struct Scan {
    store: MemoryStore,
    rel: Rc<Relation>,
    spec: ScanSpec,
    /// The filter of the rows it gives and which part of them they are.
    taken: Option<(Filter, (u32, u32))>,
    rows: Vec<StoredRow>,
    /// The place of the row given last, from 1; one past the end when there were no more.
    at: usize,
}

impl RowScan for Scan {
    fn next(&mut self, _: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        self.at = if direction == self.spec.direction {
            (self.at + 1).min(self.rows.len() + 1)
        } else {
            self.at.saturating_sub(1)
        };
        Ok(self.at.checked_sub(1).and_then(|i| self.rows.get(i)).cloned())
    }

    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        self.spec.keys = keys.unwrap_or_else(|| std::mem::take(&mut self.spec.keys));
        self.at = 0;
        self.rows = match &self.taken {
            None => self.store.read(s, &self.rel, &self.spec)?,
            Some((filter, part)) => {
                self.store.taken(s, &self.rel, &self.spec, Some(filter), *part)?
            }
        };
        Ok(())
    }
}

/// The rows of a scan, given in batches.
struct Batches {
    rows: Vec<StoredRow>,
    at: usize,
    columns: Vec<(i16, Storage)>,
}

impl ColumnScan for Batches {
    fn next(&mut self, _: &mut Session) -> SqlResult<Option<RecordBatch>> {
        let rows = &self.rows[self.at..];
        let rows = &rows[..rows.len().min(BATCH_ROWS)];
        if rows.is_empty() {
            return Ok(None);
        }
        self.at += rows.len();
        let mut columns = Vec::with_capacity(self.columns.len());
        for (number, storage) in &self.columns {
            let mut builder = ColumnBuilder::new(*storage, false);
            rows.iter().try_for_each(|row| builder.push(row.row.get(*number)))?;
            columns.push(builder.finish());
        }
        batch(columns, rows.len()).map(Some)
    }
}

impl MemoryStore {
    /// The rows of a part of a scan that a filter takes.
    fn taken(
        &self,
        s: &mut Session,
        rel: &Relation,
        spec: &ScanSpec,
        filter: Option<&Filter>,
        (at, of): (u32, u32),
    ) -> SqlResult<Vec<StoredRow>> {
        let whole = self.read(s, rel, &ScanSpec { columns: None, ..spec.clone() })?;
        let rows = self.read(s, rel, spec)?;
        let is_taken = |row: &StoredRow| filter.is_none_or(|filter| takes(filter, &row.row));
        let numbered = (0..of).cycle().zip(whole.iter().zip(rows));
        let taken = numbered.filter(|(n, (whole, _))| *n == at && is_taken(whole));
        Ok(taken.map(|(_, (_, row))| row).collect())
    }

    /// A row of a table. Each write of a row leaves it in another place.
    fn stored(&self, rel: &Relation, id: u64, row: Row) -> StoredRow {
        let at = self.0.data.borrow().moved.get(&(place(rel), id)).copied().unwrap_or(id);
        StoredRow { id: row_id(id), row, xmin: 2, ctid: ((at / 100) as u32, (at % 100) as u16 + 1) }
    }

    fn read(&self, s: &mut Session, rel: &Relation, spec: &ScanSpec) -> SqlResult<Vec<StoredRow>> {
        let heap = self.0.data.borrow().tables.get(&place(rel)).cloned().unwrap_or_default();
        let (columns, options) = match spec.index {
            Some(index) => {
                let index = s.relation(index)?;
                let info = index
                    .index
                    .clone()
                    .ok_or_else(|| SqlError::internal(format!("{} is not an index", index.name)))?;
                (info.columns.clone(), info.options.clone())
            }
            None => (rel.primary_key.clone(), vec![]),
        };
        let mut rows = Vec::new();
        for (id, row) in heap.iter() {
            let row = whole(rel, row.clone());
            let mut wanted = true;
            for key in &spec.keys {
                let column = columns
                    .get(key.column as usize - 1)
                    .ok_or_else(|| SqlError::internal("a condition on no column"))?;
                // The double does not work out the expressions of an index: its rows are in the order they were written.
                let is_unknown = *column == 0 && key.argument.is_none();
                wanted = wanted && (is_unknown || meets(row.get(*column), key)?);
            }
            if wanted {
                rows.push((*id, row));
            }
        }
        rows.sort_by(|(_, a), (_, b)| {
            let order = |(i, c): (usize, &i16)| {
                let (a, b) = (a.get(*c), b.get(*c));
                let option = options.get(i).copied().unwrap_or(0);
                let order = compare_opt(a, b);
                // The nulls have their own option: they do not turn with the order.
                let turned = if a.is_none() || b.is_none() { option & 2 } else { option & 1 };
                if turned != 0 { order.reverse() } else { order }
            };
            columns.iter().enumerate().map(order).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
        });
        if spec.direction == Direction::Backward {
            rows.reverse();
        }
        let project = |row: Row| match &spec.columns {
            Some(wanted) => Row(row
                .0
                .into_iter()
                .enumerate()
                .map(|(i, v)| v.filter(|_| wanted.contains(&(i as i16 + 1))))
                .collect()),
            None => row,
        };
        let mut rows: Vec<_> =
            rows.into_iter().map(|(id, row)| self.stored(rel, id, project(row))).collect();
        if let Some(index) = spec.index.filter(|_| spec.index_only) {
            // The write of an entry of an index is not that of its row.
            for row in &mut rows {
                let write = u128::from(index.0).to_be_bytes();
                row.id = RowId(write.iter().chain(row.id.row()).copied().collect());
            }
        }
        Ok(rows)
    }

    /// The unique index and the row that a row would repeat. `later` is an index that is checked after the row is written;
    /// without it, only those that are checked at once are looked at.
    fn duplicate(
        &self,
        s: &mut Session,
        rel: &Relation,
        row: &Row,
        (except, later): (Option<u64>, Option<Oid>),
    ) -> SqlResult<Option<(Oid, RowId)>> {
        for index in &rel.indexes {
            let index = s.relation(*index)?;
            let Some(info) = index.index.as_ref().filter(|i| i.unique) else { continue };
            let is_wanted = match later {
                Some(later) => later == index.oid,
                None => info.row.bool(pg_index::INDIMMEDIATE)?,
            };
            if !is_wanted {
                continue;
            }
            let key: Vec<_> =
                info.columns[..info.key_columns].iter().map(|c| row.get(*c)).collect();
            if key.contains(&None) {
                continue;
            }
            let data = self.0.data.borrow();
            let Some(heap) = data.tables.get(&place(rel)) else { continue };
            let same =
                |other: &Row| info.columns.iter().zip(&key).all(|(c, k)| other.get(*c) == *k);
            if let Some((id, _)) =
                heap.iter().find(|(id, other)| Some(**id) != except && same(other))
            {
                return Ok(Some((index.oid, row_id(*id))));
            }
        }
        Ok(None)
    }
}

/// A temporary file. The number of bytes ever written to them is in the kit.
struct Temp {
    bytes: Vec<u8>,
    memory: Rc<Memory>,
}

impl TempFile for Temp {
    fn append(&mut self, _: &mut Session, bytes: &[u8]) -> SqlResult<u64> {
        let from = self.bytes.len() as u64;
        self.bytes.extend_from_slice(bytes);
        self.memory.temp_bytes.set(self.memory.temp_bytes.get() + bytes.len() as u64);
        Ok(from)
    }

    fn read(&mut self, _: &mut Session, from: u64, into: &mut [u8]) -> SqlResult<()> {
        let from = from as usize;
        let bytes = self.bytes.get(from..from + into.len());
        into.copy_from_slice(
            bytes.ok_or_else(|| SqlError::internal("a read past the end of a temporary file"))?,
        );
        Ok(())
    }
}

impl Store for MemoryStore {
    fn temp_file(&self, _: &mut Session) -> SqlResult<Box<dyn TempFile>> {
        Ok(Box::new(Temp { bytes: Vec::new(), memory: self.0.clone() }))
    }

    fn scan(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: ScanSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        let rows = self.read(s, rel, &spec)?;
        Ok(Box::new(Scan { store: self.clone(), rel: rel.clone(), spec, taken: None, rows, at: 0 }))
    }

    fn scan_columns(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        columns: &[i16],
        (at, of): (u32, u32),
    ) -> SqlResult<Option<Box<dyn ColumnScan>>> {
        if !s.slot::<ByColumns>().0 {
            return Ok(None);
        }
        let mut number = 0;
        let mut rows = self.read(s, rel, &ScanSpec::default())?;
        rows.retain(|_| {
            number += 1;
            (number - 1) % of == at
        });
        let mut kinds = Vec::with_capacity(columns.len());
        for column in columns {
            let of = rel.desc.attributes[*column as usize - 1].type_oid;
            kinds.push((*column, s.type_info(of)?.layout.storage));
        }
        Ok(Some(Box::new(Batches { rows, at: 0, columns: kinds })))
    }

    fn scan_filtered(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: &ScanSpec,
        filter: &Filter,
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        let remote = s.slot::<Remote>();
        if !remote.on {
            return Ok(None);
        }
        remote.filters += 1;
        let rows = self.taken(s, rel, spec, Some(filter), part)?;
        let (store, rel, spec) = (self.clone(), rel.clone(), spec.clone());
        Ok(Some(Box::new(Scan {
            store,
            rel,
            spec,
            taken: Some((filter.clone(), part)),
            rows,
            at: 0,
        })))
    }

    fn scan_groups(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        filter: Option<&Filter>,
        by: &[i16],
        calls: &[Call],
        part: (u32, u32),
    ) -> SqlResult<Option<Box<dyn GroupScan>>> {
        let remote = s.slot::<Remote>();
        if !remote.on {
            return Ok(None);
        }
        remote.groups += 1;
        let rows = self.taken(s, rel, &ScanSpec::default(), filter, part)?;
        groups(&rows, by, calls).map(Some)
    }

    fn fetch_keys(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        keys: &[Vec<Datum>],
        columns: Option<&[i16]>,
    ) -> SqlResult<Option<Vec<Option<StoredRow>>>> {
        let remote = s.slot::<Remote>();
        if !remote.on || rel.primary_key.is_empty() {
            return Ok(None);
        }
        remote.keys.push(keys.len());
        let spec = ScanSpec { columns: columns.map(<[i16]>::to_vec), ..ScanSpec::default() };
        // In the order of the table, as those with only the columns asked for.
        let whole = self.read(s, rel, &ScanSpec::default())?;
        let rows = self.read(s, rel, &spec)?;
        let is = |row: &Row, key: &[Datum]| {
            rel.primary_key.iter().zip(key).all(|(c, k)| row.get(*c) == Some(k))
        };
        let place = |key: &Vec<Datum>| whole.iter().position(|row| is(&row.row, key));
        Ok(Some(keys.iter().map(|key| place(key).map(|at| rows[at].clone())).collect()))
    }

    /// About as many rows of each hundred as the first argument says, chosen one by one whatever the method is.
    fn sample(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        _: Oid,
        spec: &SampleSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        let percent = match spec.args.first() {
            Some(Some(value)) => f64::from(value.as_f32()?),
            _ => return Err(SqlError::internal("a sample without its percentage")),
        };
        let read = ScanSpec { columns: spec.columns.clone(), ..ScanSpec::default() };
        let mut rows = self.read(s, rel, &read)?;
        rows.retain(|row| {
            let seed = u64::from(spec.seed).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mixed = row.id.0.iter().fold(seed, |h, b| {
                (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3).rotate_left(29)
            });
            ((mixed >> 16) % 10_000) as f64 / 100.0 < percent
        });
        let (store, rel) = (self.clone(), rel.clone());
        Ok(Box::new(Scan { store, rel, spec: read, taken: None, rows, at: 0 }))
    }

    fn fetch(
        &self,
        _: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        let id = id_of(id)?;
        let row = self.0.data.borrow().tables.get(&place(rel)).and_then(|t| t.get(&id)).cloned();
        Ok(row.map(|r| self.stored(rel, id, whole(rel, r))))
    }

    fn fetch_latest(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        self.fetch(s, rel, id)
    }

    fn insert(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        row: &Row,
        arbiters: Option<&[Oid]>,
    ) -> SqlResult<WriteOutcome> {
        // The arbiters are looked at first, as in the store.
        for arbiter in arbiters.unwrap_or_default() {
            if let Some((index, existing)) = self.duplicate(s, rel, row, (None, Some(*arbiter)))? {
                return Ok(WriteOutcome::Duplicate { index, existing: Some(existing) });
            }
        }
        if let Some((index, existing)) = self.duplicate(s, rel, row, (None, None))? {
            return Ok(WriteOutcome::Duplicate { index, existing: Some(existing) });
        }
        Ok(WriteOutcome::Done(row_id(self.0.push(place(rel), row.clone()))))
    }

    fn insert_all(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        rows: &[Row],
    ) -> SqlResult<Result<Vec<RowId>, (usize, WriteOutcome)>> {
        s.slot::<WrittenTogether>().0.push(rows.len());
        let mut ids = Vec::with_capacity(rows.len());
        for (at, row) in rows.iter().enumerate() {
            match self.insert(s, rel, row, None)? {
                WriteOutcome::Done(id) => ids.push(id),
                outcome => return Ok(Err((at, outcome))),
            }
        }
        Ok(Ok(ids))
    }

    fn holders(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        rows: &[Row],
        indexes: &[Oid],
    ) -> SqlResult<Option<Vec<Option<RowId>>>> {
        let mut holders = Vec::with_capacity(rows.len());
        for row in rows {
            let mut holder = None;
            for index in indexes {
                let found = self.duplicate(s, rel, row, (None, Some(*index)))?;
                holder = holder.or(found.map(|(_, id)| id));
            }
            holders.push(holder);
        }
        Ok(Some(holders))
    }

    fn change_all(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        changes: &[Change],
    ) -> SqlResult<Option<Vec<RowId>>> {
        // Which rows can be together is known by trying it over the rows as they are.
        let before = self.0.data.borrow().clone();
        let mut ids = Vec::with_capacity(changes.len());
        for change in changes {
            let outcome = match change {
                Change::Insert(row) => self.insert(s, rel, row, None)?,
                Change::Update(id, row) => self.update(s, rel, id, row, WaitPolicy::Block)?,
                Change::Delete(id) => self.delete(s, rel, id, WaitPolicy::Block)?,
            };
            let WriteOutcome::Done(id) = outcome else {
                *self.0.data.borrow_mut() = before;
                return Ok(None);
            };
            ids.push(id);
        }
        s.slot::<WrittenTogether>().0.push(changes.len());
        Ok(Some(ids))
    }

    fn update(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
        _: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        let at = id_of(id)?;
        if let Some((index, existing)) = self.duplicate(s, rel, row, (Some(at), None))? {
            return Ok(WriteOutcome::Duplicate { index, existing: Some(existing) });
        }
        let mut data = self.0.data.borrow_mut();
        let Some(old) = data.tables.get_mut(&place(rel)).and_then(|t| Rc::make_mut(t).get_mut(&at))
        else {
            return Ok(WriteOutcome::Deleted);
        };
        *old = row.clone();
        data.next_row += 1;
        let now = data.next_row;
        data.moved.insert((place(rel), at), now);
        Ok(WriteOutcome::Done(id.clone()))
    }

    fn delete(
        &self,
        _: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        _: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        let at = id_of(id)?;
        let mut data = self.0.data.borrow_mut();
        let old = data.tables.get_mut(&place(rel)).and_then(|t| Rc::make_mut(t).remove(&at));
        Ok(if old.is_some() { WriteOutcome::Done(id.clone()) } else { WriteOutcome::Deleted })
    }

    fn lock(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        _: RowLock,
        _: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        Ok(if self.fetch(s, rel, id)?.is_some() {
            WriteOutcome::Done(id.clone())
        } else {
            WriteOutcome::Deleted
        })
    }

    fn create(&self, _: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.0.data.borrow_mut().tables.entry(place(rel)).or_default();
        Ok(())
    }

    fn drop(&self, _: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.0.data.borrow_mut().tables.remove(&place(rel));
        Ok(())
    }

    fn truncate(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        // The rows stay in their old place until the transaction ends, for whoever reads them through another row.
        // The new place is not the identifier of a relation, which the first ones are.
        let mut data = self.0.data.borrow_mut();
        let new = (0..u32::MAX).rev().map(Oid).find(|o| !data.tables.contains_key(o));
        let new = new.ok_or_else(|| SqlError::internal("the store in memory is full"))?;
        data.tables.insert(new, Rc::default());
        drop(data);
        let row = rel.row.with(pg_class::RELFILENODE, Some(new.into()));
        s.catalog().update(s, pg_class::RELATION_RELATION_ID, row)
    }

    fn build_index(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        index: &Rc<Relation>,
    ) -> SqlResult<Option<Built>> {
        let Some(info) = &index.index else { return Ok(None) };
        let rows = self.read(s, rel, &ScanSpec::default())?;
        let count = rows.len() as u64;
        // How many rows a partial index takes is not known here.
        let whole = info.row.get(pg_index::INDPRED).is_none();
        let built = whole.then_some(Built { table: count, index: count });
        if !info.unique {
            return Ok(built);
        }
        let mut seen: Vec<Vec<Datum>> = Vec::new();
        for stored in rows {
            let columns = &info.columns[..info.key_columns];
            let key: Option<Vec<_>> = columns.iter().map(|c| stored.row.get(*c).cloned()).collect();
            let Some(key) = key else { continue };
            if !seen.contains(&key) {
                seen.push(key);
                continue;
            }
            let (mut names, mut values) = (Vec::new(), Vec::new());
            for (number, value) in columns.iter().zip(key) {
                let Some(column) = rel.desc.attribute(*number) else { continue };
                names.push(column.name.to_string());
                let output = s.type_info(column.type_oid)?.io[1];
                let text = s.call(output, Oid::INVALID, &[Some(value)])?;
                values.push(text.map(|t| t.as_str().map(str::to_owned)).transpose()?);
            }
            let values: Vec<_> = values.into_iter().flatten().collect();
            let detail =
                format!("Key ({})=({}) is duplicated.", names.join(", "), values.join(", "));
            let text = format!("could not create unique index \"{}\"", index.name);
            return Err(SqlError::new(states::UNIQUE_VIOLATION, text).detail(detail));
        }
        Ok(built)
    }

    fn check_unique(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        index: Oid,
        id: &RowId,
    ) -> SqlResult<Option<RowId>> {
        let Some(row) = self.fetch(s, rel, id)? else { return Ok(None) };
        let found = self.duplicate(s, rel, &row.row, (Some(id_of(id)?), Some(index)))?;
        Ok(found.map(|(_, other)| other))
    }

    fn index_serves(&self, s: &mut Session, index: &Rc<Relation>) -> SqlResult<bool> {
        Ok(!s.slot::<Unserving>().0.contains(&index.oid))
    }

    fn placement(&self, _: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        let data = self.0.data.borrow();
        let rows = data.tables.get(&place(rel)).map_or(0, |t| t.len());
        let bytes = data.sizes.get(&rel.oid).copied().unwrap_or(rows as u64 * 100);
        let leaders = data.leaders.get(&rel.oid).cloned().unwrap_or_else(|| vec![1]);
        Ok(Placement { leaders, here: 0, rows: rows as f64, bytes })
    }
}
