//! Translated from commands/repack.c of the reference (see NOTICE): `CLUSTER` and `REPACK`. The rows stay in the order
//! of their key, so `CLUSTER` only leaves written which index it was, and `REPACK` fills the indexes again.

use std::rc::Rc;

use teseladb_rel_catalog::acl::{class_check, relation_kind, require};
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{
    get_index_isclustered, get_rel_name, get_rel_relkind, get_relname_relid,
};
use teseladb_rel_catalog::namespace::{Lookup, is_temp_namespace, range_var_relid};
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::ids::{pg_am, pg_class, pg_index};
use teseladb_rel_core::services::{Isolation, WaitPolicy};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{CacheId, Datum, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_ddl::define;
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::{ACL_MAINTAIN, RangeVar, RepackCommand, RepackStmt};

use super::{
    can_maintain, columns, count, gather_indexes, is_of_another, is_populated, rebuild_indexes,
    unknown_option, warning,
};
use crate::analyze::{self, Options};
use crate::index::class::written;
use crate::online::{alone, at_a_snapshot};
use crate::table::is_system;
use teseladb_rel_ddl::restricted::as_owner;

/// The name of the form that does not stop who writes.
const CONCURRENTLY: &str = "REPACK (CONCURRENTLY)";

/// What a command is asked for.
#[derive(Clone, Copy, Default)]
struct Asked {
    repack: bool,
    verbose: bool,
    analyze: bool,
    concurrently: bool,
}

impl Asked {
    fn command(self) -> &'static str {
        if self.repack { "REPACK" } else { "CLUSTER" }
    }

    fn mode(self) -> i32 {
        if self.concurrently { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::ACCESS_EXCLUSIVE }
    }
}

fn not_ready(text: String) -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
}

fn asked(s: &mut Session, stmt: &RepackStmt, text: &str) -> SqlResult<Asked> {
    let repack = stmt.command == RepackCommand::RepackCommandRepack;
    let mut to = Asked { repack, ..Asked::default() };
    let only_repack = |name: &str| {
        let refused = format!("{name} option not supported for CLUSTER");
        if repack { Ok(()) } else { Err(SqlError::unsupported(refused)) }
    };
    for option in define::options(&stmt.params)? {
        match define::name(option) {
            "verbose" => to.verbose = define::boolean(s, option)?,
            "analyze" | "analyse" => {
                only_repack("ANALYZE")?;
                to.analyze = define::boolean(s, option)?;
            }
            "concurrently" => {
                only_repack("CONCURRENTLY")?;
                to.concurrently = define::boolean(s, option)?;
            }
            other => return Err(unknown_option(to.command(), other).at(text, option.location)),
        }
    }
    Ok(to)
}

/// `ExecRepack`.
pub(super) fn execute(s: &mut Session, stmt: &RepackStmt, text: &str, top: bool) -> SqlResult<()> {
    let to = asked(s, stmt, text)?;
    let prevent = s.slot::<OutsideBlocks>().0;
    if to.concurrently {
        prevent(s, top, CONCURRENTLY)?;
    } else if to.analyze {
        prevent(s, top, "REPACK (ANALYZE)")?;
    }
    let mut whole = None;
    if let Some(relation) = &stmt.relation {
        if !to.analyze && !relation.va_cols.is_empty() {
            let text = "ANALYZE option must be specified when a column list is provided";
            return Err(SqlError::unsupported(text));
        }
        let var = relation.relation.as_deref();
        let var = var.ok_or_else(|| SqlError::internal("a table to repack has no name"))?;
        let mut check =
            |s: &mut Session, var: &RangeVar, found: Oid, _: Oid| maintains(s, var, found);
        let how = Lookup { lock: to.mode(), ..Lookup::default() };
        let table = range_var_relid(s, var, how, Some(&mut check))?;
        let rel = s.relation(table)?;
        if is_of_another(s, &rel)? {
            return Err(of_another(to));
        }
        if rel.kind != pg_class::RELKIND_PARTITIONED_TABLE {
            return one(s, stmt, &rel, to);
        }
        whole = Some(rel);
    }
    if to.analyze {
        let text = "cannot execute REPACK (ANALYZE) on multiple tables";
        return Err(SqlError::unsupported(text));
    }
    if to.concurrently {
        return Err(if whole.is_some() {
            SqlError::unsupported(format!("{CONCURRENTLY} is not supported for partitioned tables"))
                .hint("Consider running the command on individual partitions.")
        } else {
            SqlError::unsupported(format!("{CONCURRENTLY} requires an explicit table name"))
        });
    }
    prevent(s, top, to.command())?;
    let marked = whole.is_none();
    let tables = match whole {
        None => every(s, to, stmt.usingindex)?,
        Some(rel) => parts(s, stmt, &rel, to)?,
    };
    let txn = s.txn();
    txn.commit(s)?;
    let done = tables
        .into_iter()
        .try_for_each(|(table, index)| alone(s, |s| again(s, (table, index), to, marked)));
    done.and(txn.begin(s, Isolation::ReadCommitted, false, false))
}

