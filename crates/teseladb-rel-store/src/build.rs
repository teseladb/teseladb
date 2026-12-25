//! Making indexes, laying a table out by its primary key, and leaving a table empty or without space.
//!
//! What a change leaves without use is written down in the same transaction, and [`crate::maintenance::free`] frees it
//! once it is committed: nothing is lost if the transaction is undone.

use std::rc::Rc;

use teseladb_keys::rel::row::{Head, RowView};
use teseladb_keys::rel::{COUNTERS, PART_LEN, TableSpace};
use teseladb_rel_catalog::acl::{AclResult, attribute_check, class_check};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::functions::{F_PG_GET_INDEXDEF_OID_INT4_BOOL, F_ROW_SECURITY_ACTIVE_OID};
use teseladb_rel_core::ids::{pg_am, pg_class, pg_index};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::services::{Built, Direction, Isolation};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::ACL_SELECT;
use teseladb_rel_nodes::typing::expr_type;

use crate::heap::{Counter, Reader, Writer, decode, large_ops, next_number};
use crate::index::{brin, distance, size, tree, unique};
use crate::key::KeyColumn;
use crate::kv::{Expect, KvSource, KvValue, KvWrite, ReadAt, ScanOpts, See, Span, WriteBatch};
use crate::large;
use crate::maintenance::{Garbage, note};
use crate::online::note_key;
use crate::row::External;
use crate::scan::walk::Walk;
use crate::store::RelStore;
use crate::table::{
    Index, KeyPart, Layout, Method, Table, entry_row, forget, is_system, serves, space_of,
    storage_of, version,
};

/// The writes that go together while a table is read whole.
const BATCH: usize = 512;
/// The first of the parts that hold the rows of a table laid out again. Each one is used once.
const REMADE: u32 = 0xFF00_0000;

fn latest(at: ReadAt) -> ReadAt {
    at.seeing(See::Latest)
}

