//! The functions of SQL of the publications.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_attribute::{
    ATTRIBUTE_GENERATED_STORED, ATTRIBUTE_GENERATED_VIRTUAL,
};
use teseladb_rel_core::ids::{pg_class, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, PgFn, Relation, Row, Session, SqlError, SqlResult, states,
};

use super::lists::published_tables;
use super::{
    GENERATED_STORED, Parts, all_relations, is_publishable, publication_by_name, relation_row,
    topmost_ancestor,
};
use crate::forms::{Column, PgPublication, Vector};
use crate::inherit::partition_ancestors;
use crate::lock;
use crate::lsyscache::get_class;

type Value = SqlResult<Option<Datum>>;

/// By the names of the catalog.
pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_relation_is_publishable", pg_relation_is_publishable),
    ("pg_get_publication_tables_a", |s, call| tables(s, call, None)),
    ("pg_get_publication_tables_b", |s, call| {
        let table = call.arg_oid(1)?;
        tables(s, call, Some(table))
    }),
    ("pg_get_publication_sequences", pg_get_publication_sequences),
];

/// Whether a relation can be published, or null if there is no such relation.
fn pg_relation_is_publishable(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let class = get_class(s, call.arg_oid(0)?)?;
    Ok(class.map(|c| is_publishable(&c).into()))
}

/// Gives all the rows in one call.
fn rows(call: &mut FnCall<'_>, rows: Vec<Row>) -> Value {
    call.state.set.rows = Some(rows);
    call.state.set.done = true;
    Ok(None)
}

/// The names of an array of texts, which can have no nulls.
fn names(value: &Datum) -> SqlResult<Vec<String>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("the layout of text is missing"))?;
    let name = |v: &Option<Datum>| match v {
        Some(name) => name.as_str().map(str::to_owned),
        None => Err(SqlError::new(
            states::NULL_VALUE_NOT_ALLOWED,
            "null array element not allowed in this context",
        )),
    };
    Array::from_datum(value, layout)?.values.iter().map(name).collect()
}

/// Whether a table is published by a publication as itself: not as the partitioned table it is of, nor as its
/// partitions.
fn is_published(s: &mut Session, table: Oid, by: &PgPublication) -> SqlResult<bool> {
    let Some(class) = get_class(s, table)? else { return Ok(false) };
    if !by.pubviaroot && class.relkind == pg_class::RELKIND_PARTITIONED_TABLE {
        return Ok(false);
    }
    let ancestors = partition_ancestors(s, table)?;
    if by.puballtables {
        if by.pubviaroot && class.relispartition {
            return Ok(false);
        }
        // These publications only name what they leave out, and only a table at the top can be left out.
        let top = *ancestors.last().unwrap_or(&table);
        return Ok(relation_row(s, top, by.oid)?.is_none());
    }
    if topmost_ancestor(s, by.oid, &ancestors)?.is_some() {
        return Ok(!by.pubviaroot);
    }
    Ok(relation_row(s, table, by.oid)?.is_some() || names_schema(s, class.relnamespace, by.oid)?)
}

fn names_schema(s: &mut Session, schema: Oid, publication: Oid) -> SqlResult<bool> {
    let keys = [schema.into(), publication.into()];
    Ok(s.lookup(CacheId::Publicationnamespacemap, &keys)?.is_some())
}

/// Takes out the partitions whose partitioned table is there too, by any of the publications.
fn without_parts(
    s: &mut Session,
    found: Vec<(Oid, PgPublication)>,
) -> SqlResult<Vec<(Oid, PgPublication)>> {
    let mut left: Vec<Oid> = found.iter().map(|(table, _)| *table).collect();
    let mut kept = Vec::with_capacity(found.len());
    for (table, by) in found {
        let ancestors = partition_ancestors(s, table)?;
        if !ancestors.iter().any(|a| left.contains(a)) {
            kept.push((table, by));
        } else if let Some(at) = left.iter().position(|t| *t == table) {
            left.remove(at);
        }
    }
    Ok(kept)
}

/// The numbers of the columns that are published when the publication does not say which.
fn all_columns(relation: &Relation, by: &PgPublication) -> Vec<i16> {
    let is_published = |generated: u8| match generated {
        ATTRIBUTE_GENERATED_STORED => by.pubgencols == GENERATED_STORED,
        ATTRIBUTE_GENERATED_VIRTUAL => false,
        _ => true,
    };
    let columns = relation.desc.attributes.iter().zip(1i16..);
    columns.filter(|(a, _)| !a.dropped && is_published(a.generated)).map(|(_, n)| n).collect()
}

/// The row of a table, or none if it went away meanwhile.
fn table_row(s: &mut Session, table: Oid, by: &PgPublication) -> SqlResult<Option<Row>> {
    s.txn().lock_table(s, table, lock::ACCESS_SHARE, WaitPolicy::Block)?;
    let Some(relation) = s.catalog().relation(s, table)? else { return Ok(None) };
    // Neither a publication of all the tables nor one of its schema has filters or lists.
    let named = if by.puballtables || names_schema(s, relation.namespace, by.oid)? {
        None
    } else {
        relation_row(s, table, by.oid)?
    };
    let (columns, filter) = named.map_or((None, None), |r| (r.prattrs, r.prqual));
    let columns = columns.or_else(|| {
        let all = all_columns(&relation, by);
        (!all.is_empty()).then_some(Vector(all))
    });
    Ok(Some(Row(vec![
        Some(by.oid.into()),
        Some(table.into()),
        columns.map(|c| c.write()),
        filter.map(|f| f.as_str().into()),
    ])))
}

/// The tables of some publications, or only `one`. Asked for one, a publication that is not there says nothing.
fn tables(s: &mut Session, call: &mut FnCall<'_>, one: Option<Oid>) -> Value {
    if let Some(table) = one {
        let is_table = |c| is_publishable(c) && c.relkind != pg_class::RELKIND_SEQUENCE;
        if !get_class(s, table)?.as_ref().is_some_and(is_table) {
            return rows(call, Vec::new());
        }
    }
    let mut found = Vec::new();
    let mut via_root = false;
    for name in names(call.arg(0)?)? {
        let Some(by) = publication_by_name(s, &name, one.is_some())? else { continue };
        let parts = if by.pubviaroot { Parts::Root } else { Parts::Leaf };
        let of = match one {
            Some(table) if is_published(s, table, &by)? => vec![table],
            Some(_) => Vec::new(),
            None if by.puballtables => {
                all_relations(s, by.oid, pg_class::RELKIND_RELATION, by.pubviaroot)?
            }
            None => published_tables(s, by.oid, parts)?,
        };
        via_root |= by.pubviaroot;
        found.extend(of.into_iter().map(|table| (table, by.clone())));
    }
    if via_root {
        found = without_parts(s, found)?;
    }
    let mut out = Vec::with_capacity(found.len());
    for (table, by) in &found {
        out.extend(table_row(s, *table, by)?);
    }
    rows(call, out)
}

fn pg_get_publication_sequences(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let name = call.arg_str(0)?.to_owned();
    let found = match publication_by_name(s, &name, false)? {
        Some(p) if p.puballsequences => all_relations(s, p.oid, pg_class::RELKIND_SEQUENCE, false)?,
        _ => Vec::new(),
    };
    rows(call, found.into_iter().map(|oid| Row(vec![Some(oid.into())])).collect())
}
