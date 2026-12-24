//! Translated from catalog/heap.c of the reference (see NOTICE): the end of a relation or of one of its columns.

use teseladb_rel_catalog::dependency::Deletion;
use teseladb_rel_catalog::forms::{
    Form, PgAttribute, PgClass, PgForeignTable, PgInherits, PgPartitionedTable, PgStatistic,
};
use teseladb_rel_catalog::inherit::{default_partition, partition_parent, set_default_partition};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::{
    pg_attribute, pg_class, pg_foreign_table, pg_inherits, pg_partitioned_table, pg_statistic,
};
use teseladb_rel_core::services::{Store, WaitPolicy};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};

use super::create::{COLUMN_VERSION, has_storage};
use super::on_commit;
use crate::index::drop_index;
use crate::rows::{add, class, column, erase, forms, save};
use crate::sequence;

fn lock(s: &mut Session, relation: Oid) -> SqlResult<()> {
    s.txn().lock_table(s, relation, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block).map(|_| ())
}

/// Takes a relation, or one of its columns, out of the catalogs.
pub fn drop_relation(s: &mut Session, of: ObjectAddress, how: Deletion) -> SqlResult<()> {
    match i16::try_from(of.sub) {
        Ok(0) => match class(s, of.object)?.relkind {
            pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX => {
                drop_index(s, of.object, how)
            }
            _ => drop_whole(s, of.object),
        },
        Ok(number) => drop_column(s, of.object, number),
        Err(_) => Err(SqlError::internal(format!("no column has the number {}", of.sub))),
    }
}

/// Leaves a column as dropped: its number is never used again.
pub fn drop_column(s: &mut Session, relation: Oid, number: i16) -> SqlResult<()> {
    lock(s, relation)?;
    let old = column(s, relation, number)?;
    // The rows keep the length and the alignment of what they have there; its version stays too.
    let version = old.attoptions.unwrap_or_default().into_iter();
    let version: Vec<String> =
        version.filter(|o| o.split('=').next() == Some(COLUMN_VERSION)).collect();
    let form = PgAttribute {
        attname: format!("........pg.dropped.{number}........"),
        atttypid: Oid::INVALID,
        attnotnull: false,
        attgenerated: 0,
        atthasmissing: false,
        attisdropped: true,
        attstattarget: None,
        attacl: None,
        attoptions: (!version.is_empty()).then_some(version),
        attfdwoptions: None,
        attmissingval: None,
        ..old
    };
    save(s, &form)?;
    remove_statistics(s, relation, Some(number))
}

fn drop_whole(s: &mut Session, oid: Oid) -> SqlResult<()> {
    let form = class(s, oid)?;
    let parent = if form.relispartition {
        let parent = partition_parent(s, oid, true)?;
        // What the default partition can have changes with each of the others.
        lock(s, parent)?;
        let default = default_partition(s, parent)?;
        if default.is_valid() && default != oid {
            lock(s, default)?;
        }
        (default == oid).then_some(parent)
    } else {
        None
    };
    lock(s, oid)?;
    check_not_in_use(s, oid, &form.relname, "DROP TABLE")?;
    let relation = s.relation(oid)?;
    if form.relkind == pg_class::RELKIND_FOREIGN_TABLE {
        let filter = [(pg_foreign_table::FTRELID, oid.into())];
        if erase(s, PgForeignTable::CATALOG, &filter)? == 0 {
            let text = format!("cache lookup failed for foreign table {oid}");
            return Err(SqlError::internal(text));
        }
    }
    if form.relkind == pg_class::RELKIND_PARTITIONED_TABLE {
        let filter = [(pg_partitioned_table::PARTRELID, oid.into())];
        if erase(s, PgPartitionedTable::CATALOG, &filter)? == 0 {
            let text = format!("cache lookup failed for partition key of relation {oid}");
            return Err(SqlError::internal(text));
        }
    }
    if let Some(parent) = parent {
        set_default_partition(s, parent, Oid::INVALID)?;
    }
    if has_storage(form.relkind) {
        let store = s.store();
        Store::drop(&*store, s, &relation)?;
    }
    on_commit::forget(s, oid)?;
    erase(s, PgInherits::CATALOG, &[(pg_inherits::INHRELID, oid.into())])?;
    remove_statistics(s, oid, None)?;
    erase(s, PgAttribute::CATALOG, &[(pg_attribute::ATTRELID, oid.into())])?;
    erase(s, PgClass::CATALOG, &[(pg_class::OID, oid.into())])?;
    if form.relkind == pg_class::RELKIND_SEQUENCE { sequence::drop_row(s, oid) } else { Ok(()) }
}

/// Forgets what is known of the values of a relation, or of one of its columns.
pub fn remove_statistics(s: &mut Session, relation: Oid, column: Option<i16>) -> SqlResult<()> {
    let mut filter = vec![(pg_statistic::STARELID, relation.into())];
    filter.extend(column.map(|n| (pg_statistic::STAATTNUM, n.into())));
    erase(s, PgStatistic::CATALOG, &filter).map(|_| ())
}

/// Gives a relation what is known of the values of another.
pub fn copy_statistics(s: &mut Session, from: Oid, to: Oid) -> SqlResult<()> {
    for mut form in forms::<PgStatistic>(s, &[(pg_statistic::STARELID, from.into())])? {
        form.starelid = to;
        add(s, &form)?;
    }
    Ok(())
}