/// Whether the user can read the columns of a key. Those an expression reads are not looked for: it takes the whole table.
fn can_read_key(s: &mut Session, index: &Index) -> SqlResult<bool> {
    let (table, user) = (s.relation(index.info.row.oid(pg_index::INDRELID)?)?, s.user);
    if table.row.bool(pg_class::RELROWSECURITY)? {
        let active = s.call(F_ROW_SECURITY_ACTIVE_OID, Oid::INVALID, &[Some(table.oid.into())])?;
        if active == Some(true.into()) {
            return Ok(false);
        }
    }
    if class_check(s, table.oid, user, ACL_SELECT)? == AclResult::Ok {
        return Ok(true);
    }
    for column in &index.info.columns[..index.info.key_columns] {
        let readable = *column != 0
            && attribute_check(s, table.oid, *column, user, ACL_SELECT)? == AclResult::Ok;
        if !readable {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The texts of the columns of an index and of some values of it, `(a, b)=(1, 2)`: `BuildIndexValueDescription` of the
/// reference. `None` when the user cannot read them.
pub fn describe(s: &mut Session, index: &Index, row: &Row) -> SqlResult<Option<String>> {
    if !can_read_key(s, index)? {
        return Ok(None);
    }
    let count = index.info.key_columns;
    let values = index.values(s, row, count)?;
    let mut expressions = index.expressions.iter();
    let (mut names, mut texts) = (Vec::new(), Vec::new());
    for (i, value) in values.iter().enumerate() {
        let attnum = index.info.columns[i];
        let table = s.relation(index.info.row.oid(pg_index::INDRELID)?)?;
        // The type of the column of the index can be that of what its class keeps, which is not that of the value.
        let (name, type_oid) = match table.desc.attribute(attnum) {
            Some(column) => (quote_identifier(s, &column.name), column.type_oid),
            None => {
                let missing = || SqlError::internal("too few entries in indexprs list");
                let expression = expressions.next().ok_or_else(missing)?;
                let place = Some((i as i32 + 1).into());
                let args = [Some(index.oid.into()), place, Some(true.into())];
                let name = s.call(F_PG_GET_INDEXDEF_OID_INT4_BOOL, Oid::INVALID, &args)?;
                let name = name.map_or(Ok(String::new()), |n| n.as_str().map(str::to_owned))?;
                (name, expr_type(s, expression)?)
            }
        };
        names.push(name);
        texts.push(match value {
            None => String::from("null"),
            Some(value) => {
                let output = s.type_info(type_oid)?.io[1];
                let text = s.call(output, Oid::INVALID, &[Some(value.clone())])?;
                text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))?
            }
        });
    }
    Ok(Some(format!("({})=({})", names.join(", "), texts.join(", "))))
}

/// The row that has the key that another one wanted in a unique index.
pub fn holder(
    s: &mut Session,
    reader: &Reader,
    index: &Index,
    wanted: &Row,
    value: &KvValue,
) -> SqlResult<Option<Row>> {
    let reader = Reader { columns: None, ..reader.seeing(See::Latest) };
    let row = if index.oid == reader.table.layout.owner {
        let suffix = reader.table.layout.encode(s, wanted, 0)?;
        decode(s, &reader, &suffix, value)?
    } else {
        reader.row(s, entry_row(&[], &value.bytes)?.0)?
    };
    Ok(row.map(|r| r.row))
}

/// An error with the names of a constraint, of its table and of the schema (`errtableconstraint`).
pub fn of_constraint(s: &mut Session, table: &Table, name: &str, error: SqlError) -> SqlError {
    let error = error.table(&*table.rel.name).constraint(name);
    match get_namespace_name(s, table.rel.namespace) {
        Ok(Some(schema)) => error.schema(schema),
        Ok(None) => error,
        Err(error) => error,
    }
}

/// The error of two rows with the same values in a unique index being made. It has the values of the first one, which can
/// be written in another way than those of the second.
pub fn duplicated(s: &mut Session, table: &Table, index: &Index, row: &Row) -> SqlError {
    let error = SqlError::new(
        states::UNIQUE_VIOLATION,
        format!("could not create unique index \"{}\"", index.rel.name),
    );
    let error = of_constraint(s, table, &index.rel.name, error);
    match describe(s, index, row) {
        Ok(Some(key)) => error.detail(format!("Key {key} is duplicated.")),
        Ok(None) => error.detail("Duplicate keys exist."),
        Err(error) => error,
    }
}

/// Every row of a table as it is now, one after another. Gives how many there were.
fn each_row(
    s: &mut Session,
    reader: &Reader,
    mut each: impl FnMut(&mut Session, &[u8], &[u8], Row, u64) -> SqlResult<()>,
) -> SqlResult<u64> {
    let mut read = 0;
    let reader = Reader { columns: None, ..reader.seeing(See::Latest) };
    let span = Span::prefix(reader.table.row_key(&[]));
    let mut walk = Walk::new(reader.kv.clone(), reader.at, vec![span], Direction::Forward, 0);
    while let Some((key, value)) = walk.next(Direction::Forward)? {
        s.check()?;
        let suffix = &key[PART_LEN..];
        if let Some(row) = decode(s, &reader, suffix, &value)? {
            read += 1;
            each(s, suffix, &value.bytes, row.row, row.xmin)?;
        }
    }
    Ok(read)
}

/// Writes of a statement that go by batches, with who to blame when a key is taken.
struct Bulk<'a> {
    reader: &'a Reader,
    batch: WriteBatch,
    /// The row and the index of each write that can find another.
    rows: Vec<Option<(Rc<Index>, Rc<Row>)>>,
}

