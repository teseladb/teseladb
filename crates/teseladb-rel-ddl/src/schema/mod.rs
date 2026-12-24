//! Translated from commands/schemacmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{
    Acl, AclResult, check_can_set_role, denied, is_reserved_name, object_check, owner_check,
    record_new, require, role_name, rolespec_oid, user_default,
};
use teseladb_rel_catalog::dependency::{
    change_owner, check_membership, record_on_current_extension, record_owner,
};
use teseladb_rel_catalog::forms::{Form, PgNamespace};
use teseladb_rel_catalog::lsyscache::{get_database_name, get_namespace_name, quote_identifier};
use teseladb_rel_catalog::namespace::{self, get_namespace_oid};
use teseladb_rel_catalog::object::{ObjectAddress, Search, object_address};
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_database::DATABASE_RELATION_ID;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::{ACL_CREATE, CreateSchemaStmt, Node, ObjectType};

use crate::rows::{cached, save};
use crate::utility::{run_inner, tell};

/// The variable with the schemas a name is looked for in.
const SEARCH_PATH: &str = "search_path";
/// What it is when nobody changed it.
const DEFAULT_SEARCH_PATH: &str = "\"$user\", public";

fn reserved(name: &str) -> SqlError {
    SqlError::new(states::RESERVED_NAME, format!("unacceptable schema name \"{name}\""))
        .detail("The prefix \"pg_\" is reserved for system schemas.")
}

fn exists(name: &str) -> SqlError {
    SqlError::new(states::DUPLICATE_SCHEMA, format!("schema \"{name}\" already exists"))
}

/// Fails for a user that cannot make objects of the whole database.
pub(crate) fn can_create(s: &mut Session, user: Oid) -> SqlResult<()> {
    let database = s.database;
    let result = object_check(s, DATABASE_RELATION_ID, database, user, ACL_CREATE)?;
    if result == AclResult::Ok {
        return Ok(());
    }
    let name = get_database_name(s, database)?.unwrap_or_default();
    require(result, ObjectType::ObjectDatabase, &name)
}

/// Fails for a user that cannot make objects in a schema.
pub(crate) fn can_create_in(s: &mut Session, schema: Oid) -> SqlResult<()> {
    let user = s.user;
    let result = object_check(s, PgNamespace::CATALOG, schema, user, ACL_CREATE)?;
    if result == AclResult::Ok {
        return Ok(());
    }
    let name = get_namespace_name(s, schema)?.unwrap_or_default();
    require(result, ObjectType::ObjectSchema, &name)
}

/// Makes a schema with the privileges its owner gives to new ones, and gives its identifier.
pub(crate) fn create(s: &mut Session, name: &str, owner: Oid) -> SqlResult<Oid> {
    let oid = namespace::create(s, name, owner)?;
    let own = ObjectAddress::new(PgNamespace::CATALOG, oid);
    let object = ObjectType::ObjectSchema;
    let list = user_default(s, object, owner, Oid::INVALID)?;
    if let Some(list) = &list {
        increment(s)?;
        let mut form = row(s, oid)?;
        form.nspacl = Some(Acl::to_datum(list)?);
        save(s, &form)?;
    }
    record_owner(s, own.catalog, oid, owner)?;
    record_new(s, own, owner, list.as_ref())?;
    record_on_current_extension(s, own, false)?;
    Ok(oid)
}

fn row(s: &mut Session, schema: Oid) -> SqlResult<PgNamespace> {
    cached(s, CacheId::Namespaceoid, &[schema.into()], &format!("schema {schema}"))
}

