//! Translated from `ReindexRelationConcurrently` of commands/indexcmds.c of the reference (see NOTICE): an index is made again
//! while its table is read and changed.
//!
//! A copy of the index is made by states, as `CREATE INDEX CONCURRENTLY` does. Then the two exchange where their entries are,
//! instead of their names and all that depends on them, and the copy is dropped with the old entries. The index keeps its
//! identifier.

use teseladb_rel_catalog::bootstrap::GLOBAL_TABLESPACE;
use teseladb_rel_catalog::dependency::{Deletion, DependencyType, drop_objects, record_unique};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgDepend, PgIndex};
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name, get_tablespace_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::{increment, is_system_class, lock};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_class::RELKIND_INDEX;
use teseladb_rel_core::ids::{pg_attribute, pg_depend};
use teseladb_rel_core::services::{Isolation, WaitPolicy};
use teseladb_rel_core::table_use::TablesInUse;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};

use super::long_values::has_long_values;
use super::names::choose_relation_name;
use super::reindex::{Reindex, can_move, done, tell, warning};
use super::{begin, table_of};
use crate::links::Links;
use crate::rows::{add, cached, class, forms, new_oid, save};
use crate::table::{move_to_tablespace, moves_to_tablespace};

fn info(s: &mut Session, index: Oid) -> SqlResult<PgIndex> {
    cached(s, CacheId::Indexrelid, &[index.into()], &format!("index {index}"))
}

