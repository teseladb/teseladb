//! Translated from commands/tablespace.c of the reference (see NOTICE): the commands of the tablespaces, and
//! `AlterTableMoveAll` of commands/tablecmds.c.

use teseladb_names::rel;
use teseladb_rel_catalog::acl::{
    AclResult, denied, is_reserved_name, is_superuser, object_check, owner_check, require,
    rolespec_oid,
};
use teseladb_rel_catalog::bootstrap::GLOBAL_TABLESPACE;
use teseladb_rel_catalog::dependency::{
    delete_shared_records, is_pinned, lock_and_check, record_owner, shared_dependents,
};
use teseladb_rel_catalog::forms::{Form, PgClass, PgDatabase, PgShseclabel, PgTablespace};
use teseladb_rel_catalog::known::{PG_CATALOG_NAMESPACE, PG_TOAST_NAMESPACE};
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_tablespace_name};
use teseladb_rel_catalog::namespace::is_any_temp_namespace;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_core::ids::pg_class::{
    RELATION_RELATION_ID, RELKIND_INDEX, RELKIND_MATVIEW, RELKIND_PARTITIONED_INDEX,
    RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELTABLESPACE,
};
use teseladb_rel_core::ids::{pg_shseclabel, pg_tablespace};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_CREATE, AlterTableCmd, AlterTableMoveAllStmt, AlterTableSpaceOptionsStmt, AlterTableStmt,
    AlterTableType, CreateTableSpaceStmt, DropTableSpaceStmt, Node, ObjectType, RangeVar,
};

use super::{TABLESPACES, of_database, tablespace_oid};
use crate::alter_table::alter_table;
use crate::comment::set_shared_comment;
use crate::database::has_relations_in;
use crate::reloptions;
use crate::rows::{add, erase, forms, new_oid, save};

const KIND: ObjectType = ObjectType::ObjectTablespace;
/// The bytes of a path, and those of what goes after that of a tablespace: a folder, a database, a relation with its
/// fork, and the number of a segment.
const MOST_OF_A_PATH: usize = 1024;
const REST_OF_A_PATH: usize = 1 + 1 + 10 + 1 + 10 + 1 + 4 + 1 + 10;

fn no_name() -> SqlError {
    SqlError::internal("a command of a tablespace has no name")
}

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

fn in_a_line(name: &str) -> SqlResult<()> {
    if !name.contains(['\n', '\r']) {
        return Ok(());
    }
    let text =
        format!("tablespace name \"{name}\" contains a newline or carriage return character");
    Err(invalid(text))
}

fn not_reserved(s: &Session, name: &str) -> SqlResult<()> {
    if s.guc.on("allow_system_table_mods", false) || !is_reserved_name(name) {
        return Ok(());
    }
    let text = format!("unacceptable tablespace name \"{name}\"");
    Err(SqlError::new(states::RESERVED_NAME, text)
        .detail("The prefix \"pg_\" is reserved for system tablespaces."))
}

fn is_new(s: &mut Session, name: &str) -> SqlResult<()> {
    if !tablespace_oid(s, name, true)?.is_valid() {
        return Ok(());
    }
    let text = format!("tablespace \"{name}\" already exists");
    Err(SqlError::new(states::DUPLICATE_OBJECT, text))
}

/// The row of a tablespace, locked so that it does not go away.
fn locked(s: &mut Session, name: &str) -> SqlResult<PgTablespace> {
    let oid = tablespace_oid(s, name, false)?;
    lock_and_check(s, TABLESPACES, oid)?;
    let found = forms::<PgTablespace>(s, &[(pg_tablespace::OID, oid.into())])?;
    found
        .into_iter()
        .next()
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for tablespace {oid}")))
}