/// `CREATE SCHEMA`, with the commands inside it. Gives 0 when it was there.
pub fn create_schema(s: &mut Session, stmt: &CreateSchemaStmt, text: &str) -> SqlResult<Oid> {
    let user = s.user;
    let owner = match &stmt.authrole {
        Some(role) => rolespec_oid(s, role, false)?,
        None => user,
    };
    let name = match &stmt.schemaname {
        Some(name) => name.clone(),
        None => role_name(s, owner)?,
    };
    can_create(s, user)?;
    check_can_set_role(s, user, owner)?;
    if is_reserved_name(&name) {
        return Err(reserved(&name));
    }
    if stmt.if_not_exists {
        let old = get_namespace_oid(s, &name, true)?;
        if old.is_valid() {
            check_membership(s, ObjectAddress::new(PgNamespace::CATALOG, old))?;
            let text = format!("schema \"{name}\" already exists, skipping");
            s.notice(SqlError { code: states::DUPLICATE_SCHEMA, ..SqlError::notice(text) });
            return Ok(Oid::INVALID);
        }
    }
    let limits = SecurityContext { local_user: owner != user, ..SecurityContext::default() };
    as_user(s, owner, limits, |s| {
        let schema = create(s, &name, owner)?;
        increment(s)?;
        // Whoever watches hears of the schema before the objects made in it.
        let object = ObjectAddress::new(PgNamespace::CATALOG, schema);
        tell(s, object, &Node::CreateSchemaStmt(Box::new(stmt.clone())))?;
        // The commands inside find what they make in the schema.
        let before = s.guc.get(SEARCH_PATH).map(str::to_owned);
        let rest = before.as_deref().unwrap_or(DEFAULT_SEARCH_PATH).trim_start();
        let first = quote_identifier(s, &name);
        let path = if rest.is_empty() { first } else { format!("{first}, {rest}") };
        s.guc.set(SEARCH_PATH, &path);
        let done = elements(s, stmt, &name, text);
        match &before {
            Some(before) => s.guc.set(SEARCH_PATH, before),
            None => s.guc.clear(SEARCH_PATH),
        }
        done.map(|()| schema)
    })
}

fn elements(s: &mut Session, stmt: &CreateSchemaStmt, name: &str, text: &str) -> SqlResult<()> {
    if stmt.schema_elts.is_empty() {
        return Ok(());
    }
    let order = s.slot::<Definitions>().schema_elements;
    for command in order(s, &stmt.schema_elts, name, text)? {
        run_inner(s, command, text)?;
        increment(s)?;
    }
    Ok(())
}

/// `ALTER SCHEMA … RENAME TO`.
pub fn rename_schema(s: &mut Session, old: &str, new: &str) -> SqlResult<ObjectAddress> {
    let how = Search { lock: lock::ACCESS_EXCLUSIVE, missing_ok: false };
    let node = Node::string(old);
    let kind = ObjectType::ObjectSchema;
    let address = object_address(s, kind, &node, how)?.address;
    let form = row(s, address.object)?;
    if get_namespace_oid(s, new, true)?.is_valid() {
        return Err(exists(new));
    }
    let user = s.user;
    if !owner_check(s, address.catalog, address.object, user)? {
        return Err(denied(AclResult::NotOwner, kind, old));
    }
    can_create(s, user)?;
    if is_reserved_name(new) {
        return Err(reserved(new));
    }
    save(s, &PgNamespace { nspname: new.to_owned(), ..form })?;
    Ok(address)
}

/// `ALTER SCHEMA … OWNER TO`, also from `REASSIGN OWNED`.
pub fn change_schema_owner(s: &mut Session, schema: Oid, owner: Oid) -> SqlResult<()> {
    let form = row(s, schema)?;
    if form.nspowner == owner {
        return Ok(());
    }
    let user = s.user;
    if !owner_check(s, PgNamespace::CATALOG, schema, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectSchema, &form.nspname));
    }
    check_can_set_role(s, user, owner)?;
    // The new owner needs no right to create: the one that gives the schema away does.
    can_create(s, user)?;
    let nspacl = match &form.nspacl {
        Some(list) => Some(Acl::from_datum(list)?.with_owner(form.nspowner, owner).to_datum()?),
        None => None,
    };
    save(s, &PgNamespace { nspowner: owner, nspacl, ..form })?;
    change_owner(s, PgNamespace::CATALOG, schema, owner)
}

#[cfg(test)]
mod tests;