impl<'a> Bulk<'a> {
    fn new(reader: &'a Reader) -> Bulk<'a> {
        let batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
        Bulk { reader, batch, rows: Vec::new() }
    }

    fn unique(&mut self, key: Vec<u8>, value: Vec<u8>, index: &Rc<Index>, row: &Rc<Row>) {
        self.rows.resize(self.batch.ops.len(), None);
        self.rows.push(Some((index.clone(), row.clone())));
        self.batch.add(key, Some(value), Expect::Absent);
    }

    fn flush(&mut self, s: &mut Session, least: usize) -> SqlResult<()> {
        if self.batch.ops.len() <= least {
            return Ok(());
        }
        let next = WriteBatch { at: self.reader.at, ..WriteBatch::default() };
        let batch = std::mem::replace(&mut self.batch, next);
        let mut rows = std::mem::take(&mut self.rows);
        // Two equal keys in one batch would be one write: they are found before it goes.
        let mut keys: Vec<(&[u8], usize)> =
            batch.ops.iter().enumerate().map(|(i, op)| (op.key.as_slice(), i)).collect();
        keys.sort_unstable();
        let same = keys.windows(2).find(|w| w[0].0 == w[1].0).map(|w| w[0].1);
        let (op, other) = match same {
            Some(op) => (op, None),
            None => {
                let written = self.reader.kv.borrow_mut().write(batch)?;
                match written {
                    KvWrite::Done(_) => return Ok(()),
                    KvWrite::Exists { op, value } => (op, Some(value)),
                    KvWrite::Changed { op, .. } | KvWrite::Blocked { op } => (op, None),
                }
            }
        };
        let Some((index, row)) = rows.get_mut(op).and_then(Option::take) else {
            return Err(SqlError::internal("a write of a table made again found another"));
        };
        let first = match other {
            Some(value) => holder(s, self.reader, &index, &row, &value)?,
            None => None,
        };
        Err(duplicated(s, &self.reader.table, &index, first.as_ref().unwrap_or(&row)))
    }
}

/// Removes every key of a span, in the transaction.
fn remove_span(s: &mut Session, reader: &Reader, span: Span) -> SqlResult<()> {
    let mut bulk = Bulk::new(reader);
    let mut cursor = reader.kv.borrow_mut().scan(span, latest(reader.at), ScanOpts::default())?;
    while let Some((key, _)) = cursor.next()? {
        bulk.batch.delete(key);
        bulk.flush(s, BATCH)?;
    }
    bulk.flush(s, 0)
}

/// Whether the rows of a table can be ordered by an index.
fn can_order(index: &Index) -> SqlResult<bool> {
    let row = &index.info.row;
    let flag = |column: i16| row.get(column).map_or(Ok(true), Datum::as_bool);
    Ok(index.info.primary
        && index.method == Method::Btree
        && flag(pg_index::INDIMMEDIATE)?
        && index.keys.iter().all(KeyColumn::ordered)
        && index.info.columns[..index.info.key_columns].iter().all(|c| *c > 0))
}

/// Fills an index from its table. The one of the primary key orders the rows of the table from then on (D-252).
pub fn index(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    writer: &Writer,
    rel: &Rc<Relation>,
) -> SqlResult<Option<Built>> {
    let reader = &writer.reader;
    let table = &reader.table;
    if is_system(&table.rel) {
        // A catalog has its keys in an order of its own, and the rows are the entries of the index that is not here.
        let Some(index) = table.indexes.iter().find(|i| i.oid == rel.oid).cloned() else {
            return Ok(None);
        };
        return fill(source, s, reader, &index).map(Some);
    }
    let from = (&reader.kv, reader.at);
    let Some(mut index) = Index::open(s, &table.rel, rel, table.space, from)? else {
        return Ok(None);
    };
    index.stale = false;
    let index = Rc::new(index);
    let owned = table.layout.owner == index.oid;
    if owned && !table.layout.stale() {
        return Ok(None);
    }
    let built = if owned || can_order(&index)? && !table.layout.exact {
        order_by(source, s, writer, &index)?
    } else {
        fill(source, s, reader, &index)?
    };
    forget(s);
    Ok(Some(built))
}

/// Leaves written the order of the texts of an index.
pub fn write_version(s: &mut Session, reader: &Reader, index: &Index) -> SqlResult<()> {
    if let Some(now) = version::needed(s, &index.keys)? {
        let mut batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
        batch.put(version::record(reader.table.space, index.part), version::write(now));
        reader.kv.borrow_mut().write(batch)?;
    }
    Ok(())
}

fn fill(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
) -> SqlResult<Built> {
    let space = reader.table.space;
    let mut read = 0;
    // Also when there are no rows to work them out for.
    index.ready(s)?;
    if index.is_tree() {
        tree::discard(source, s, reader, index.part)?;
    }
    remove_span(s, reader, Span::prefix(space.part(index.part)))?;
    write_version(s, reader, index)?;
    if index.is_tree() {
        let rows = tree::fill(s, reader, index, |s, trees| {
            read = each_row(s, reader, |s, suffix, bytes, row, _| {
                let number = RowView::open(bytes).map_or(0, |v| v.head.number);
                trees.add(s, (suffix, number), &row)
            })?;
            Ok(())
        })?;
        verify(s, reader, index)?;
        return Ok(Built { table: read, index: rows });
    }
    if index.method == Method::Brin {
        let runs = brin::build::fill(s, reader, index, |s, runs| {
            read = each_row(s, reader, |s, suffix, _, row, _| runs.add_row(s, suffix, &row))?;
            Ok(())
        })?;
        return Ok(Built { table: read, index: runs as u64 });
    }
    if index.method == Method::Distance {
        distance::check(index)?;
    }
    let mut bulk = Bulk::new(reader);
    let mut written = 0;
    let read = each_row(s, reader, |s, suffix, bytes, row, _| {
        let row = Rc::new(row);
        let number = RowView::open(bytes).map_or(0, |v| v.head.number);
        for entry in index.entries(s, space, (suffix, number), &row)? {
            size::check(s, &reader.table, index, &row, &entry, number)?;
            written += 1;
            if entry.unique {
                bulk.unique(entry.key, entry.value, index, &row);
            } else {
                bulk.batch.put(entry.key, entry.value);
            }
        }
        bulk.flush(s, BATCH)
    })?;
    bulk.flush(s, 0)?;
    if index.method == Method::Distance {
        distance::note_little_data(s, reader, index)?;
    }
    verify(s, reader, index)?;
    Ok(Built { table: read, index: written })
}

/// Fails when the rows of a table are against an index that has just been filled.
pub fn verify(s: &mut Session, reader: &Reader, index: &Rc<Index>) -> SqlResult<()> {
    let space = reader.table.space;
    // The table open for the statement does not have the index yet, or has it without entries.
    let mut table = Table::assemble(
        s,
        reader.table.rel.clone(),
        space,
        reader.table.layout.clone(),
        vec![index.clone()],
    )?;
    table.layout.exact = reader.table.layout.exact;
    unique::verify(s, &Reader { table: Rc::new(table), ..reader.clone() }, index)
}

/// Fails when a transaction that goes on reading at one moment is going to write again the rows of a table that others have
/// changed since: it would no longer see them as they were.
fn check_unchanged(s: &mut Session, reader: &Reader) -> SqlResult<()> {
    let still = matches!(s.txn().isolation(s), Isolation::RepeatableRead | Isolation::Serializable);
    if !still || crate::made::is_new_table(s, &reader.table.rel)? {
        return Ok(());
    }
    let span = Span::prefix(reader.table.row_key(&[]));
    let walk = |at| Walk::new(reader.kv.clone(), at, vec![span.clone()], Direction::Forward, 0);
    let (mut then, mut now) = (walk(reader.at), walk(latest(reader.at)));
    loop {
        s.check()?;
        let of = |found: Option<(Vec<u8>, KvValue)>| found.map(|(key, value)| (key, value.version));
        let (seen, last) = (of(then.next(Direction::Forward)?), of(now.next(Direction::Forward)?));
        if seen != last {
            return Err(serves::moved());
        }
        if seen.is_none() {
            return Ok(());
        }
    }
}

/// Writes the rows of a table again, in the order of an index.
fn order_by(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    writer: &Writer,
    index: &Rc<Index>,
) -> SqlResult<Built> {
    let reader = &writer.reader;
    let (table, space) = (&reader.table, reader.table.space);
    let key = index.info.columns.iter().zip(&index.keys);
    let key = key.map(|(c, k)| KeyPart { attnum: *c, column: k.clone() }).collect();
    let version = version::needed(s, &index.keys)?.map(str::to_owned);
    let mut layout =
        Layout { part: table.layout.part, owner: index.oid, key, exact: true, version };
    let span = Span::prefix(table.row_key(&[]));
    let empty = {
        let mut cursor =
            reader.kv.borrow_mut().scan(span, latest(reader.at), ScanOpts::default())?;
        cursor.next()?.is_none()
    };
    if !empty {
        let mut counter = space.part(COUNTERS);
        counter.push(u8::MAX);
        layout.part = REMADE + reader.kv.borrow_mut().reserve(&counter, 1)? as u32;
        check_unchanged(s, reader)?;
        note(source, s, Garbage { space, part: Some(table.layout.part) })?;
    }
    let mut batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
    batch.put(Layout::record(space), layout.write());
    reader.kv.borrow_mut().write(batch)?;
    if empty {
        return Ok(Built::default());
    }
    let others: Vec<_> = table.indexes.iter().filter(|i| i.oid != index.oid).cloned().collect();
    for other in &others {
        if other.is_tree() {
            tree::discard(source, s, reader, other.part)?;
        }
        remove_span(s, reader, Span::prefix(space.part(other.part)))?;
    }
    let mut made = Table::assemble(s, table.rel.clone(), space, layout, others)?;
    // The table open for the statement does not have the index yet: its columns are the whole key all the same.
    made.layout.exact = true;
    let renewed = Reader { table: Rc::new(made), ..reader.clone() };
    let made = &renewed.table;
    let mut bulk = Bulk::new(&renewed);
    let read = each_row(s, reader, |s, _, bytes, row, xid| {
        let row = Rc::new(row);
        let number = RowView::open(bytes).map_or(0, |v| v.head.number);
        let suffix = made.layout.encode(s, &row, number)?;
        for External { number, size, compressed } in table.format.externals(bytes)? {
            large::remove(&mut bulk.batch, space, External { number, size, compressed });
        }
        let mut value = |s: &mut Session| next_number(s, &reader.kv, space, Counter::Values);
        let head = Head { xid, number };
        let encoded = made.format.encode(s, head, &row, &mut value)?;
        large_ops(&mut bulk.batch, space, &encoded);
        bulk.unique(made.row_key(&suffix), encoded.bytes, index, &row);
        for other in made.indexes.iter().filter(|i| !i.is_filled_whole()) {
            for entry in other.entries(s, space, (&suffix, number), &row)? {
                bulk.batch.put(entry.key, entry.value);
            }
        }
        bulk.flush(s, BATCH)
    })?;
    bulk.flush(s, 0)?;
    let whole: Vec<_> = made.indexes.iter().filter(|i| i.is_filled_whole()).cloned().collect();
    for index in &whole {
        fill(source, s, &renewed, index)?;
    }
    // Its entries are the rows.
    Ok(Built { table: read, index: read })
}

fn has_rows(rel: &Relation) -> bool {
    matches!(
        rel.kind,
        pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW | pg_class::RELKIND_TOASTVALUE
    )
}

/// Frees the space of the entries of an index once the transaction commits. The rows of its table are not its own.
fn let_go(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    table: &Rc<Relation>,
    index: &Relation,
) -> SqlResult<()> {
    let space = space_of(s, table)?;
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    if Layout::read(s, space, &kv, at)?.owner == index.oid {
        return Ok(());
    }
    let part = storage_of(index)?.0;
    let mut batch = WriteBatch { at, ..WriteBatch::default() };
    batch.delete(version::record(space, part));
    batch.delete(note_key(space, part));
    kv.borrow_mut().write(batch)?;
    let method = index.index.as_ref().map(|i| i.method);
    if matches!(method, Some(pg_am::GIST_AM_OID | pg_am::SPGIST_AM_OID)) {
        let reader = Reader {
            table: Table::open(s, table, &kv, at)?,
            kv,
            at,
            columns: None,
            division: None,
        };
        tree::discard(source, s, &reader, part)?;
    }
    note(source, s, Garbage { space, part: Some(part) })
}

/// Gives an index that is about to be filled again a new storage, empty; `RelationSetNewRelfilenumber`. One whose entries
/// are the rows of its table only gets the number, and those of the catalogs stay where they are.
pub fn renew_index(s: &mut Session, index: Oid) -> SqlResult<()> {
    let index = s.relation(index)?;
    let table = s.relation(index.table)?;
    if is_system(&table) {
        return Ok(());
    }
    let source = RelStore::of(s)?.source;
    let_go(&source, s, &table, &index)?;
    let (_, node) = renew(s, &index)?;
    crate::made::note(s, node)?;
    forget(s);
    s.txn().command_counter_increment(s)
}

/// Frees the space of a relation once the transaction commits.
pub fn remove(source: &Rc<dyn KvSource>, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
    if rel.kind == pg_class::RELKIND_INDEX {
        let catalog = s.catalog();
        // Without its table, all its keys go with those of the table.
        let Some(table) = catalog.relation(s, rel.table)? else { return Ok(()) };
        let_go(source, s, &table, rel)?;
    } else if has_rows(rel) {
        let space = space_of(s, rel)?;
        note(source, s, Garbage { space, part: None })?;
    }
    forget(s);
    Ok(())
}

/// Gives a relation a new storage and the one it had.
fn renew(s: &mut Session, rel: &Relation) -> SqlResult<(Oid, Oid)> {
    let catalog = s.catalog();
    let node = catalog.new_oid(s, pg_class::RELATION_RELATION_ID)?;
    let row = rel.row.with(pg_class::RELFILENODE, Some(node.into()));
    catalog.update(s, pg_class::RELATION_RELATION_ID, row)?;
    Ok((storage_of(rel)?, node))
}

/// Leaves a table and its indexes empty, on a new storage.
pub fn empty(source: &Rc<dyn KvSource>, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
    if is_system(rel) {
        return Err(SqlError::internal(format!("the catalog {} is never emptied", rel.name)));
    }
    let rel = s.relation(rel.oid)?;
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let old = space_of(s, &rel)?;
    let layout = Layout::read(s, old, &kv, at)?;
    let (mut parts, mut distances) = (Vec::new(), Vec::new());
    // In the reference the indexes of a table that is not of the transaction are made again.
    let again = !crate::made::is_new_table(s, &rel)?;
    for oid in &rel.indexes {
        let index = s.relation(*oid)?;
        if let Some(open) = Index::open(s, &rel, &index, old, (&kv, at))? {
            if again {
                open.ready(s)?;
            }
            distances.extend(Some(open).filter(|open| open.method == Method::Distance));
        }
        let (before, after) = renew(s, &index)?;
        parts.push((before.0, after.0));
    }
    let (_, node) = renew(s, &rel)?;
    crate::made::note(s, node)?;
    let new = TableSpace { table: node.0, ..old };
    let mut batch = WriteBatch { at, ..WriteBatch::default() };
    if layout.owner.is_valid() {
        let part = Layout::default().part;
        batch.put(Layout::record(new), Layout { part, ..layout }.write());
    }
    for (before, after) in parts {
        let record = version::record(old, before);
        if let Some(found) = kv.borrow_mut().get(&record, latest(at))? {
            batch.put(version::record(new, after), found.bytes.to_vec());
        }
    }
    if !batch.ops.is_empty() {
        kv.borrow_mut().write(batch)?;
    }
    note(source, s, Garbage { space: old, part: None })?;
    forget(s);
    distances.iter().try_for_each(|index| distance::note_no_data(s, index))
}
