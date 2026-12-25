//! Translated from `DefineIndex` of commands/indexcmds.c of the reference (see NOTICE): `CREATE INDEX`, and the indexes of the
//! constraints.

mod columns;
mod concurrent;
mod constraint;
mod create;
mod long_values;
mod names;
mod partitions;
mod reindex;
mod remove;
#[cfg(test)]
mod tests;

pub use columns::{operator_of_class, resolve_class};
pub(crate) use constraint::use_as_constraint;
pub use names::choose_relation_name;
pub use reindex::reindex;
pub(crate) use remove::drop_index;

use teseladb_rel_catalog::access_method::index_method;
use teseladb_rel_catalog::acl::{object_check, require};
use teseladb_rel_catalog::bootstrap::GLOBAL_TABLESPACE;
use teseladb_rel_catalog::dependency::check_types_of_expression;
use teseladb_rel_catalog::forms::{Form, PgAm, PgClass, PgNamespace};
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_relkind};
use teseladb_rel_catalog::namespace::{Lookup, is_other_temp_namespace, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::pg_index;
use teseladb_rel_core::services::{Built, Isolation, WaitPolicy};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::partition::partition_desc;
use teseladb_rel_nodes::{ACL_CREATE, Bitmapset, IndexElem, IndexStmt, Node, ObjectType};
use teseladb_rel_plan::util::make::ands_implicit;
use teseladb_rel_plan::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

use crate::comment::set_comment;
use crate::links::Links;
use crate::reloptions;
use crate::restricted::{as_owner, with_safe_path};
use crate::rows::{class, column, save_in_place};
use crate::table::owns_relation;
use crate::tablespace;
use columns::{Reading, Shape, is_mutable, read_columns};
use create::{NewIndex, create};

/// The most columns an index can have: `INDEX_MAX_KEYS`.
const MAX_COLUMNS: usize = 32;
/// The method of the geometric types before there was another, and the one it stands for.
const OLD_METHOD: (&str, &str) = ("rtree", "gist");
/// The bytes of a page, which is how the sizes of the relations are said.
const PAGE: u64 = 8192;

/// Whose index is made, and what is looked at before.
#[derive(Clone, Copy, Debug, Default)]
pub struct Defining<'a> {
    /// The identifier the index will have, or 0 for a new one.
    pub oid: Oid,
    /// The index of the partitioned table it is a part of, or 0.
    pub parent: Oid,
    /// The constraint of that index, or 0.
    pub parent_constraint: Oid,
    /// Whether it comes from an `ALTER TABLE`.
    pub is_alter_table: bool,
    /// Whether the user has to have the right to make things in the schema and in the tablespace.
    pub check_rights: bool,
    /// Whether nothing else of the session can be using the table.
    pub check_not_in_use: bool,
    /// Whether it is left empty.
    pub skip_build: bool,
    /// The text of the statement.
    pub text: &'a str,
}

/// What the messages call the constraint of an index.
fn constraint_name(stmt: &IndexStmt) -> &'static str {
    match (stmt.primary, stmt.unique) {
        (true, _) => "PRIMARY KEY",
        (false, true) => "UNIQUE",
        (false, false) => "EXCLUDE",
    }
}

fn no_unique_with_foreign_tables(table: &str) -> SqlError {
    let text = format!("cannot create unique index on partitioned table \"{table}\"");
    SqlError::new(states::WRONG_OBJECT_TYPE, text)
        .detail(format!("Table \"{table}\" contains partitions that are foreign tables."))
}

