//! The relations, their columns and their indexes.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_attribute as a, pg_class as c, pg_index as i, pg_statistic};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult};

use super::{column, find, get_oid, need};
use crate::forms::{PgClass, PgIndex};

fn attribute(s: &mut Session, relation: Oid, number: i16) -> SqlResult<Option<Rc<Row>>> {
    s.lookup(CacheId::Attnum, &[relation.into(), number.into()])
}

fn needed(s: &mut Session, relation: Oid, number: i16) -> SqlResult<Rc<Row>> {
    attribute(s, relation, number)?.ok_or_else(|| {
        let text = format!("cache lookup failed for attribute {number} of relation {relation}");
        SqlError::internal(text)
    })
}

/// The name of a column.
pub fn get_attname(
    s: &mut Session,
    relation: Oid,
    number: i16,
    missing_ok: bool,
) -> SqlResult<Option<String>> {
    if missing_ok && attribute(s, relation, number)?.is_none() {
        return Ok(None);
    }
    needed(s, relation, number)?.str(a::ATTNAME).map(|n| Some(n.to_owned()))
}

/// The row of a column by its name, unless it was dropped.
pub fn get_attribute_by_name(
    s: &mut Session,
    relation: Oid,
    name: &str,
) -> SqlResult<Option<Rc<Row>>> {
    let row = s.lookup(CacheId::Attname, &[relation.into(), name.into()])?;
    row.map_or(Ok(None), |r| Ok(if r.bool(a::ATTISDROPPED)? { None } else { Some(r) }))
}

/// The number of a column, or zero.
pub fn get_attnum(s: &mut Session, relation: Oid, name: &str) -> SqlResult<i16> {
    let row = get_attribute_by_name(s, relation, name)?;
    row.map_or(Ok(0), |r| r.need(a::ATTNUM)?.as_i16())
}

/// How a column is generated, or zero.
pub fn get_attgenerated(s: &mut Session, relation: Oid, number: i16) -> SqlResult<u8> {
    needed(s, relation, number)?.char(a::ATTGENERATED)
}

/// The type of a column.
pub fn get_atttype(s: &mut Session, relation: Oid, number: i16) -> SqlResult<Oid> {
    attribute(s, relation, number)?.map_or(Ok(Oid::INVALID), |r| r.oid(a::ATTTYPID))
}

/// The type of a column, its modifier and its collation.
pub fn get_atttypetypmodcoll(
    s: &mut Session,
    relation: Oid,
    number: i16,
) -> SqlResult<(Oid, i32, Oid)> {
    let row = needed(s, relation, number)?;
    Ok((row.oid(a::ATTTYPID)?, row.need(a::ATTTYPMOD)?.as_i32()?, row.oid(a::ATTCOLLATION)?))
}

/// The options of a column.
pub fn get_attoptions(s: &mut Session, relation: Oid, number: i16) -> SqlResult<Option<Datum>> {
    Ok(needed(s, relation, number)?.get(a::ATTOPTIONS).cloned())
}

/// The average width of a column by its statistics, or zero.
pub fn get_attavgwidth(s: &mut Session, relation: Oid, number: i16) -> SqlResult<i32> {
    let keys = [relation.into(), number.into(), false.into()];
    let row = s.lookup(CacheId::Statrelattinh, &keys)?;
    let width = row.map_or(Ok(0), |r| r.need(pg_statistic::STAWIDTH)?.as_i32())?;
    Ok(width.max(0))
}

/// A relation by its name in a schema.
pub fn get_relname_relid(s: &mut Session, name: &str, schema: Oid) -> SqlResult<Oid> {
    get_oid(s, CacheId::Relnamensp, &[name.into(), schema.into()])
}

/// The row of a relation.
pub fn get_class(s: &mut Session, relation: Oid) -> SqlResult<Option<PgClass>> {
    find(s, CacheId::Reloid, relation)
}

/// Its name.
pub fn get_rel_name(s: &mut Session, relation: Oid) -> SqlResult<Option<String>> {
    column(s, CacheId::Reloid, relation, |r| r.str(c::RELNAME).map(|n| Some(n.to_owned())))
}

/// Its schema.
pub fn get_rel_namespace(s: &mut Session, relation: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Reloid, relation, |r| r.oid(c::RELNAMESPACE))
}

/// The type of its rows.
pub fn get_rel_type_id(s: &mut Session, relation: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Reloid, relation, |r| r.oid(c::RELTYPE))
}

/// Its kind, or zero.
pub fn get_rel_relkind(s: &mut Session, relation: Oid) -> SqlResult<u8> {
    column(s, CacheId::Reloid, relation, |r| r.char(c::RELKIND))
}

/// Whether it is a partition.
pub fn get_rel_relispartition(s: &mut Session, relation: Oid) -> SqlResult<bool> {
    column(s, CacheId::Reloid, relation, |r| r.bool(c::RELISPARTITION))
}

/// Its tablespace, or the invalid identifier for that of the database.
pub fn get_rel_tablespace(s: &mut Session, relation: Oid) -> SqlResult<Oid> {
    column(s, CacheId::Reloid, relation, |r| r.oid(c::RELTABLESPACE))
}

/// Whether it is permanent, temporary or unlogged.
pub fn get_rel_persistence(s: &mut Session, relation: Oid) -> SqlResult<u8> {
    need::<PgClass>(s, CacheId::Reloid, relation, "relation").map(|c| c.relpersistence)
}

/// Its access method.
pub fn get_rel_relam(s: &mut Session, relation: Oid) -> SqlResult<Oid> {
    need::<PgClass>(s, CacheId::Reloid, relation, "relation").map(|c| c.relam)
}

/// The class of operators of a column of an index, from 1. The columns only included have none.
pub fn get_index_column_opclass(s: &mut Session, index: Oid, number: i16) -> SqlResult<Oid> {
    let Some(index) = find::<PgIndex>(s, CacheId::Indexrelid, index)? else {
        return Ok(Oid::INVALID);
    };
    if number > index.indnkeyatts {
        return Ok(Oid::INVALID);
    }
    let place = usize::try_from(number - 1).unwrap_or(usize::MAX);
    Ok(index.indclass.0.get(place).copied().unwrap_or_default())
}

/// Whether an index is the identity of the rows for the replicas.
pub fn get_index_isreplident(s: &mut Session, index: Oid) -> SqlResult<bool> {
    column(s, CacheId::Indexrelid, index, |r| r.bool(i::INDISREPLIDENT))
}

/// Whether the queries can use an index.
pub fn get_index_isvalid(s: &mut Session, index: Oid) -> SqlResult<bool> {
    need::<PgIndex>(s, CacheId::Indexrelid, index, "index").map(|i| i.indisvalid)
}

/// Whether the table was last clustered by an index.
pub fn get_index_isclustered(s: &mut Session, index: Oid) -> SqlResult<bool> {
    need::<PgIndex>(s, CacheId::Indexrelid, index, "index").map(|i| i.indisclustered)
}