/// The indexes of a table that can be made this way, saying why the others cannot.
fn able(s: &mut Session, table: Oid) -> SqlResult<Vec<Oid>> {
    let mut indexes = s.relation(table)?.indexes.clone();
    indexes.sort_unstable();
    let mut out = Vec::with_capacity(indexes.len());
    for index in indexes {
        s.txn().lock_table(s, index, lock::SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
        let form = info(s, index)?;
        if form.indisvalid && !form.indisexclusion {
            out.push(index);
            continue;
        }
        let of = class(s, index)?;
        let schema = get_namespace_name(s, of.relnamespace)?.unwrap_or_default();
        let name = &of.relname;
        s.notice(if form.indisvalid {
            let text = format!(
                "cannot reindex exclusion constraint index \"{schema}.{name}\" concurrently, skipping"
            );
            warning(states::FEATURE_NOT_SUPPORTED, text)
        } else {
            let text = format!("skipping reindex of invalid index \"{schema}.{name}\"");
            warning(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
                .hint("Use DROP INDEX or REINDEX INDEX.")
        });
    }
    Ok(out)
}

/// Makes again an index, or those of a table; `false` when there are none.
pub(super) fn reindex(s: &mut Session, of: &PgClass, how: Reindex) -> SqlResult<bool> {
    let since = s.env().now();
    let one = of.relkind == RELKIND_INDEX;
    let table = if one { table_of(s, of.oid)? } else { of.oid };
    let form = class(s, table)?;
    if is_system_class(&form) {
        return Err(SqlError::unsupported("cannot reindex system catalogs concurrently"));
    }
    let txn = s.txn();
    txn.lock_table(s, table, lock::SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
    can_move(&form, how)?;
    let indexes = if one { vec![of.oid] } else { able(s, table)? };
    if indexes.is_empty() && !has_long_values(s, &form)? {
        return Ok(false);
    }
    if how.tablespace == GLOBAL_TABLESPACE {
        let name = get_tablespace_name(s, how.tablespace)?.unwrap_or_default();
        let text = format!("cannot move non-shared relation to tablespace \"{name}\"");
        return Err(SqlError::unsupported(text));
    }
    let links = *s.slot::<Links>();
    let (mut copies, mut ordering) = (Vec::with_capacity(indexes.len()), Vec::new());
    for index in &indexes {
        tell(s, *index, how)?;
        match copy(s, *index)? {
            Some(copy) => {
                (links.prepare_index)(s, copy)?;
                copies.push((*index, copy));
            }
            None => ordering.push(*index),
        }
    }
    txn.commit(s)?;
    if copies.is_empty() {
        // Once before the entries are made and once before they are looked over.
        wait_for_users(s, table, lock::SHARE)?;
        wait_for_users(s, table, lock::SHARE)?;
        txn.wait_for_older_snapshots(s)?;
    }
    // What the functions of an index run cannot change any of them.
    let pinned: Vec<Oid> =
        copies.iter().flat_map(|(index, copy)| [*index, *copy]).chain([table]).collect();
    s.slot::<TablesInUse>().hold(&pinned);
    let filled = copies.iter().try_for_each(|(_, copy)| (links.fill_index)(s, *copy));
    s.slot::<TablesInUse>().release(&pinned);
    filled?;
    begin(s)?;
    for (index, copy) in &copies {
        exchange(s, *index, *copy)?;
    }
    for index in &ordering {
        (links.renew_index)(s, *index)?;
    }
    if how.tablespace.is_valid() {
        for index in &indexes {
            let form = class(s, *index)?;
            if moves_to_tablespace(s, &form, how.tablespace)? {
                move_to_tablespace(s, *index, how.tablespace)?;
            }
        }
    }
    txn.commit(s)?;
    if copies.is_empty() {
        // Once before nobody uses the old entries and once before they go.
        wait_for_users(s, table, lock::ACCESS_EXCLUSIVE)?;
        wait_for_users(s, table, lock::ACCESS_EXCLUSIVE)?;
    }
    for (_, copy) in &copies {
        (links.leave_index)(s, *copy)?;
    }
    begin(s)?;
    let gone: Vec<_> =
        copies.iter().map(|(_, copy)| ObjectAddress::new(PgClass::CATALOG, *copy)).collect();
    let quietly = Deletion { internal: true, concurrent_lock: true, ..Deletion::default() };
    drop_objects(s, &gone, quietly)?;
    if how.verbose {
        for index in &indexes {
            let name = get_rel_name(s, *index)?.unwrap_or_default();
            done(s, &name, since);
        }
        if !one {
            let schema = get_namespace_name(s, form.relnamespace)?.unwrap_or_default();
            let text = format!("table \"{schema}.{}\" was reindexed", form.relname);
            s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
        }
    }
    Ok(true)
}

/// Waits for who has the table, in a transaction of its own. The copy of an index does it when it is filled and when it
/// goes, and an index that needs none waits for the same ones.
fn wait_for_users(s: &mut Session, table: Oid, mode: i32) -> SqlResult<()> {
    let txn = s.txn();
    // Without a snapshot: another command that waits for those who read does not wait for this one.
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    txn.wait_for_lockers(s, table, mode)?;
    txn.commit(s)
}

/// The rows of an index like another, for writing only. A primary key that can be read needs none when the rows of the table
/// are its entries.
fn copy(s: &mut Session, index: Oid) -> SqlResult<Option<Oid>> {
    let of = info(s, index)?;
    if of.indisexclusion {
        let text = "concurrent index creation for exclusion constraints is not supported";
        return Err(SqlError::unsupported(text));
    }
    let orders_table = s.slot::<Links>().orders_table;
    if of.indisprimary && of.indisvalid && orders_table(s, index)? {
        return Ok(None);
    }
    let form = class(s, index)?;
    let schema = form.relnamespace;
    let name = choose_relation_name(s, &form.relname, None, "ccnew", schema, false)?;
    let oid = new_oid::<PgClass>(s)?;
    let form = PgClass { oid, relname: name, relfilenode: oid, relispartition: false, ..form };
    add(s, &form)?;
    for column in forms::<PgAttribute>(s, &[(pg_attribute::ATTRELID, index.into())])? {
        add(s, &PgAttribute { attrelid: oid, ..column })?;
    }
    let keys = of.indkey.0.clone();
    let table = of.indrelid;
    let copy = PgIndex {
        indexrelid: oid,
        indisprimary: false,
        indisclustered: false,
        indisreplident: false,
        indimmediate: true,
        indisvalid: false,
        indisready: false,
        indislive: true,
        ..of
    };
    add(s, &copy)?;
    let own = ObjectAddress::new(PgClass::CATALOG, oid);
    let mut on: Vec<_> =
        keys.iter().filter(|n| **n != 0).map(|n| ObjectAddress::column(table, *n)).collect();
    if on.is_empty() {
        on.push(ObjectAddress::new(PgClass::CATALOG, table));
    }
    record_unique(s, own, on, DependencyType::Auto)?;
    let filter = [(pg_depend::CLASSID, PgClass::CATALOG.into()), (pg_depend::OBJID, index.into())];
    let normal = DependencyType::Normal as u8;
    let needs = forms::<PgDepend>(s, &filter)?.into_iter().filter(|d| d.deptype == normal);
    let needs = needs.map(|d| ObjectAddress {
        catalog: d.refclassid,
        object: d.refobjid,
        sub: d.refobjsubid,
    });
    record_unique(s, own, needs.collect(), DependencyType::Normal)?;
    increment(s)?;
    Ok(Some(oid))
}

/// Gives an index the entries of its copy, which it can read from now on, and the old ones to the copy.
fn exchange(s: &mut Session, index: Oid, copy: Oid) -> SqlResult<()> {
    let (mut one, mut other) = (class(s, index)?, class(s, copy)?);
    std::mem::swap(&mut one.relfilenode, &mut other.relfilenode);
    save(s, &one)?;
    save(s, &other)?;
    let (mut one, mut other) = (info(s, index)?, info(s, copy)?);
    std::mem::swap(&mut one.indisvalid, &mut other.indisvalid);
    std::mem::swap(&mut one.indisready, &mut other.indisready);
    std::mem::swap(&mut one.indislive, &mut other.indislive);
    save(s, &one)?;
    save(s, &other)?;
    increment(s)
}
