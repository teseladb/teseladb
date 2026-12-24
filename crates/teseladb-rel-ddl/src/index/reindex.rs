//! Translated from `ExecReindex` and what it calls in commands/indexcmds.c, and from `reindex_index` and `reindex_relation` of
//! catalog/index.c of the reference (see NOTICE): `REINDEX`.

use teseladb_rel_catalog::acl::{
    AclResult, class_check, denied, has_privs_of_role, owner_check, relation_kind, require,
};
use teseladb_rel_catalog::events::CommandWatch;
use teseladb_rel_catalog::forms::{Form, PgClass, PgDatabase, PgIndex, PgNamespace};
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name, get_rel_relkind};
use teseladb_rel_catalog::namespace::{
    Lookup, get_namespace_oid, is_other_temp_namespace, is_temp_namespace, range_var_relid,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::{increment, is_system_class, lock};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_authid;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::{
    ACL_MAINTAIN, Node, ObjectType, RangeVar, ReindexObjectType, ReindexStmt,
};

use super::long_values::has_long_values;
use super::{begin, build, concurrent, table_of};
use crate::links::Links;
use crate::rows::{cached, class, forms, save};
use crate::table::{has_storage, move_to_tablespace, moves_to_tablespace};
use crate::{define, tablespace};

/// What the command asks for.
#[derive(Clone, Copy)]
pub(super) struct Reindex<'a> {
    pub verbose: bool,
    pub concurrently: bool,
    /// Where the indexes go, or 0 to stay.
    pub tablespace: Oid,
    pub command: &'a Node,
}

/// `REINDEX`. `top` is whether the client sent it by itself.
pub fn reindex(
    s: &mut Session,
    stmt: &ReindexStmt,
    command: &Node,
    text: &str,
    top: bool,
) -> SqlResult<()> {
    use ReindexObjectType as K;
    let mut how =
        Reindex { verbose: false, concurrently: false, tablespace: Oid::INVALID, command };
    let mut space = None;
    for option in define::options(&stmt.params)? {
        match define::name(option) {
            "verbose" => how.verbose = define::boolean(s, option)?,
            "concurrently" => how.concurrently = define::boolean(s, option)?,
            "tablespace" => space = Some(define::string(s, option)?),
            other => {
                let text_of = format!("unrecognized REINDEX option \"{other}\"");
                let error = SqlError::new(states::SYNTAX_ERROR, text_of);
                return Err(error.at(text, option.location));
            }
        }
    }
    let prevent = s.slot::<OutsideBlocks>().0;
    if how.concurrently {
        prevent(s, top, "REINDEX CONCURRENTLY")?;
    }
    if let Some(name) = space {
        how.tablespace = tablespace::tablespace_oid(s, &name, false)?;
        tablespace::can_create(s, how.tablespace)?;
    }
    let relation = || {
        let name = stmt.relation.as_deref();
        name.ok_or_else(|| SqlError::internal("REINDEX without a relation"))
    };
    match stmt.kind {
        K::ReindexObjectIndex => one_index(s, relation()?, how, top),
        K::ReindexObjectTable => one_table(s, relation()?, how, top),
        kind => {
            let what = match kind {
                K::ReindexObjectSchema => "REINDEX SCHEMA",
                K::ReindexObjectSystem => "REINDEX SYSTEM",
                _ => "REINDEX DATABASE",
            };
            prevent(s, top, what)?;
            several(s, kind, stmt.name.as_deref(), how)
        }
    }
}

/// Fails for what is not an index, or is one of a table the user cannot maintain.
fn can_reindex(s: &mut Session, var: &RangeVar, index: Oid, mode: i32) -> SqlResult<()> {
    if !index.is_valid() {
        return Ok(());
    }
    let name = var.relname.as_deref().unwrap_or_default();
    let kind = get_rel_relkind(s, index)?;
    if !matches!(kind, RELKIND_INDEX | RELKIND_PARTITIONED_INDEX) {
        return Err(SqlError::new(
            states::WRONG_OBJECT_TYPE,
            format!("\"{name}\" is not an index"),
        ));
    }
    let (table, user) = (table_of(s, index)?, s.user);
    require(class_check(s, table, user, ACL_MAINTAIN)?, ObjectType::ObjectIndex, name)?;
    // The table is locked before its index.
    s.txn().lock_table(s, table, mode, WaitPolicy::Block).map(|_| ())
}

