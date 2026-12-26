//! How much the tables and the indexes take (FR-014), in the ranges and with one copy of each.

use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Oid, Relation, Session, SqlResult};

use crate::kv::{KvSource, Span, SpanStats};
use crate::store::RelStore;
use crate::table::{self, Layout, space_of, storage_of};

/// The bytes of a page of the reference, which `relpages` counts in.
pub const PAGE: u64 = 8192;

/// The bytes of the rows of a table or of the entries of an index; 0 for a relation that has none of its own.
pub fn bytes(source: &Rc<dyn KvSource>, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<u64> {
    Ok(stats(source, s, rel)?.bytes)
}

/// About how many rows a table has.
pub fn keys(source: &Rc<dyn KvSource>, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<u64> {
    Ok(stats(source, s, rel)?.keys)
}

/// Whether the entries of an index are the rows of its table.
pub fn is_the_table(s: &mut Session, index: &Relation) -> SqlResult<bool> {
    let source = RelStore::of(s)?.source;
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let table = s.relation(index.table)?;
    let space = space_of(s, &table)?;
    Ok(Layout::read(s, space, &kv, at)?.owner == index.oid)
}

/// The same, by the number of the index.
pub fn orders_table(s: &mut Session, index: Oid) -> SqlResult<bool> {
    let index = s.relation(index)?;
    is_the_table(s, &index)
}

/// Where the rows of a table are, or the entries of an index: the keys of its table and the part of them; `None` for a
/// relation that has none of its own.
pub fn part_of(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    rel: &Rc<Relation>,
) -> SqlResult<Option<(TableSpace, u32)>> {
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    Ok(Some(match rel.kind {
        pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW | pg_class::RELKIND_TOASTVALUE => {
            let space = space_of(s, rel)?;
            (space, table::layout(s, (rel, space), &kv, at)?.part)
        }
        pg_class::RELKIND_INDEX => {
            let table = s.relation(rel.table)?;
            let space = space_of(s, &table)?;
            // The rows of a table ordered by its primary key are the entries of this one.
            let layout = table::layout(s, (&table, space), &kv, at)?;
            (space, if layout.owner == rel.oid { layout.part } else { storage_of(rel)?.0 })
        }
        _ => return Ok(None),
    }))
}

/// The keys of the rows of a table or of the entries of an index; `None` for a relation that has none.
fn span(source: &Rc<dyn KvSource>, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Option<Span>> {
    Ok(part_of(source, s, rel)?.map(|(space, part)| {
        let (start, end) = space.part_span(part);
        Span { start, end }
    }))
}

/// What the ranges say of the rows of a table without its indexes, or of the entries of one of these.
pub(crate) fn stats(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    rel: &Rc<Relation>,
) -> SqlResult<SpanStats> {
    let Some(span) = span(source, s, rel)? else { return Ok(SpanStats::default()) };
    source.kv(s)?.borrow_mut().stats(&span)
}

/// The same for a plan ([`crate::kv::Kv::about`]).
pub(crate) fn about(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    rel: &Rc<Relation>,
) -> SqlResult<SpanStats> {
    let Some(span) = span(source, s, rel)? else { return Ok(SpanStats::default()) };
    source.kv(s)?.borrow_mut().about(&span)
}

/// The nodes that lead the ranges of that.
pub(crate) fn leaders(
    source: &Rc<dyn KvSource>,
    s: &mut Session,
    rel: &Rc<Relation>,
) -> SqlResult<Vec<u64>> {
    let Some(span) = span(source, s, rel)? else { return Ok(Vec::new()) };
    source.kv(s)?.borrow_mut().leaders(&span)
}

/// The same in pages.
pub fn pages(source: &Rc<dyn KvSource>, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<u64> {
    Ok(bytes(source, s, rel)?.div_ceil(PAGE))
}