/// `CREATE TABLESPACE`. The keys are in the ranges, not in the folder of anybody (DP-002), so there are only those that
/// have none, which are for tests.
pub(crate) fn create_tablespace(s: &mut Session, stmt: &CreateTableSpaceStmt) -> SqlResult<()> {
    let name = stmt.tablespacename.as_deref().ok_or_else(no_name)?;
    let user = s.user;
    if !is_superuser(s, user)? {
        let text = format!("permission denied to create tablespace \"{name}\"");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
            .hint("Must be superuser to create a tablespace."));
    }
    let owner = match &stmt.owner {
        Some(role) => rolespec_oid(s, role, false)?,
        None => user,
    };
    let given = stmt.location.as_deref().unwrap_or_default();
    let location = match given.trim_end_matches('/') {
        "" if given.starts_with('/') => "/",
        location => location,
    };
    let definition = |text: String| SqlError::new(states::INVALID_OBJECT_DEFINITION, text);
    if location.contains('\'') {
        let text = "tablespace location cannot contain single quotes";
        return Err(SqlError::new(states::INVALID_NAME, text));
    }
    in_a_line(name)?;
    let in_place = location.is_empty() && s.guc.on("allow_in_place_tablespaces", false);
    if !in_place && !location.starts_with('/') {
        return Err(definition("tablespace location must be an absolute path".to_owned()));
    }
    let length = location.len() + rel::TABLESPACE_VERSION_DIRECTORY.len() + REST_OF_A_PATH;
    if length > MOST_OF_A_PATH {
        return Err(definition(format!("tablespace location \"{location}\" is too long")));
    }
    not_reserved(s, name)?;
    is_new(s, name)?;
    let options = reloptions::changed(s, Vec::new(), &stmt.options, None, &[], false, false)?;
    reloptions::check_tablespace(s, &options)?;
    if !in_place {
        return Err(SqlError::unsupported("tablespaces with a location are not supported")
            .detail("The data is spread over the nodes of the cluster."));
    }
    let form = PgTablespace {
        oid: new_oid::<PgTablespace>(s)?,
        spcname: name.to_owned(),
        spcowner: owner,
        spcacl: None,
        spcoptions: (!options.is_empty()).then_some(options),
    };
    add(s, &form)?;
    record_owner(s, TABLESPACES, form.oid, owner)
}

