//! Translated from `DefineRelation` of commands/tablecmds.c and the part of `ProcessUtilitySlow` of tcop/utility.c about it of
//! the reference (see NOTICE): `CREATE TABLE`.

use teseladb_rel_catalog::acl::{AclResult, denied_type, object_check};
use teseladb_rel_catalog::bootstrap::GLOBAL_TABLESPACE;
use teseladb_rel_catalog::dependency::{DependencyType, record};
use teseladb_rel_catalog::forms::{Form, PgAm, PgClass, PgType};
use teseladb_rel_catalog::inherit::{set_has_subclass, store};
use teseladb_rel_catalog::lsyscache::{get_rel_name, get_rel_relam, get_rel_tablespace};
use teseladb_rel_catalog::namespace::{Lookup, check_creation_namespace, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_am;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::partition::{define_bound, define_key, index_constraint};
use teseladb_rel_lang::trigger_ddl::clone_row_triggers;
use teseladb_rel_nodes::{
    ACL_USAGE, ColumnDef, Constraint, CreateStmt, Node, OnCommitAction, RangeVar,
};
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;

use super::access::temp_is_allowed;
use super::columns::{build_column, definitions, set_not_null};
use super::merge::{Merged, Parents, merge_columns};
use super::{
    NewDefault, NewRelation, NewRules, Rule, RuleKind, add_not_nulls, add_rules, create_relation,
    has_table_method, on_commit,
};
use crate::reloptions::{self, TOAST_NAMESPACE};
use crate::rows::class;
use crate::tablespace;

/// The access method of the tables that say none.
const DEFAULT_METHOD: &str = "heap";

/// The access method with a name and of a type (`amtype`).
pub(crate) fn access_method(s: &mut Session, name: &str, of_type: u8) -> SqlResult<PgAm> {
    let Some(row) = s.lookup(CacheId::Amname, &[name.into()])? else {
        let text = format!("access method \"{name}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    };
    let form = PgAm::of(&row)?;
    if form.amtype != of_type {
        let kind = if of_type == pg_am::AMTYPE_TABLE { "TABLE" } else { "INDEX" };
        let text = format!("access method \"{name}\" is not of type {kind}");
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    Ok(form)
}

fn parents(s: &mut Session, stmt: &CreateStmt) -> SqlResult<Vec<Oid>> {
    // Only one at a time can add a partition to a table.
    let mode = match stmt.partbound {
        Some(_) => lock::ACCESS_EXCLUSIVE,
        None => lock::SHARE_UPDATE_EXCLUSIVE,
    };
    let mut out = Vec::new();
    for node in &stmt.inh_relations {
        let Node::RangeVar(name) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        let parent = range_var_relid(s, name, Lookup { lock: mode, ..Lookup::default() }, None)?;
        if out.contains(&parent) {
            let name = get_rel_name(s, parent)?.unwrap_or_default();
            let text = format!("relation \"{name}\" would be inherited from more than once");
            return Err(SqlError::new(states::DUPLICATE_TABLE, text));
        }
        out.push(parent);
    }
    Ok(out)
}

fn choose_tablespace(
    s: &mut Session,
    stmt: &CreateStmt,
    persistence: u8,
    parents: &[Oid],
) -> SqlResult<Oid> {
    let partitioned = stmt.partspec.is_some();
    let mut chosen = Oid::INVALID;
    if let Some(name) = &stmt.tablespacename {
        chosen = tablespace::tablespace_oid(s, name, false)?;
        if partitioned && chosen == tablespace::of_database(s)? {
            return Err(tablespace::not_for_partitioned());
        }
    } else if let (Some(_), Some(parent)) = (&stmt.partbound, parents.first()) {
        chosen = get_rel_tablespace(s, *parent)?;
    }
    if !chosen.is_valid() {
        chosen = tablespace::default_tablespace(s, persistence, partitioned)?;
    }
    tablespace::can_create(s, chosen)?;
    if chosen == GLOBAL_TABLESPACE {
        let text = "only shared relations can be placed in pg_global tablespace";
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    Ok(chosen)
}

fn options(s: &mut Session, stmt: &CreateStmt, kind: u8) -> SqlResult<Vec<String>> {
    let allowed = [TOAST_NAMESPACE];
    let options = reloptions::changed(s, Vec::new(), &stmt.options, None, &allowed, true, false)?;
    match kind {
        RELKIND_VIEW => reloptions::check_view(s, &options)?,
        RELKIND_PARTITIONED_TABLE => reloptions::check_partitioned(&options)?,
        _ => reloptions::check_table(s, kind, &options)?,
    }
    Ok(options)
}

fn method(s: &mut Session, stmt: &CreateStmt, kind: u8, parents: &[Oid]) -> SqlResult<Oid> {
    if let Some(name) = &stmt.access_method {
        return Ok(access_method(s, name, pg_am::AMTYPE_TABLE)?.oid);
    }
    let mut found = Oid::INVALID;
    if !has_table_method(kind) && kind != RELKIND_PARTITIONED_TABLE {
        return Ok(found);
    }
    if let (Some(_), Some(parent)) = (&stmt.partbound, parents.first()) {
        found = get_rel_relam(s, *parent)?;
    }
    if has_table_method(kind) && !found.is_valid() {
        let name = s.guc.get("default_table_access_method").unwrap_or(DEFAULT_METHOD).to_owned();
        found = access_method(s, &name, pg_am::AMTYPE_TABLE)?.oid;
    }
    Ok(found)
}

fn row_type(s: &mut Session, stmt: &CreateStmt) -> SqlResult<Oid> {
    let Some(name) = &stmt.of_typename else { return Ok(Oid::INVALID) };
    let (found, _) = typename_type_id_and_mod(s, name, None)?;
    let user = s.user;
    match object_check(s, PgType::CATALOG, found, user, ACL_USAGE)? {
        AclResult::Ok => Ok(found),
        refused => Err(denied_type(s, refused, found)?),
    }
}

/// The defaults of the columns: those the command writes, and those the table takes ready.
fn defaults(columns: &[ColumnDef]) -> (Vec<NewDefault>, Vec<Rule>) {
    let (mut raw, mut ready) = (Vec::new(), Vec::new());
    for (column, number) in columns.iter().zip(1i16..) {
        if let Some(expr) = &column.raw_default {
            let generated = column.generated != 0;
            raw.push(NewDefault { column: number, raw: expr.clone(), generated });
        } else if let Some(expr) = &column.cooked_default {
            ready.push(Rule {
                kind: RuleKind::Default,
                column: number,
                expr: Some(expr.clone()),
                enforced: true,
                local: true,
                ..Rule::default()
            });
        }
    }
    (raw, ready)
}

/// The constraints of a list, which holds nothing else.
pub(crate) fn constraints(list: &[Node]) -> SqlResult<Vec<Constraint>> {
    let mut out = Vec::with_capacity(list.len());
    for node in list {
        let Node::Constraint(rule) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        out.push((**rule).clone());
    }
    Ok(out)
}

/// Makes the relation of a `CREATE TABLE` already analysed: a table, or another kind that has its columns. The owner is the
/// user when it is 0.
pub fn define_relation(
    s: &mut Session,
    stmt: &CreateStmt,
    kind: u8,
    owner: Oid,
    text: &str,
) -> SqlResult<Oid> {
    let mut name: RangeVar =
        stmt.relation.as_deref().cloned().ok_or_else(|| SqlError::internal("no relation"))?;
    let temporary = name.relpersistence == RELPERSISTENCE_TEMP;
    if stmt.oncommit != OnCommitAction::OncommitNoop && !temporary {
        let text = "ON COMMIT can only be used on temporary tables";
        return Err(SqlError::new(states::INVALID_TABLE_DEFINITION, text));
    }
    let kind = match (&stmt.partspec, kind) {
        (None, kind) => kind,
        (Some(_), RELKIND_RELATION) => RELKIND_PARTITIONED_TABLE,
        (Some(_), kind) => return Err(SqlError::internal(format!("unexpected relkind: {kind}"))),
    };
    if kind == RELKIND_PARTITIONED_TABLE && name.relpersistence == RELPERSISTENCE_UNLOGGED {
        return Err(SqlError::unsupported("partitioned tables cannot be unlogged"));
    }
    let (schema, _) = check_creation_namespace(s, &mut name, 0)?;
    let persistence = name.relpersistence;
    temp_is_allowed(s, persistence)?;
    let tables = parents(s, stmt)?;
    let tablespace = choose_tablespace(s, stmt, persistence, &tables)?;
    let owner = if owner.is_valid() { owner } else { s.user };
    let options = options(s, stmt, kind)?;
    let of_type = row_type(s, stmt)?;
    let is_partition = stmt.partbound.is_some();
    let from = Parents { tables: &tables, persistence, is_partition };
    let Merged { columns, checks, not_nulls } =
        merge_columns(s, definitions(&stmt.table_elts)?, from)?;
    let mut rows = Vec::with_capacity(columns.len());
    for column in &columns {
        rows.push(build_column(s, column)?);
    }
    let (raw, mut ready) = defaults(&columns);
    ready.extend(checks);
    let table_method = method(s, stmt, kind, &tables)?;
    let new = NewRelation {
        tablespace,
        of_type,
        method: table_method,
        columns: rows,
        rules: ready,
        persistence,
        options: (!options.is_empty()).then_some(options),
        allow_system: s.guc.on("allow_system_table_mods", false),
        ..NewRelation::new(name.relname.as_deref().unwrap_or_default(), schema, owner, kind)
    };
    let table = create_relation(s, new)?;
    on_commit::register(s, table, stmt.oncommit)?;
    let rules = NewRules {
        defaults: &[],
        constraints: &[],
        merge: true,
        local: true,
        internal: false,
        text,
    };
    if !raw.is_empty() {
        add_rules(s, table, NewRules { defaults: &raw, ..rules })?;
        increment(s)?;
    }
    if let (Some(bound), Some(parent)) = (&stmt.partbound, tables.first()) {
        define_bound(s, table, *parent, bound, text)?;
    }
    store_parents(s, table, &tables, is_partition)?;
    increment(s)?;
    if let Some(key) = &stmt.partspec {
        define_key(s, table, key, text)?;
        increment(s)?;
    }
    if let (true, Some(parent)) = (is_partition, tables.first()) {
        clone_from_whole(s, *parent, table)?;
    }
    let mut names = Vec::new();
    if !stmt.constraints.is_empty() {
        let given = constraints(&stmt.constraints)?;
        let made = add_rules(s, table, NewRules { constraints: &given, ..rules })?;
        names.extend(made.into_iter().filter_map(|rule| rule.name));
        increment(s)?;
    }
    let given = constraints(&stmt.nnconstraints)?;
    for column in add_not_nulls(s, table, &given, &not_nulls, &names)? {
        set_not_null(s, table, column)?;
    }
    increment(s)?;
    Ok(table)
}

/// Notes in the catalogs that a new table comes from others, in their order.
fn store_parents(
    s: &mut Session,
    table: Oid,
    parents: &[Oid],
    is_partition: bool,
) -> SqlResult<()> {
    let own = ObjectAddress::new(PgClass::CATALOG, table);
    // A partition goes with its table.
    let how = if is_partition { DependencyType::Auto } else { DependencyType::Normal };
    for (parent, number) in parents.iter().zip(1i32..) {
        store(s, table, *parent, number)?;
        record(s, own, ObjectAddress::new(PgClass::CATALOG, *parent), how)?;
        set_has_subclass(s, *parent, true)?;
    }
    Ok(())
}

/// Gives a new partition the indexes, the triggers and the foreign keys of its table.
fn clone_from_whole(s: &mut Session, whole: Oid, table: Oid) -> SqlResult<()> {
    let form = class(s, whole)?;
    let mut indexes = s.relation(whole)?.indexes.clone();
    indexes.sort_unstable();
    let foreign = class(s, table)?.relkind == RELKIND_FOREIGN_TABLE;
    for index in indexes {
        if !foreign {
            let constraint = index_constraint(s, whole, index)?;
            crate::index::clone_for_partition(s, index, table, constraint)?;
        } else if crate::index::is_unique(s, index)? {
            let name = &form.relname;
            let text = format!("cannot create foreign partition of partitioned table \"{name}\"");
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
                .detail(format!("Table \"{name}\" contains indexes that are unique.")));
        }
    }
    if form.relhastriggers {
        clone_row_triggers(s, whole, table)?;
    }
    // The new partition has no rows to look at.
    crate::alter_table::clone_keys(s, &mut Vec::new(), whole, table)
}
