//! `CREATE SERVER`, `ALTER SERVER` and what a foreign table has besides being a table.

use teseladb_rel_catalog::acl::{
    AclResult, check_can_set_role, denied, is_superuser, object_check, owner_check, require,
};
use teseladb_rel_catalog::dependency::{
    DependencyType, change_owner, check_membership, record, record_on_current_extension,
    record_owner,
};
use teseladb_rel_catalog::foreign::{self, server_oid, wrapper_oid};
use teseladb_rel_catalog::forms::{
    Form, PgClass, PgForeignDataWrapper, PgForeignServer, PgForeignTable,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_nodes::{
    ACL_USAGE, AlterForeignServerStmt, CreateForeignServerStmt, CreateForeignTableStmt, ObjectType,
};

use super::{can_use_server, owned_by, repeated, skipped, word};
use crate::alter_table::generic_options;
use crate::rows::{add, cached, new_oid, save};

const CATALOG: Oid = PgForeignServer::CATALOG;

/// Fails if a role cannot use a wrapper.
fn can_use_wrapper(s: &mut Session, wrapper: Oid, name: &str, who: Oid) -> SqlResult<()> {
    let result = object_check(s, PgForeignDataWrapper::CATALOG, wrapper, who, ACL_USAGE)?;
    require(result, ObjectType::ObjectFdw, name)
}

fn on_server(s: &mut Session, what: ObjectAddress, server: Oid) -> SqlResult<()> {
    record(s, what, ObjectAddress::new(CATALOG, server), DependencyType::Normal)
}

/// `CREATE SERVER`: `CreateForeignServer`. `None` when it was there.
pub(crate) fn create_server(
    s: &mut Session,
    stmt: &CreateForeignServerStmt,
) -> SqlResult<Option<ObjectAddress>> {
    let (user, name) = (s.user, word(stmt.servername.as_ref()));
    let found = server_oid(s, name, true)?;
    if found.is_valid() {
        if !stmt.if_not_exists {
            return Err(repeated(format!("server \"{name}\" already exists")));
        }
        // In the script of an extension it has to be of that extension.
        check_membership(s, ObjectAddress::new(CATALOG, found))?;
        skipped(s, format!("server \"{name}\" already exists, skipping"));
        return Ok(None);
    }
    let wrapper = wrapper_oid(s, word(stmt.fdwname.as_ref()), false)?;
    let wrapper = foreign::wrapper(s, wrapper)?;
    can_use_wrapper(s, wrapper.oid, &wrapper.name, user)?;
    let oid = new_oid::<PgForeignServer>(s)?;
    let row = PgForeignServer {
        oid,
        srvname: name.to_owned(),
        srvowner: user,
        srvfdw: wrapper.oid,
        srvtype: stmt.servertype.clone(),
        srvversion: stmt.version.clone(),
        srvacl: None,
        srvoptions: generic_options(s, CATALOG, None, &stmt.options, wrapper.validator)?,
    };
    add(s, &row)?;
    let own = ObjectAddress::new(CATALOG, oid);
    let on = ObjectAddress::new(PgForeignDataWrapper::CATALOG, wrapper.oid);
    record(s, own, on, DependencyType::Normal)?;
    record_owner(s, CATALOG, oid, user)?;
    record_on_current_extension(s, own, false)?;
    Ok(Some(own))
}

fn form(s: &mut Session, oid: Oid) -> SqlResult<PgForeignServer> {
    cached(s, CacheId::Foreignserveroid, &[oid.into()], &format!("foreign server {oid}"))
}

/// `ALTER SERVER`: `AlterForeignServer`.
pub(crate) fn alter_server(
    s: &mut Session,
    stmt: &AlterForeignServerStmt,
) -> SqlResult<ObjectAddress> {
    let (user, name) = (s.user, word(stmt.servername.as_ref()));
    let oid = server_oid(s, name, false)?;
    if !owner_check(s, CATALOG, oid, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectForeignServer, name));
    }
    let mut row = form(s, oid)?;
    if stmt.has_version {
        row.srvversion = stmt.version.clone();
    }
    if !stmt.options.is_empty() {
        let validator = foreign::wrapper(s, row.srvfdw)?.validator;
        let old = row.srvoptions.take();
        row.srvoptions = generic_options(s, CATALOG, old, &stmt.options, validator)?;
    }
    save(s, &row)?;
    Ok(ObjectAddress::new(CATALOG, oid))
}

/// Gives a server to another role: `AlterForeignServerOwner_internal`.
pub(crate) fn change_server_owner(s: &mut Session, server: Oid, to: Oid) -> SqlResult<()> {
    let mut row = form(s, server)?;
    if row.srvowner == to {
        return Ok(());
    }
    let user = s.user;
    if !is_superuser(s, user)? {
        if !owner_check(s, CATALOG, server, user)? {
            let kind = ObjectType::ObjectForeignServer;
            return Err(denied(AclResult::NotOwner, kind, &row.srvname));
        }
        check_can_set_role(s, user, to)?;
        let wrapper = foreign::wrapper(s, row.srvfdw)?;
        can_use_wrapper(s, wrapper.oid, &wrapper.name, to)?;
    }
    row.srvacl = owned_by(row.srvacl.take(), row.srvowner, to)?;
    row.srvowner = to;
    save(s, &row)?;
    change_owner(s, CATALOG, server, to)
}

/// Says of which server a table just made is: `CreateForeignTable`.
pub(crate) fn create_table(
    s: &mut Session,
    stmt: &CreateForeignTableStmt,
    table: Oid,
) -> SqlResult<()> {
    let server = server_oid(s, word(stmt.servername.as_ref()), false)?;
    let server = foreign::server(s, server)?;
    can_use_server(s, server.oid, &server.name)?;
    let validator = foreign::wrapper(s, server.wrapper)?.validator;
    let ftoptions = generic_options(s, PgForeignTable::CATALOG, None, &stmt.options, validator)?;
    add(s, &PgForeignTable { ftrelid: table, ftserver: server.oid, ftoptions })?;
    on_server(s, ObjectAddress::new(PgClass::CATALOG, table), server.oid)
}
