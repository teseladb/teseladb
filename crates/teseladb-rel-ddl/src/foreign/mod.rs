//! Translated from commands/foreigncmds.c of the reference (see NOTICE): the commands of the wrappers of the data of other
//! places, their servers, the users of these and their tables. The changes of the options are in `alter_table`.

mod import;
mod mapping;
mod server;
#[cfg(test)]
mod tests;
mod wrapper;

pub(crate) use import::import_schema;
pub(crate) use mapping::{alter_mapping, create_mapping, drop_mapping};
pub(crate) use server::{alter_server, change_server_owner, create_server, create_table};
pub(crate) use wrapper::{alter_wrapper, change_wrapper_owner, create_wrapper};

use teseladb_rel_catalog::acl::{Acl, AclResult, object_check, require};
use teseladb_rel_catalog::forms::{Form, PgForeignServer};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_USAGE, ObjectType};

/// The name a command always has.
fn word(name: Option<&String>) -> &str {
    name.map(String::as_str).unwrap_or_default()
}

fn skipped(s: &mut Session, text: String) {
    s.notice(SqlError::message(Severity::Notice, states::DUPLICATE_OBJECT, text));
}

fn repeated(text: String) -> SqlError {
    SqlError::new(states::DUPLICATE_OBJECT, text)
}

/// The privileges of an object that goes from a role to another.
fn owned_by(acl: Option<Datum>, old: Oid, new: Oid) -> SqlResult<Option<Datum>> {
    acl.map(|list| Acl::from_datum(&list)?.with_owner(old, new).to_datum()).transpose()
}

/// Fails if the user cannot use a server.
fn can_use_server(s: &mut Session, server: Oid, name: &str) -> SqlResult<AclResult> {
    let user = s.user;
    let result = object_check(s, PgForeignServer::CATALOG, server, user, ACL_USAGE)?;
    require(result, ObjectType::ObjectForeignServer, name).map(|()| result)
}