/// `CREATE INDEX`. `top` is whether the client sent it by itself.
pub fn create_index(
    s: &mut Session,
    stmt: &IndexStmt,
    text: &str,
    top: bool,
) -> SqlResult<ObjectAddress> {
    if stmt.concurrent {
        let prevent = s.slot::<OutsideBlocks>().0;
        prevent(s, top, "CREATE INDEX CONCURRENTLY")?;
    }
    let mode = if stmt.concurrent { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::SHARE };
    let name = stmt.relation.as_deref().ok_or_else(|| SqlError::internal("no relation"))?;
    let how = Lookup { lock: mode, ..Lookup::default() };
    let table =
        range_var_relid(s, name, how, Some(&mut |s, var, found, _| owns_relation(s, var, found)))?;
    if name.inh && get_rel_relkind(s, table)? == RELKIND_PARTITIONED_TABLE {
        // All are locked before any is changed.
        for (part, _) in all_inheritors(s, table, mode)? {
            let kind = get_rel_relkind(s, part)?;
            if kind == RELKIND_FOREIGN_TABLE && (stmt.unique || stmt.primary) {
                return Err(no_unique_with_foreign_tables(
                    name.relname.as_deref().unwrap_or_default(),
                ));
            }
        }
    }
    let kind = get_rel_relkind(s, table)?;
    if matches!(kind, RELKIND_INDEX | RELKIND_PARTITIONED_INDEX) {
        let name = name.relname.as_deref().unwrap_or_default();
        let text = format!("cannot open relation \"{name}\"");
        return Err(
            SqlError::new(states::WRONG_OBJECT_TYPE, text).detail(relkind_not_supported(kind))
        );
    }
    let analyse = s.slot::<Definitions>().index;
    let ready = analyse(s, table, stmt, text)?;
    let how = Defining {
        is_alter_table: stmt.transformed,
        check_rights: true,
        check_not_in_use: true,
        text,
        ..Defining::default()
    };
    let index = define_index(s, table, &ready, how)?;
    Ok(ObjectAddress::new(PgClass::CATALOG, index))
}

/// The columns the statement writes: those of the key and those only included.
fn written(stmt: &IndexStmt) -> SqlResult<Vec<IndexElem>> {
    let mut out = Vec::new();
    for node in stmt.index_params.iter().chain(&stmt.index_including_params) {
        let Node::IndexElem(column) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        out.push((**column).clone());
    }
    if stmt.index_params.is_empty() {
        let text = "must specify at least one column";
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
    }
    if out.len() > MAX_COLUMNS {
        let text = format!("cannot use more than {MAX_COLUMNS} columns in an index");
        return Err(SqlError::new(states::TOO_MANY_COLUMNS, text));
    }
    Ok(out)
}

fn check_table(s: &mut Session, table: &PgClass, stmt: &IndexStmt, how: Defining) -> SqlResult<()> {
    let name = &table.relname;
    if !matches!(table.relkind, RELKIND_RELATION | RELKIND_MATVIEW | RELKIND_PARTITIONED_TABLE) {
        let text = format!("cannot create index on relation \"{name}\"");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
            .detail(relkind_not_supported(table.relkind)));
    }
    if table.relkind == RELKIND_PARTITIONED_TABLE && stmt.concurrent {
        let text = format!("cannot create index on partitioned table \"{name}\" concurrently");
        return Err(SqlError::unsupported(text));
    }
    if table.relpersistence == RELPERSISTENCE_TEMP
        && is_other_temp_namespace(s, table.relnamespace)?
    {
        let text = "cannot create indexes on temporary tables of other sessions";
        return Err(SqlError::unsupported(text));
    }
    if how.check_not_in_use {
        check_not_in_use(s, table.oid, name, "CREATE INDEX")?;
    }
    if how.check_rights {
        let (schema, user) = (table.relnamespace, s.user);
        let result = object_check(s, PgNamespace::CATALOG, schema, user, ACL_CREATE)?;
        let name = get_namespace_name(s, schema)?.unwrap_or_default();
        require(result, ObjectType::ObjectSchema, &name)?;
    }
    Ok(())
}

