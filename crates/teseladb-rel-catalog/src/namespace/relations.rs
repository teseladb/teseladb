//! The relations by their name.

use teseladb_rel_core::ids::pg_class::{
    RELATION_RELATION_ID, RELPERSISTENCE_PERMANENT, RELPERSISTENCE_TEMP,
};
use teseladb_rel_core::ids::pg_namespace::NAMESPACE_RELATION_ID;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_CREATE, ObjectType, RangeVar};

use super::{
    access_temp_namespace, creation_namespace, find_in_path, is_any_temp_namespace,
    is_temp_or_toast_namespace, lookup_explicit_namespace, temp,
};
use crate::acl::{AclResult, object_check, owner_check, relation_kind, require};
use crate::lsyscache::{get_database_name, get_namespace_name, get_rel_relkind, get_relname_relid};

/// How a relation is looked for.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lookup {
    /// The mode of the lock it is left with, 1 to 8; 0 for none.
    pub lock: i32,
    /// Whether it is no error that it does not exist.
    pub missing_ok: bool,
    /// What to do when the lock cannot be had at once.
    pub wait: WaitPolicy,
}

/// What a caller checks before the lock is taken: the name, the relation it stands for now and the one it stood for the
/// last time.
pub type Check<'a> = &'a mut dyn FnMut(&mut Session, &RangeVar, Oid, Oid) -> SqlResult<()>;

fn relname(var: &RangeVar) -> &str {
    var.relname.as_deref().unwrap_or_default()
}

fn written(var: &RangeVar) -> String {
    match &var.schemaname {
        Some(schema) => format!("{schema}.{}", relname(var)),
        None => relname(var).to_owned(),
    }
}

fn same_database(s: &mut Session, var: &RangeVar) -> SqlResult<()> {
    let Some(database) = &var.catalogname else { return Ok(()) };
    let current = s.database;
    if get_database_name(s, current)?.as_ref() == Some(database) {
        return Ok(());
    }
    let schema = var.schemaname.as_deref().unwrap_or_default();
    Err(SqlError::unsupported(format!(
        "cross-database references are not implemented: \"{database}.{schema}.{}\"",
        relname(var)
    )))
}

/// The first relation of the path with a name.
pub fn relation_by_name(s: &mut Session, name: &str) -> SqlResult<Oid> {
    find_in_path(s, RELATION_RELATION_ID, &[], name)
}

fn resolve(s: &mut Session, var: &RangeVar, missing_ok: bool) -> SqlResult<Oid> {
    if var.relpersistence == RELPERSISTENCE_TEMP {
        let own = temp::current(s)?.schema;
        if !own.is_valid() {
            return Ok(Oid::INVALID);
        }
        if let Some(schema) = &var.schemaname
            && lookup_explicit_namespace(s, schema, missing_ok)? != own
        {
            return Err(SqlError::new(
                states::INVALID_TABLE_DEFINITION,
                "temporary tables cannot specify a schema name",
            ));
        }
        return get_relname_relid(s, relname(var), own);
    }
    let Some(schema) = &var.schemaname else { return relation_by_name(s, relname(var)) };
    let schema = lookup_explicit_namespace(s, schema, missing_ok)?;
    if !schema.is_valid() {
        return Ok(Oid::INVALID);
    }
    get_relname_relid(s, relname(var), schema)
}

/// The relation a name stands for, locked. While the lock is waited for the name can become that of another relation, so
/// it is looked for again until it stays.
pub fn range_var_relid(
    s: &mut Session,
    var: &RangeVar,
    how: Lookup,
    mut check: Option<Check<'_>>,
) -> SqlResult<Oid> {
    same_database(s, var)?;
    let mut old: Option<Oid> = None;
    let found = loop {
        let version = s.catalog().version(s);
        let found = resolve(s, var, how.missing_ok)?;
        if let Some(check) = &mut check {
            check(s, var, found, old.unwrap_or_default())?;
        }
        if how.lock == 0 || old == Some(found) {
            break found;
        }
        let txn = s.txn();
        if let Some(old) = old.filter(|o| o.is_valid()) {
            txn.unlock_table(s, old, how.lock);
        }
        if found.is_valid() && !txn.lock_table(s, found, how.lock, how.wait)? {
            if how.wait == WaitPolicy::Skip {
                return Ok(Oid::INVALID);
            }
            let text = format!("could not obtain lock on relation \"{}\"", written(var));
            return Err(SqlError::new(states::LOCK_NOT_AVAILABLE, text));
        }
        if s.catalog().version(s) == version {
            break found;
        }
        old = Some(found);
    };
    if !found.is_valid() && !how.missing_ok {
        let text = format!("relation \"{}\" does not exist", written(var));
        return Err(SqlError::new(states::UNDEFINED_TABLE, text));
    }
    Ok(found)
}

/// Where a relation is created. It does not ask whether the user can.
pub fn range_var_creation_namespace(s: &mut Session, var: &RangeVar) -> SqlResult<Oid> {
    same_database(s, var)?;
    if var.schemaname.is_none() && var.relpersistence == RELPERSISTENCE_TEMP {
        return access_temp_namespace(s).map(|t| t.schema);
    }
    creation_namespace(s, var.schemaname.as_deref())
}

/// Where a relation is created, if the user can, and the one that has its name already, locked. It leaves the name with
/// the persistence of its schema.
pub fn check_creation_namespace(
    s: &mut Session,
    var: &mut RangeVar,
    lock: i32,
) -> SqlResult<(Oid, Oid)> {
    let schema = range_var_creation_namespace(s, var)?;
    let user = s.user;
    let result = object_check(s, NAMESPACE_RELATION_ID, schema, user, ACL_CREATE)?;
    if result != AclResult::Ok {
        let name = get_namespace_name(s, schema)?.unwrap_or_default();
        require(result, ObjectType::ObjectSchema, &name)?;
    }
    let mut existing = get_relname_relid(s, relname(var), schema)?;
    while lock != 0 && existing.is_valid() {
        if !owner_check(s, RELATION_RELATION_ID, existing, user)? {
            let kind = relation_kind(get_rel_relkind(s, existing)?);
            require(AclResult::NotOwner, kind, relname(var))?;
        }
        let txn = s.txn();
        txn.lock_table(s, existing, lock, WaitPolicy::Block)?;
        let now = get_relname_relid(s, relname(var), schema)?;
        if now == existing {
            break;
        }
        txn.unlock_table(s, existing, lock);
        existing = now;
    }
    var.relpersistence = adjust_persistence(s, var.relpersistence, schema)?;
    Ok((schema, existing))
}

/// The persistence of a relation in a schema: what is in the temporary one is temporary.
pub fn adjust_persistence(s: &mut Session, persistence: u8, schema: Oid) -> SqlResult<u8> {
    let own = is_temp_or_toast_namespace(s, schema);
    let any = own || is_any_temp_namespace(s, schema)?;
    let others = "cannot create relations in temporary schemas of other sessions";
    let text = match persistence {
        RELPERSISTENCE_TEMP if own => return Ok(persistence),
        RELPERSISTENCE_TEMP if any => others,
        RELPERSISTENCE_TEMP => "cannot create temporary relation in non-temporary schema",
        RELPERSISTENCE_PERMANENT if own => return Ok(RELPERSISTENCE_TEMP),
        RELPERSISTENCE_PERMANENT if any => others,
        _ if any => "only temporary relations may be created in temporary schemas",
        _ => return Ok(persistence),
    };
    Err(SqlError::new(states::INVALID_TABLE_DEFINITION, text))
}