/// Fails for what is not a table, or is one the user cannot maintain.
fn maintains_table(s: &mut Session, var: &RangeVar, table: Oid) -> SqlResult<()> {
    if !table.is_valid() {
        return Ok(());
    }
    let name = var.relname.as_deref().unwrap_or_default();
    let kind = get_rel_relkind(s, table)?;
    let known = [RELKIND_RELATION, RELKIND_TOASTVALUE, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE];
    if !known.contains(&kind) {
        let text = format!("\"{name}\" is not a table or materialized view");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    let user = s.user;
    require(class_check(s, table, user, ACL_MAINTAIN)?, relation_kind(kind), name)
}

fn one_index(s: &mut Session, var: &RangeVar, how: Reindex, top: bool) -> SqlResult<()> {
    let (of_table, mode) = match how.concurrently {
        true => (lock::SHARE_UPDATE_EXCLUSIVE, lock::SHARE_UPDATE_EXCLUSIVE),
        false => (lock::SHARE, lock::ACCESS_EXCLUSIVE),
    };
    let lookup = Lookup { lock: mode, ..Lookup::default() };
    let mut check =
        |s: &mut Session, var: &RangeVar, found: Oid, _: Oid| can_reindex(s, var, found, of_table);
    let index = range_var_relid(s, var, lookup, Some(&mut check))?;
    let form = class(s, index)?;
    if form.relkind == RELKIND_PARTITIONED_INDEX {
        return partitions(s, &form, how, top);
    }
    if how.concurrently && form.relpersistence != RELPERSISTENCE_TEMP {
        return concurrent::reindex(s, &form, how).map(|_| ());
    }
    rebuild(s, index, how, false)
}

fn one_table(s: &mut Session, var: &RangeVar, how: Reindex, top: bool) -> SqlResult<()> {
    let mode = if how.concurrently { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::SHARE };
    let lookup = Lookup { lock: mode, ..Lookup::default() };
    let mut check =
        |s: &mut Session, var: &RangeVar, found: Oid, _: Oid| maintains_table(s, var, found);
    let table = range_var_relid(s, var, lookup, Some(&mut check))?;
    let form = class(s, table)?;
    if form.relkind == RELKIND_PARTITIONED_TABLE {
        return partitions(s, &form, how, top);
    }
    let name = &form.relname;
    if how.concurrently && form.relpersistence != RELPERSISTENCE_TEMP {
        if !concurrent::reindex(s, &form, how)? {
            let text =
                format!("table \"{name}\" has no indexes that can be reindexed concurrently");
            s.notice(SqlError::notice(text));
        }
    } else if !whole_table(s, table, how, false)? {
        s.notice(SqlError::notice(format!("table \"{name}\" has no indexes to reindex")));
    }
    Ok(())
}

pub(super) fn warning(code: SqlState, text: impl Into<String>) -> SqlError {
    SqlError::message(Severity::Warning, code, text)
}

/// `REINDEX SCHEMA`, `SYSTEM` or `DATABASE`.
fn several(
    s: &mut Session,
    kind: ReindexObjectType,
    name: Option<&str>,
    how: Reindex,
) -> SqlResult<()> {
    use ReindexObjectType as K;
    if kind == K::ReindexObjectSystem && how.concurrently {
        return Err(SqlError::unsupported("cannot reindex system catalogs concurrently"));
    }
    let user = s.user;
    let (catalog, object, what, own) = if kind == K::ReindexObjectSchema {
        let name = name.unwrap_or_default();
        let schema = get_namespace_oid(s, name, false)?;
        (PgNamespace::CATALOG, schema, ObjectType::ObjectSchema, name.to_owned())
    } else {
        let database = s.database;
        let what = format!("database {database}");
        let form: PgDatabase = cached(s, CacheId::Databaseoid, &[database.into()], &what)?;
        if name.is_some_and(|n| n != form.datname) {
            let text = "can only reindex the currently open database";
            return Err(SqlError::unsupported(text));
        }
        (PgDatabase::CATALOG, database, ObjectType::ObjectDatabase, form.datname)
    };
    if !owner_check(s, catalog, object, user)?
        && !has_privs_of_role(s, user, Oid(pg_authid::ROLE_PG_MAINTAIN as u32))?
    {
        return Err(denied(AclResult::NotOwner, what, &own));
    }
    let filter = [(RELNAMESPACE, object.into())];
    let filter = if kind == K::ReindexObjectSchema { &filter[..] } else { &[] };
    let (mut chosen, mut warned) = (Vec::new(), (false, false));
    for form in forms::<PgClass>(s, filter)? {
        let system = is_system_class(&form);
        if !matches!(form.relkind, RELKIND_RELATION | RELKIND_MATVIEW)
            || form.relpersistence == RELPERSISTENCE_TEMP
                && !is_temp_namespace(s, form.relnamespace)
            || kind == K::ReindexObjectSystem && !system
            || kind == K::ReindexObjectDatabase && system
            || form.relisshared && class_check(s, form.oid, user, ACL_MAINTAIN)? != AclResult::Ok
        {
            continue;
        }
        if how.concurrently && system {
            if !std::mem::replace(&mut warned.0, true) {
                let text = "cannot reindex system catalogs concurrently, skipping all";
                s.notice(warning(states::FEATURE_NOT_SUPPORTED, text));
            }
            continue;
        }
        if how.tablespace.is_valid() && system {
            if !std::mem::replace(&mut warned.1, true) {
                let text = "cannot move system relations, skipping all";
                s.notice(warning(states::INSUFFICIENT_PRIVILEGE, text));
            }
            continue;
        }
        // The catalog of the relations goes first: the others write in it.
        match form.oid == RELATION_RELATION_ID {
            true => chosen.insert(0, form.oid),
            false => chosen.push(form.oid),
        }
    }
    one_by_one(s, &chosen, how)
}

/// The partitions of a table or of an index.
fn partitions(s: &mut Session, whole: &PgClass, how: Reindex, top: bool) -> SqlResult<()> {
    let table = whole.relkind == RELKIND_PARTITIONED_TABLE;
    let (command, kind) =
        if table { ("REINDEX TABLE", "table") } else { ("REINDEX INDEX", "index") };
    let prevent = s.slot::<OutsideBlocks>().0;
    if let Err(error) = prevent(s, top, command) {
        let schema = get_namespace_name(s, whole.relnamespace)?.unwrap_or_default();
        let name = &whole.relname;
        return Err(
            error.within(format!("while reindexing partitioned {kind} \"{schema}.{name}\""))
        );
    }
    let mut parts = Vec::new();
    for (part, _) in all_inheritors(s, whole.oid, lock::SHARE)? {
        if has_storage(get_rel_relkind(s, part)?) {
            parts.push(part);
        }
    }
    one_by_one(s, &parts, how)
}

/// Each relation in a transaction of its own.
fn one_by_one(s: &mut Session, relations: &[Oid], how: Reindex) -> SqlResult<()> {
    let txn = s.txn();
    txn.commit(s)?;
    for relation in relations {
        begin(s)?;
        alone(s, *relation, how)?;
        txn.commit(s)?;
    }
    begin(s)
}

fn alone(s: &mut Session, relation: Oid, how: Reindex) -> SqlResult<()> {
    let Some(row) = s.lookup(CacheId::Reloid, &[relation.into()])? else { return Ok(()) };
    let form = PgClass::of(&row)?;
    tablespace::can_create(s, how.tablespace)?;
    if how.concurrently && form.relpersistence != RELPERSISTENCE_TEMP {
        return concurrent::reindex(s, &form, how).map(|_| ());
    }
    if form.relkind == RELKIND_INDEX {
        return rebuild(s, relation, how, true);
    }
    if whole_table(s, relation, how, true)? && how.verbose {
        let schema = get_namespace_name(s, form.relnamespace)?.unwrap_or_default();
        let text = format!("table \"{schema}.{}\" was reindexed", form.relname);
        s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
    }
    Ok(())
}

/// Makes the indexes of a table again; `false` when it has none.
fn whole_table(s: &mut Session, table: Oid, how: Reindex, may_be_gone: bool) -> SqlResult<bool> {
    s.txn().lock_table(s, table, lock::SHARE, WaitPolicy::Block)?;
    if may_be_gone && get_rel_name(s, table)?.is_none() {
        return Ok(false);
    }
    let mut indexes = s.relation(table)?.indexes.clone();
    indexes.sort_unstable();
    for index in &indexes {
        rebuild(s, *index, how, may_be_gone)?;
        increment(s)?;
    }
    let form = class(s, table)?;
    Ok(!indexes.is_empty() || has_long_values(s, &form)?)
}

/// Tells whoever watches the command which index it makes.
pub(super) fn tell(s: &mut Session, index: Oid, how: Reindex) -> SqlResult<()> {
    match s.slot::<CommandWatch>().collect {
        Some(collect) => {
            let object = ObjectAddress::new(PgClass::CATALOG, index);
            collect(s, object, ObjectAddress::default(), how.command)
        }
        None => Ok(()),
    }
}

/// Fails for an index that cannot go to the tablespace of the command.
pub(super) fn can_move(form: &PgClass, how: Reindex) -> SqlResult<()> {
    if how.tablespace.is_valid() && is_system_class(form) {
        let text = format!("cannot move system relation \"{}\"", form.relname);
        return Err(SqlError::unsupported(text));
    }
    Ok(())
}

/// Says that an index was made, to who asked for the details.
pub(super) fn done(s: &mut Session, name: &str, since: i64) {
    let hundredths = (s.env().now() - since) / 10_000;
    let text = format!("index \"{name}\" was reindexed");
    let detail = format!("elapsed: {}.{:02} s", hundredths / 100, hundredths % 100);
    let info = SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text);
    s.notice(info.detail(detail));
}