fn choose_tablespace(
    s: &mut Session,
    table: &PgClass,
    stmt: &IndexStmt,
    how: Defining,
) -> SqlResult<Oid> {
    let partitioned = table.relkind == RELKIND_PARTITIONED_TABLE;
    let chosen = match &stmt.table_space {
        Some(name) => {
            let found = tablespace::tablespace_oid(s, name, false)?;
            if partitioned && found == tablespace::of_database(s)? {
                return Err(tablespace::not_for_partitioned());
            }
            found
        }
        // An index that is made again stays where it was, wherever the new ones go.
        None if stmt.reset_default_tblspc && table.relpersistence != RELPERSISTENCE_TEMP => {
            Oid::INVALID
        }
        None => tablespace::default_tablespace(s, table.relpersistence, partitioned)?,
    };
    if how.check_rights {
        tablespace::can_create(s, chosen)?;
    }
    if table.relisshared {
        return Ok(GLOBAL_TABLESPACE);
    }
    if chosen == GLOBAL_TABLESPACE {
        let text = "only shared relations can be placed in pg_global tablespace";
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    Ok(chosen)
}

/// The access method an index asks for.
fn access_method(s: &mut Session, stmt: &IndexStmt) -> SqlResult<PgAm> {
    let name = stmt.access_method.as_deref().unwrap_or_default();
    let mut row = s.lookup(CacheId::Amname, &[name.into()])?;
    if row.is_none() && name == OLD_METHOD.0 {
        let text = "substituting access method \"gist\" for obsolete method \"rtree\"";
        s.notice(SqlError::notice(text));
        row = s.lookup(CacheId::Amname, &[OLD_METHOD.1.into()])?;
    }
    let row = row.ok_or_else(|| {
        let text = format!("access method \"{name}\" does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })?;
    PgAm::of(&row)
}

/// Fails if the columns of an index are of those no index can have.
fn check_columns(s: &mut Session, table: Oid, stmt: &IndexStmt, shape: &Shape) -> SqlResult<()> {
    let mut used = Bitmapset::default();
    for node in shape.expressions.iter().chain(&shape.predicate) {
        pull_varattnos(node, 1, &mut used)?;
    }
    let used: Vec<i16> =
        used.iter().map(|n| n as i16 + FIRST_LOW_INVALID_ATTRIBUTE as i16).collect();
    if shape.columns.iter().chain(&used).any(|n| *n < 0) {
        return Err(SqlError::unsupported("index creation on system columns is not supported"));
    }
    let direct = shape.columns.iter().map(|n| (*n, stmt.primary));
    for (number, primary) in direct.chain(used.iter().map(|n| (*n, false))) {
        if number == 0 || column(s, table, number)?.attgenerated != ATTRIBUTE_GENERATED_VIRTUAL {
            continue;
        }
        let what = match (primary, stmt.isconstraint) {
            (true, _) => "primary keys",
            (false, true) => "unique constraints",
            (false, false) => "indexes",
        };
        let text = format!("{what} on virtual generated columns are not supported");
        return Err(SqlError::unsupported(text));
    }
    Ok(())
}

/// Makes an index of a table, from its statement already analysed, and gives its identifier: 0 if there was one with its
/// name and the statement does not mind.
pub fn define_index(
    s: &mut Session,
    table: Oid,
    stmt: &IndexStmt,
    how: Defining,
) -> SqlResult<Oid> {
    s.check_stack()?;
    let of = class(s, table)?;
    let concurrent = stmt.concurrent && of.relpersistence != RELPERSISTENCE_TEMP;
    let stmt = &IndexStmt { concurrent, ..stmt.clone() };
    let columns = written(stmt)?;
    let mode = if concurrent { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::SHARE };
    s.txn().lock_table(s, table, mode, WaitPolicy::Block)?;
    check_table(s, &of, stmt, how)?;
    let partitioned = of.relkind == RELKIND_PARTITIONED_TABLE;
    let tablespace = choose_tablespace(s, &of, stmt, how)?;
    let names = names::column_names(&columns);
    let name = match &stmt.idxname {
        Some(name) => name.clone(),
        None => names::choose_index_name(s, &of.relname, of.relnamespace, &names, stmt)?,
    };
    let am = access_method(s, stmt)?;
    let method = index_method(s, am.amhandler)?;
    check_method(stmt, &am, method)?;
    if let Some(node) = &stmt.where_clause
        && is_mutable(s, of.relowner, node)?
    {
        let text = "functions in index predicate must be marked IMMUTABLE";
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
    }
    let options = reloptions::changed(s, Vec::new(), &stmt.options, None, &[], false, false)?;
    reloptions::check_index(s, am.amhandler, &options)?;
    let reading = Reading {
        table,
        owner: of.relowner,
        am: &am,
        method,
        is_constraint: stmt.isconstraint,
        without_overlaps: stmt.iswithoutoverlaps,
        text: how.text,
    };
    let key = stmt.index_params.len();
    let mut shape = read_columns(s, reading, &columns, key, &stmt.exclude_op_names)?;
    shape.predicate = ands_implicit(stmt.where_clause.clone());
    if how.check_rights {
        let user = s.user;
        with_safe_path(s, |s| {
            let nodes = shape.expressions.iter().chain(&shape.predicate);
            nodes.into_iter().try_for_each(|node| check_types_of_expression(s, node, table, user))
        })?;
    }
    if stmt.primary {
        let distinct = stmt.nulls_not_distinct;
        constraint::check_primary_key(s, &of, &shape, distinct, how.is_alter_table)?;
    }
    if partitioned && (stmt.unique || !shape.exclusions.is_empty()) {
        partitions::check_unique(s, table, stmt, &shape)?;
    }
    check_columns(s, table, stmt, &shape)?;
    let recurse = stmt.relation.as_ref().is_none_or(|r| r.inh);
    let whole = !partitioned || recurse || partition_desc(s, table, true)?.oids.is_empty();
    let new = NewIndex {
        stmt,
        table: &of,
        name: &name,
        names: &names,
        shape: &shape,
        am: am.oid,
        method,
        tablespace,
        options,
        oid: how.oid,
        parent: how.parent,
        parent_constraint: how.parent_constraint,
        valid: whole && !concurrent,
        ready: !concurrent,
    };
    let (index, constraint) = create(s, &new)?;
    if !index.is_valid() {
        return Ok(index);
    }
    check_class_options(s, &of, method.options_function, &shape)?;
    if let Some(text) = &stmt.idxcomment {
        set_comment(s, ObjectAddress::new(PgClass::CATALOG, index), Some(text))?;
    }
    if partitioned || how.skip_build || concurrent {
        note_index(s, table)?;
    } else {
        build(s, &of, index)?;
    }
    if partitioned && recurse {
        partitions::define_parts(s, table, index, constraint, stmt, how)?;
    }
    if concurrent {
        finish(s, index)?;
    }
    Ok(index)
}

fn check_method(
    stmt: &IndexStmt,
    am: &PgAm,
    method: teseladb_rel_catalog::access_method::IndexMethod,
) -> SqlResult<()> {
    let exclusion = !stmt.exclude_op_names.is_empty() || stmt.iswithoutoverlaps;
    let what = if stmt.unique && !stmt.iswithoutoverlaps && !method.unique {
        "unique indexes"
    } else if !stmt.index_including_params.is_empty() && !method.include {
        "included columns"
    } else if stmt.index_params.len() > 1 && !method.several_columns {
        "multicolumn indexes"
    } else if exclusion && !method.one_by_one {
        "exclusion constraints"
    } else if stmt.iswithoutoverlaps && am.amname != OLD_METHOD.1 {
        "WITHOUT OVERLAPS constraints"
    } else {
        return Ok(());
    };
    let name = &am.amname;
    Err(SqlError::unsupported(format!("access method \"{name}\" does not support {what}")))
}

/// Runs the functions that read the options of the classes, which fail for those they do not know.
fn check_class_options(
    s: &mut Session,
    table: &PgClass,
    function: i16,
    shape: &Shape,
) -> SqlResult<()> {
    for (class, options) in shape.classes.iter().zip(&shape.class_options) {
        if !options.is_empty() {
            as_owner(s, table.relowner, |s| reloptions::check_class(s, *class, function, options))?;
        }
    }
    Ok(())
}

/// Says in the row of a table that it has some index. It is no harm if it ends without any, and others can make theirs
/// meanwhile.
fn note_index(s: &mut Session, table: Oid) -> SqlResult<()> {
    save_in_place(s, table, &|form| PgClass { relhasindex: true, ..form.clone() })?;
    increment(s)
}

/// Fills an index, and says in the rows of the table and of the index how large they are.
pub(crate) fn build(s: &mut Session, table: &PgClass, index: Oid) -> SqlResult<()> {
    let of_table = s.relation(table.oid)?;
    let of_index = s.relation(index)?;
    let store = s.store();
    let built = as_owner(s, table.relowner, |s| store.build_index(s, &of_table, &of_index))?;
    increment(s)?;
    note_built(s, (table.oid, index), built)
}

/// `index_update_stats` for a table and the index that has been filled from it: what was counted then, which is all there is
/// to know while the transaction that wrote it has not ended.
pub fn note_built(
    s: &mut Session,
    (table, index): (Oid, Oid),
    built: Option<Built>,
) -> SqlResult<()> {
    let of = [(table, true, built.map(|b| b.table)), (index, false, built.map(|b| b.index))];
    for (oid, has_index, count) in of {
        let relation = s.relation(oid)?;
        let place = s.store().placement(s, &relation)?;
        let known = (place.rows > 0.0).then_some(place.rows);
        let rows = count.map(|n| n as f64).or(known);
        let form = class(s, oid)?;
        let rows = rows.filter(|_| lets_count(s, &form));
        let relpages = i32::try_from(place.bytes.div_ceil(PAGE)).unwrap_or(i32::MAX);
        save_in_place(s, oid, &|form| {
            let form = PgClass { relhasindex: has_index, ..form.clone() };
            // An empty table that nobody has counted stays so: `CREATE TABLE` makes its indexes too.
            match rows.filter(|rows| *rows > 0.0 || form.reltuples >= 0.0) {
                Some(rows) => PgClass { relpages, reltuples: rows as f32, ..form },
                None => form,
            }
        })?;
    }
    increment(s)
}

/// Whether the rows of a relation can be counted without being asked: those of a table that the node does not analyze by
/// itself are as its user left them, which may be those of a copy.
fn lets_count(s: &Session, form: &PgClass) -> bool {
    if !matches!(form.relkind, RELKIND_RELATION | RELKIND_TOASTVALUE | RELKIND_MATVIEW) {
        return true;
    }
    let options = form.reloptions.as_deref().unwrap_or_default();
    let refused = |v: &str| matches!(v, "false" | "off" | "no" | "0");
    s.guc.on("autovacuum", true)
        && !reloptions::value(options, "autovacuum_enabled").is_some_and(refused)
}

/// Begins a transaction in the middle of a command, with what it reads. The snapshot goes with it.
fn begin(s: &mut Session) -> SqlResult<()> {
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    Ok(())
}

/// Fills an index while others change its table: its rows are in the catalogs, for writing only, when the transaction of the
/// command commits, and the store takes it to where it can be read in transactions of its own.
fn finish(s: &mut Session, index: Oid) -> SqlResult<()> {
    let links = *s.slot::<Links>();
    (links.prepare_index)(s, index)?;
    let txn = s.txn();
    txn.commit(s)?;
    let done = (links.fill_index)(s, index);
    begin(s)?;
    done
}

/// The table of an index.
pub(crate) fn table_of(s: &mut Session, index: Oid) -> SqlResult<Oid> {
    let row = s.lookup(CacheId::Indexrelid, &[index.into()])?;
    let missing = || SqlError::internal(format!("cache lookup failed for index {index}"));
    row.ok_or_else(missing)?.oid(pg_index::INDRELID)
}

/// Gives a partition an index like one of its table, for the constraint of that index if it is of one.
pub(crate) fn clone_for_partition(
    s: &mut Session,
    index: Oid,
    part: Oid,
    constraint: Oid,
) -> SqlResult<()> {
    let whole = table_of(s, index)?;
    partitions::clone_index(s, whole, part, index, constraint, Defining::default()).map(|_| ())
}

pub(crate) fn is_unique(s: &mut Session, index: Oid) -> SqlResult<bool> {
    let relation = s.relation(index)?;
    let info = relation.index.as_ref();
    let missing = || SqlError::internal(format!("\"{}\" is not an index", relation.name));
    info.map(|i| i.unique || i.primary).ok_or_else(missing)
}
