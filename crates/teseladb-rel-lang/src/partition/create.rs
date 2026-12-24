//! Translated from `StorePartitionBound` of catalog/heap.c and from the part of `DefineRelation` of commands/tablecmds.c of
//! the reference (see NOTICE) about them: a table that is born as a partition.

use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::{default_partition, set_default_partition};
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{PartitionBoundSpec, to_text};

use super::{check_default_contents, check_new_bound, transform_bound};
use crate::tables::open_oid;

/// Gives a new table the bound a `CREATE TABLE … PARTITION OF` writes in `text`. The table is in the catalogs already, and
/// that it comes from the partitioned one is noted after this.
pub fn define_bound(
    s: &mut Session,
    table: Oid,
    parent: Oid,
    spec: &PartitionBoundSpec,
    text: &str,
) -> SqlResult<()> {
    let whole = s.relation(parent)?;
    if whole.kind != pg_class::RELKIND_PARTITIONED_TABLE {
        let message = format!("\"{}\" is not partitioned", whole.name);
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
    }
    // The default partition is locked before its rows are read, and until its constraint changes.
    let default = default_partition(s, parent)?;
    if default.is_valid() {
        open_oid(s, default, ACCESS_EXCLUSIVE)?;
    }
    let spec = transform_bound(s, parent, spec, text)?;
    let name = s.relation(table)?.name.clone();
    check_new_bound(s, &name, parent, &spec, text)?;
    if default.is_valid() {
        check_default_contents(s, parent, default, &spec)?;
    }
    store_bound(s, table, parent, &spec)
}

/// Keeps the bound of a partition, checked already.
pub fn store_bound(
    s: &mut Session,
    table: Oid,
    parent: Oid,
    spec: &PartitionBoundSpec,
) -> SqlResult<()> {
    let row = s.need(CacheId::Reloid, &[table.into()])?;
    let bound = to_text(spec);
    let mut row = row
        .with(pg_class::RELPARTBOUND, Some(Datum::text(&bound)))
        .with(pg_class::RELISPARTITION, Some(true.into()));
    if row.char(pg_class::RELKIND)? == pg_class::RELKIND_RELATION {
        // It can have had tables that came from it. A partition has none.
        row = row.with(pg_class::RELHASSUBCLASS, Some(false.into()));
    }
    s.catalog().update(s, pg_class::RELATION_RELATION_ID, row)?;
    if spec.is_default {
        set_default_partition(s, parent, table)?;
    }
    increment(s)
}