fn of_another(to: Asked) -> SqlError {
    let command = to.command();
    SqlError::unsupported(format!("cannot execute {command} on temporary tables of other sessions"))
}

/// `RangeVarCallbackMaintainsTable`.
fn maintains(s: &mut Session, var: &RangeVar, table: Oid) -> SqlResult<()> {
    if !table.is_valid() {
        return Ok(());
    }
    let name = var.relname.as_deref().unwrap_or_default();
    let kind = get_rel_relkind(s, table)?;
    if !matches!(
        kind,
        pg_class::RELKIND_RELATION
            | pg_class::RELKIND_TOASTVALUE
            | pg_class::RELKIND_MATVIEW
            | pg_class::RELKIND_PARTITIONED_TABLE
    ) {
        let text = format!("\"{name}\" is not a table or materialized view");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    let user = s.user;
    require(class_check(s, table, user, ACL_MAINTAIN)?, relation_kind(kind), name)
}

/// The rest of `process_single_relation`: a table with rows of its own.
fn one(s: &mut Session, stmt: &RepackStmt, rel: &Rc<Relation>, to: Asked) -> SqlResult<()> {
    let index = chosen_index(s, stmt, rel)?;
    if index.is_valid() {
        check_clusterable(s, rel, index)?;
    }
    work(s, rel, index, to)?;
    if to.analyze {
        let txn = s.txn();
        txn.commit(s)?;
        txn.begin(s, Isolation::ReadCommitted, false, false)?;
        txn.lock_table(s, rel.oid, lock::SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
        let catalog = s.catalog();
        if catalog.relation(s, rel.oid)?.is_none() {
            return Ok(());
        }
        let columns = stmt.relation.as_ref().and_then(|r| columns(&r.va_cols));
        let options = Options { columns, verbose: to.verbose, ..Options::default() };
        at_a_snapshot(s, |s| analyze::relation(s, rel.oid, &options))?;
    }
    Ok(())
}

/// `determine_clustered_index`: the one named, or the one of the last time; 0 when none is asked for.
fn chosen_index(s: &mut Session, stmt: &RepackStmt, rel: &Relation) -> SqlResult<Oid> {
    if let Some(name) = &stmt.indexname {
        let found = get_relname_relid(s, name, rel.namespace)?;
        if !found.is_valid() {
            let text = format!("index \"{name}\" for table \"{}\" does not exist", rel.name);
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        return Ok(found);
    }
    if !stmt.usingindex {
        return Ok(Oid::INVALID);
    }
    for index in &rel.indexes {
        if get_index_isclustered(s, *index)? {
            return Ok(*index);
        }
    }
    let text = format!("there is no previously clustered index for table \"{}\"", rel.name);
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

/// `check_index_is_clusterable`.
fn check_clusterable(s: &mut Session, table: &Relation, index: Oid) -> SqlResult<()> {
    let rel = s.relation(index)?;
    let info = rel.index.as_ref().filter(|_| rel.table == table.oid);
    let Some(info) = info else {
        let text = format!("\"{}\" is not an index for table \"{}\"", rel.name, table.name);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    };
    // `amclusterable`.
    let refused = if !matches!(info.method, pg_am::BTREE_AM_OID | pg_am::GIST_AM_OID) {
        let why = "because access method does not support clustering";
        format!("cannot cluster on index \"{}\" {why}", rel.name)
    } else if info.row.get(pg_index::INDPRED).is_some() {
        format!("cannot cluster on partial index \"{}\"", rel.name)
    } else if !info.row.need(pg_index::INDISVALID)?.as_bool()? {
        format!("cannot cluster on invalid index \"{}\"", rel.name)
    } else {
        return Ok(());
    };
    Err(SqlError::unsupported(refused))
}

/// `repack_is_permitted_for_relation`.
fn is_permitted(s: &mut Session, table: Oid, to: Asked) -> SqlResult<bool> {
    let Some(name) = get_rel_name(s, table)? else { return Ok(false) };
    if can_maintain(s, table)? {
        return Ok(true);
    }
    let text = format!("permission denied to execute {} on \"{name}\", skipping it", to.command());
    s.notice(warning(states::WARNING, text));
    Ok(false)
}

/// A table and the index to order it by, or 0.
type Chosen = (Oid, Oid);

/// `get_tables_to_repack`: every table of the database, or those ordered by an index before.
fn every(s: &mut Session, to: Asked, by_index: bool) -> SqlResult<Vec<Chosen>> {
    let catalog = s.catalog();
    let mut found = Vec::new();
    if by_index {
        for row in catalog.scan(s, pg_index::INDEX_RELATION_ID, &[])? {
            if row.need(pg_index::INDISCLUSTERED)?.as_bool()? {
                found.push((row.oid(pg_index::INDRELID)?, row.oid(pg_index::INDEXRELID)?));
            }
        }
    } else {
        for row in catalog.scan(s, pg_class::RELATION_RELATION_ID, &[])? {
            let kind = row.need(pg_class::RELKIND)?.as_char()?;
            if matches!(kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW) {
                found.push((row.oid(pg_class::OID)?, Oid::INVALID));
            }
        }
    }
    let mut out = Vec::new();
    for (table, index) in found {
        let Some(class) = s.lookup(CacheId::Reloid, &[table.into()])? else { continue };
        let persistence = class.need(pg_class::RELPERSISTENCE)?.as_char()?;
        if persistence == pg_class::RELPERSISTENCE_TEMP
            && !is_temp_namespace(s, class.oid(pg_class::RELNAMESPACE)?)
            || !is_permitted(s, table, to)?
        {
            continue;
        }
        out.push((table, index));
    }
    Ok(out)
}

/// `get_tables_to_repack_partitioned`: the partitions with rows of their own.
fn parts(
    s: &mut Session,
    stmt: &RepackStmt,
    rel: &Rc<Relation>,
    to: Asked,
) -> SqlResult<Vec<Chosen>> {
    let mut out = Vec::new();
    if !stmt.usingindex {
        for (part, _) in all_inheritors(s, rel.oid, 0)? {
            if get_rel_relkind(s, part)? == pg_class::RELKIND_RELATION && is_permitted(s, part, to)?
            {
                out.push((part, Oid::INVALID));
            }
        }
        return Ok(out);
    }
    if stmt.indexname.is_none() {
        let name = &rel.name;
        return Err(not_ready(if to.repack {
            format!(
                "cannot execute REPACK on partitioned table \"{name}\" USING INDEX with no index name"
            )
        } else {
            format!("there is no previously clustered index for table \"{name}\"")
        }));
    }
    let index = chosen_index(s, stmt, rel)?;
    check_clusterable(s, rel, index)?;
    for (part, _) in all_inheritors(s, index, 0)? {
        if get_rel_relkind(s, part)? != pg_class::RELKIND_INDEX {
            continue;
        }
        let Some(row) = s.lookup(CacheId::Indexrelid, &[part.into()])? else { continue };
        let table = row.oid(pg_index::INDRELID)?;
        if is_permitted(s, table, to)? {
            out.push((table, part));
        }
    }
    Ok(out)
}

/// One of several tables, once locked: it can have changed since it was chosen.
fn again(s: &mut Session, (table, index): Chosen, to: Asked, marked: bool) -> SqlResult<()> {
    s.txn().lock_table(s, table, to.mode(), WaitPolicy::Block)?;
    let catalog = s.catalog();
    let Some(rel) = catalog.relation(s, table)? else { return Ok(()) };
    if !matches!(rel.kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW)
        || !is_permitted(s, table, to)?
        || is_of_another(s, &rel)?
    {
        return Ok(());
    }
    if index.is_valid() {
        if s.lookup(CacheId::Indexrelid, &[index.into()])?.is_none()
            || marked && !get_index_isclustered(s, index)?
        {
            return Ok(());
        }
        // The first time it was of the table asked for, whose index this is a part of.
        check_clusterable(s, &rel, index)?;
    }
    work(s, &rel, index, to)
}

/// `cluster_rel`.
fn work(s: &mut Session, rel: &Rc<Relation>, index: Oid, to: Asked) -> SqlResult<()> {
    s.check()?;
    if to.concurrently {
        check_concurrently(s, rel)?;
    }
    if to.repack {
        check_indexes(s, rel)?;
    }
    if index.is_valid() && rel.row.need(pg_class::RELISSHARED)?.as_bool()? {
        let what = if to.repack { "REPACK ... USING INDEX" } else { "CLUSTER" };
        let text = format!("cannot execute {what} on a shared catalog");
        return Err(SqlError::unsupported(text).detail(
            "Marking an index as clustered on a shared catalog would only take effect in the current database.",
        ));
    }
    check_not_in_use(s, rel.oid, &rel.name, to.command())?;
    if to.repack
        && index.is_valid()
        && is_system(rel)
        && !s.guc.on("allow_system_table_mods", false)
        && !get_index_isclustered(s, index)?
    {
        let text = format!("permission denied: \"{}\" is a system catalog", rel.name);
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).detail(
            "System catalogs can only be clustered by the index they're already clustered on, if any, unless \"allow_system_table_mods\" is enabled.",
        ));
    }
    if !is_populated(rel)? {
        return Ok(());
    }
    let owner = rel.row.oid(pg_class::RELOWNER)?;
    as_owner(s, owner, |s| {
        if index.is_valid() {
            mark(s, rel, index)?;
        }
        match (to.repack, to.concurrently) {
            (true, false) => rebuild_indexes(s, rel, to.verbose)?,
            (true, true) => gather_indexes(s, rel)?,
            _ => {}
        }
        count(s, rel)
    })
}

/// `mark_index_clustered`: at most one index of a table is.
fn mark(s: &mut Session, rel: &Relation, index: Oid) -> SqlResult<()> {
    let catalog = s.catalog();
    for oid in &rel.indexes {
        let row = s.need(CacheId::Indexrelid, &[(*oid).into()])?;
        if row.need(pg_index::INDISCLUSTERED)?.as_bool()? != (*oid == index) {
            let new = row.with(pg_index::INDISCLUSTERED, Some((*oid == index).into()));
            catalog.update(s, pg_index::INDEX_RELATION_ID, new)?;
        }
    }
    s.txn().command_counter_increment(s)
}

/// `check_index_requirements`.
fn check_indexes(s: &mut Session, rel: &Relation) -> SqlResult<()> {
    let mut invalid = Vec::new();
    for index in &rel.indexes {
        let index = s.relation(*index)?;
        let valid = index.index.as_ref().map(|i| i.row.need(pg_index::INDISVALID)?.as_bool());
        if valid.transpose()? == Some(false) {
            invalid.push(format!("\"{}\"", index.name));
        }
    }
    let why = match invalid.len() {
        0 => return Ok(()),
        1 => "An invalid index cannot be processed correctly",
        _ => "Some invalid indexes cannot be processed correctly",
    };
    Err(not_ready(format!("cannot execute REPACK on relation \"{}\"", rel.name))
        .detail(format!("{why}: {}.", invalid.join(", ")))
        .hint("Use DROP INDEX or REINDEX."))
}

/// `check_concurrent_repack_requirements`.
fn check_concurrently(s: &mut Session, rel: &Relation) -> SqlResult<()> {
    if s.guc.get("wal_level") == Some("minimal") {
        let text = format!("cannot execute {CONCURRENTLY} in this configuration");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text)
            .detail("This operation requires \"wal_level\" to be set to \"replica\" or higher."));
    }
    let text = format!("cannot execute {CONCURRENTLY} on relation \"{}\"", rel.name);
    let unsupported = |why: &str| Err(SqlError::unsupported(text.clone()).detail(why));
    if is_system(rel) {
        return unsupported("This operation is not supported for system catalogs.");
    }
    let options = written(rel.row.get(pg_class::RELOPTIONS))?;
    let catalog = options.iter().find(|(name, _)| name == "user_catalog_table");
    if catalog.is_some_and(|(_, value)| matches!(&**value, "true" | "on" | "yes" | "1")) {
        return unsupported("This operation is not supported for user catalog tables.");
    }
    if rel.kind == pg_class::RELKIND_TOASTVALUE {
        return unsupported("This operation is not supported for TOAST tables.");
    }
    let of = |column: i16| rel.row.need(column).and_then(Datum::as_char);
    if of(pg_class::RELPERSISTENCE)? != pg_class::RELPERSISTENCE_PERMANENT {
        let why = "This operation is only supported for permanent relations.";
        return Err(not_ready(text).detail(why));
    }
    if rel.kind == pg_class::RELKIND_MATVIEW {
        return unsupported(&relkind_not_supported(rel.kind));
    }
    let identity = of(pg_class::RELREPLIDENT)?;
    let (nothing, full) = (pg_class::REPLICA_IDENTITY_NOTHING, pg_class::REPLICA_IDENTITY_FULL);
    if identity == nothing || identity == full {
        let what = if identity == full { "FULL" } else { "NOTHING" };
        let why = format!("This operation does not support tables with REPLICA IDENTITY {what}.");
        return Err(not_ready(text).detail(why));
    }
    let mut deferrable = false;
    for index in &rel.indexes {
        let index = s.relation(*index)?;
        let Some(info) = &index.index else { continue };
        let flag = |column: i16| info.row.need(column).and_then(Datum::as_bool);
        if identity == pg_class::REPLICA_IDENTITY_INDEX {
            if flag(pg_index::INDISREPLIDENT)? {
                return Ok(());
            }
        } else if info.primary && flag(pg_index::INDISVALID)? {
            if flag(pg_index::INDIMMEDIATE)? {
                return Ok(());
            }
            deferrable = true;
        }
    }
    if deferrable {
        return unsupported("This operation does not support deferrable primary keys.")
            .map_err(|e| e.hint("Use ALTER TABLE ... REPLICA IDENTITY USING INDEX to designate another index as replica identity."));
    }
    Err(not_ready(text).detail(format!("Relation \"{}\" has no identity index.", rel.name)))
}