/// Fills an index again from its table, which nobody changes meanwhile.
fn rebuild(s: &mut Session, index: Oid, how: Reindex, may_be_gone: bool) -> SqlResult<()> {
    let since = s.env().now();
    if may_be_gone && get_rel_name(s, index)?.is_none() {
        return Ok(());
    }
    let table = table_of(s, index)?;
    let txn = s.txn();
    txn.lock_table(s, table, lock::SHARE, WaitPolicy::Block)?;
    txn.lock_table(s, index, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    tell(s, index, how)?;
    let form = class(s, index)?;
    if form.relkind == RELKIND_PARTITIONED_INDEX {
        let schema = get_namespace_name(s, form.relnamespace)?.unwrap_or_default();
        let text = format!("cannot reindex partitioned index \"{schema}.{}\"", form.relname);
        return Err(SqlError::internal(text));
    }
    if form.relpersistence == RELPERSISTENCE_TEMP && is_other_temp_namespace(s, form.relnamespace)?
    {
        let text = "cannot reindex temporary tables of other sessions";
        return Err(SqlError::unsupported(text));
    }
    can_move(&form, how)?;
    let moves = how.tablespace.is_valid() && moves_to_tablespace(s, &form, how.tablespace)?;
    check_not_in_use(s, index, &form.relname, "REINDEX INDEX")?;
    if moves {
        move_to_tablespace(s, index, how.tablespace)?;
        increment(s)?;
    }
    let renew = s.slot::<Links>().renew_index;
    renew(s, index)?;
    let of = class(s, table)?;
    build(s, &of, index)?;
    let mut state: PgIndex =
        cached(s, CacheId::Indexrelid, &[index.into()], &format!("index {index}"))?;
    if !(state.indisvalid && state.indisready && state.indislive) {
        state = PgIndex { indisvalid: true, indisready: true, indislive: true, ..state };
        save(s, &state)?;
    }
    if how.verbose {
        done(s, &form.relname, since);
    }
    Ok(())
}
