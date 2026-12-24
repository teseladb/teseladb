//! Translated from the functions of access/brin/brin.c of the reference (see NOTICE) that summarize the ranges of an
//! index. The numbers of blocks they get are taken as those of the pages of the runs, in order.

use std::rc::Rc;

use teseladb_keys::rel::PART_LEN;
use teseladb_rel_core::ids::{pg_am, pg_class};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::{RUN, build, entry, prefix, run_end};
use crate::heap::{Reader, decode};
use crate::index::class::written;
use crate::index::functions::owned;
use crate::kv::{ScanOpts, See, Span, WriteBatch};
use crate::scan::walk::Walk;
use crate::store::RelStore;
use crate::table::{Index, Method};
use teseladb_rel_core::services::Direction;
use teseladb_rel_ddl::restricted::as_owner;

type Result = SqlResult<Option<Datum>>;

/// `BRIN_ALL_BLOCKRANGES`, one more than `MaxBlockNumber`.
const ALL: i64 = 0xFFFF_FFFF;

/// The index of a call, open with its table; `None` when it does not have every row yet.
fn open(s: &mut Session, oid: Oid) -> SqlResult<Option<(Reader, Rc<Index>)>> {
    let rel = owned(s, oid, (pg_am::BRIN_AM_OID, "a BRIN index"))?;
    let catalog = s.catalog();
    let table = catalog.relation(s, rel.table)?.ok_or_else(|| {
        SqlError::new(
            states::UNDEFINED_TABLE,
            format!("could not open parent table of index \"{}\"", rel.name),
        )
    })?;
    let reader = RelStore::of(s)?.reader(s, &table, None)?;
    let index = reader.table.indexes.iter().find(|i| i.oid == oid && i.public).cloned();
    Ok(index.filter(|i| i.method == Method::Brin).map(|index| (reader, index)))
}

fn block(block: i64, most: i64) -> SqlResult<i64> {
    if (0..=most).contains(&block) {
        return Ok(block);
    }
    let message = format!("block number out of range: {block}");
    Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message))
}

/// The run a block is in, if there is one: its key and its bytes.
fn run_of(reader: &Reader, index: &Index, block: i64) -> SqlResult<Option<(Vec<u8>, Vec<u8>)>> {
    let given = written(index.rel.row.get(pg_class::RELOPTIONS))?;
    let pages = given.iter().find(|(name, _)| name == "pages_per_range");
    let pages = pages.and_then(|(_, v)| v.parse().ok()).unwrap_or(super::PAGES_PER_RANGE);
    let span = Span::prefix(prefix(reader.table.space, index, RUN));
    let mut cursor = reader.kv.borrow_mut().scan(span, reader.at, ScanOpts::default())?;
    for _ in 0..block / i64::from(pages.max(1)) {
        if cursor.next()?.is_none() {
            return Ok(None);
        }
    }
    Ok(cursor.next()?.map(|(key, value)| (key, value.bytes.to_vec())))
}

fn summarize(s: &mut Session, oid: Oid, at: i64) -> Result {
    let at = block(at, ALL)?;
    let Some((reader, index)) = open(s, oid)? else { return Ok(Some(0.into())) };
    if at != ALL && run_of(&reader, &index, at)?.is_some() {
        return Ok(Some(0.into()));
    }
    let owner = reader.table.rel.row.oid(pg_class::RELOWNER)?;
    let store = RelStore::of(s)?;
    let merge = |s: &mut Session| build::merge(s, &reader, &index, 1);
    let made = store.counted(s, |s| as_owner(s, owner, merge))?.made;
    let made = if at == ALL { made } else { made.min(1) };
    Ok(Some((made as i32).into()))
}

fn summarize_new_values(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    summarize(s, c.arg(0)?.as_oid()?, ALL)
}

fn summarize_range(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    summarize(s, c.arg(0)?.as_oid()?, c.arg(1)?.as_i64()?)
}

/// Leaves the rows of a run loose.
fn desummarize_range(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let at = block(c.arg(1)?.as_i64()?, ALL - 1)?;
    let done = Some(Datum::text(""));
    let Some((reader, index)) = open(s, c.arg(0)?.as_oid()?)? else { return Ok(done) };
    let Some((key, bytes)) = run_of(&reader, &index, at)? else { return Ok(done) };
    let start = &key[prefix(reader.table.space, &index, RUN).len()..];
    let end = run_end(&bytes)?.0;
    let span = Span { start: reader.table.row_key(start), end: reader.table.row_key(end) };
    let now = Reader { columns: None, ..reader.seeing(See::Latest) };
    let mut batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
    let mut walk = Walk::new(now.kv.clone(), now.at, vec![span], Direction::Forward, 0);
    let owner = reader.table.rel.row.oid(pg_class::RELOWNER)?;
    as_owner(s, owner, |s| {
        while let Some((key, value)) = walk.next(Direction::Forward)? {
            s.check()?;
            let suffix = &key[PART_LEN..];
            let Some(row) = decode(s, &now, suffix, &value)? else { continue };
            if index.takes(s, &row.row)? {
                let entry = entry(s, &index, reader.table.space, suffix, &row.row)?;
                batch.put(entry.key, entry.value);
            }
        }
        Ok(())
    })?;
    batch.delete(key);
    reader.kv.borrow_mut().write(batch)?;
    Ok(done)
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("brin_summarize_new_values", summarize_new_values),
        ("brin_summarize_range", summarize_range),
        ("brin_desummarize_range", desummarize_range),
    ]);
}