/// Whether some database has its relations in a tablespace, or one of them.
fn is_used(s: &mut Session, space: Oid) -> SqlResult<bool> {
    for database in forms::<PgDatabase>(s, &[])? {
        if database.dattablespace == space || has_relations_in(s, database.oid, space)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `DROP TABLESPACE`.
pub(crate) fn drop_tablespace(s: &mut Session, stmt: &DropTableSpaceStmt) -> SqlResult<()> {
    let name = stmt.tablespacename.as_deref().ok_or_else(no_name)?;
    let oid = tablespace_oid(s, name, stmt.missing_ok)?;
    if !oid.is_valid() {
        let text = format!("tablespace \"{name}\" does not exist, skipping");
        s.notice(SqlError::notice(text));
        return Ok(());
    }
    let user = s.user;
    if !owner_check(s, TABLESPACES, oid, user)? {
        return Err(denied(AclResult::NotOwner, KIND, name));
    }
    if is_pinned(TABLESPACES, oid) {
        return Err(denied(AclResult::NoPrivilege, KIND, name));
    }
    let address = ObjectAddress::new(TABLESPACES, oid);
    lock_object(s, address, ACCESS_EXCLUSIVE)?;
    if let Some(detail) = shared_dependents(s, TABLESPACES, oid)? {
        let text =
            format!("tablespace \"{name}\" cannot be dropped because some objects depend on it");
        return Err(SqlError::new(states::DEPENDENT_OBJECTS_STILL_EXIST, text).detail(detail));
    }
    erase(s, TABLESPACES, &[(pg_tablespace::OID, oid.into())])?;
    set_shared_comment(s, address, None)?;
    let labels =
        [(pg_shseclabel::OBJOID, oid.into()), (pg_shseclabel::CLASSOID, TABLESPACES.into())];
    erase(s, PgShseclabel::CATALOG, &labels)?;
    delete_shared_records(s, address)?;
    if is_used(s, oid)? {
        let text = format!("tablespace \"{name}\" is not empty");
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    Ok(())
}

/// `ALTER TABLESPACE … RENAME TO`.
pub(crate) fn rename_tablespace(s: &mut Session, old: &str, new: &str) -> SqlResult<ObjectAddress> {
    let form = locked(s, old)?;
    let user = s.user;
    if !owner_check(s, TABLESPACES, form.oid, user)? {
        return Err(denied(AclResult::NoPrivilege, KIND, old));
    }
    not_reserved(s, new)?;
    in_a_line(new)?;
    is_new(s, new)?;
    let address = ObjectAddress::new(TABLESPACES, form.oid);
    save(s, &PgTablespace { spcname: new.to_owned(), ..form })?;
    Ok(address)
}

/// `ALTER TABLESPACE … SET` and `RESET`.
pub(crate) fn alter_options(s: &mut Session, stmt: &AlterTableSpaceOptionsStmt) -> SqlResult<()> {
    let name = stmt.tablespacename.as_deref().ok_or_else(no_name)?;
    let form = locked(s, name)?;
    let user = s.user;
    if !owner_check(s, TABLESPACES, form.oid, user)? {
        return Err(denied(AclResult::NotOwner, KIND, name));
    }
    let old = form.spcoptions.clone().unwrap_or_default();
    let options = reloptions::changed(s, old, &stmt.options, None, &[], false, stmt.is_reset)?;
    reloptions::check_tablespace(s, &options)?;
    save(s, &PgTablespace { spcoptions: (!options.is_empty()).then_some(options), ..form })
}

/// Whether a relation is of the kind that a command moves.
fn is_asked(kind: ObjectType, relkind: u8) -> bool {
    match kind {
        ObjectType::ObjectTable => matches!(relkind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE),
        ObjectType::ObjectIndex => matches!(relkind, RELKIND_INDEX | RELKIND_PARTITIONED_INDEX),
        _ => relkind == RELKIND_MATVIEW,
    }
}

/// Locks a relation that is going to be moved.
fn lock(s: &mut Session, form: &PgClass, nowait: bool) -> SqlResult<()> {
    let wait = if nowait { WaitPolicy::Skip } else { WaitPolicy::Block };
    if s.txn().lock_table(s, form.oid, ACCESS_EXCLUSIVE, wait)? {
        return Ok(());
    }
    let schema = get_namespace_name(s, form.relnamespace)?.unwrap_or_default();
    let name = &form.relname;
    let text = format!("aborting because lock on relation \"{schema}.{name}\" is not available");
    Err(SqlError::new(states::OBJECT_IN_USE, text))
}

/// `ALTER TABLE ALL IN TABLESPACE … SET TABLESPACE`, and the same for the indexes and the materialized views.
pub(crate) fn move_all(s: &mut Session, stmt: &AlterTableMoveAllStmt, text: &str) -> SqlResult<()> {
    let mut roles = Vec::with_capacity(stmt.roles.len());
    for role in &stmt.roles {
        let Node::RoleSpec(role) = role else {
            return Err(SqlError::internal("a role is not one"));
        };
        roles.push(rolespec_oid(s, role, false)?);
    }
    use ObjectType as K;
    if !matches!(stmt.objtype, K::ObjectTable | K::ObjectIndex | K::ObjectMatview) {
        let text = "only tables, indexes, and materialized views exist in tablespaces";
        return Err(invalid(text.to_owned()));
    }
    let old_name = stmt.orig_tablespacename.as_deref().ok_or_else(no_name)?;
    let new_name = stmt.new_tablespacename.as_deref().ok_or_else(no_name)?;
    let (old, new) = (tablespace_oid(s, old_name, false)?, tablespace_oid(s, new_name, false)?);
    if [old, new].contains(&GLOBAL_TABLESPACE) {
        let text = "cannot move relations in to or out of pg_global tablespace";
        return Err(invalid(text.to_owned()));
    }
    let (user, own) = (s.user, of_database(s)?);
    if new != own {
        let result = object_check(s, TABLESPACES, new, user, ACL_CREATE)?;
        require(result, KIND, new_name)?;
    }
    if old == new {
        return Ok(());
    }
    let old = if old == own { Oid::INVALID } else { old };
    let mut found = Vec::new();
    for form in forms::<PgClass>(s, &[(RELTABLESPACE, old.into())])? {
        // The catalogs are moved one at a time by who really wants it.
        if [PG_CATALOG_NAMESPACE, PG_TOAST_NAMESPACE].contains(&form.relnamespace)
            || form.relisshared
            || is_any_temp_namespace(s, form.relnamespace)?
            || !is_asked(stmt.objtype, form.relkind)
            || !roles.is_empty() && !roles.contains(&form.relowner)
        {
            continue;
        }
        if !owner_check(s, RELATION_RELATION_ID, form.oid, user)? {
            return Err(denied(AclResult::NotOwner, stmt.objtype, &form.relname));
        }
        lock(s, &form, stmt.nowait)?;
        found.push(form);
    }
    if found.is_empty() {
        let name = match old.is_valid() {
            true => get_tablespace_name(s, old)?.unwrap_or_default(),
            false => "(database default)".to_owned(),
        };
        let text = format!("no matching relations in tablespace \"{name}\" found");
        s.notice(SqlError { code: states::NO_DATA_FOUND, ..SqlError::notice(text) });
    }
    for form in found {
        let schemaname = get_namespace_name(s, form.relnamespace)?;
        let relation = RangeVar { schemaname, relname: Some(form.relname), ..RangeVar::default() };
        let command = AlterTableCmd {
            subtype: AlterTableType::AtSetTableSpace,
            name: Some(new_name.to_owned()),
            ..AlterTableCmd::default()
        };
        let command = AlterTableStmt {
            relation: Some(Box::new(relation)),
            cmds: vec![Node::AlterTableCmd(Box::new(command))],
            objtype: stmt.objtype,
            ..AlterTableStmt::default()
        };
        alter_table(s, &command, text, false)?;
    }
    Ok(())
}
