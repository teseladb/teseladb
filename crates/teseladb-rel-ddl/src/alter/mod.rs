//! Translated from commands/alter.c of the reference (see NOTICE): the commands that change the name, the schema, the owner
//! or the extension of an object of any kind.

mod object;
mod relation;
#[cfg(test)]
mod tests;
pub(crate) mod types;

use teseladb_rel_catalog::acl::rolespec_oid;
use teseladb_rel_catalog::dependency::{
    DependencyType, auto_extensions_of, delete_records_on, record,
};
use teseladb_rel_catalog::foreign::{server_oid, wrapper_oid};
use teseladb_rel_catalog::forms::{Form, PgForeignDataWrapper, PgForeignServer, PgNamespace};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::namespace::lookup_creation_namespace;
use teseladb_rel_catalog::object::{ObjectAddress, Search, check_ownership, object_address};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterObjectDependsStmt, AlterObjectSchemaStmt, AlterOwnerStmt, Node, ObjectType, RangeVar,
    RenameStmt,
};

use crate::database::{change_database_owner, rename_database};
use crate::foreign::{change_server_owner, change_wrapper_owner};
use crate::schema::{change_schema_owner, rename_schema};
use crate::tablespace::rename_tablespace;
pub use object::{move_object, set_owner};

/// Every object is looked for with this.
const HOW: Search = Search { lock: lock::ACCESS_EXCLUSIVE, missing_ok: false };

fn incomplete(what: &str) -> SqlError {
    SqlError::internal(format!("a command to alter an object has no {what}"))
}

fn text<'a>(of: Option<&'a String>, what: &str) -> SqlResult<&'a str> {
    of.map(String::as_str).ok_or_else(|| incomplete(what))
}

fn node(of: Option<&Node>) -> SqlResult<&Node> {
    of.ok_or_else(|| incomplete("object"))
}

fn word(of: Option<&Node>) -> SqlResult<&str> {
    node(of)?.as_string().ok_or_else(|| incomplete("name"))
}

/// The table is not there, and the user does not mind.
fn skipped(s: &mut Session, var: &RangeVar) -> ObjectAddress {
    let name = var.relname.as_deref().unwrap_or_default();
    let text = format!("relation \"{name}\" does not exist, skipping");
    s.notice(SqlError::message(Severity::Notice, states::SUCCESSFUL_COMPLETION, text));
    ObjectAddress::default()
}

/// `ALTER … RENAME TO`: `ExecRenameStmt`.
pub fn rename(s: &mut Session, stmt: &RenameStmt) -> SqlResult<ObjectAddress> {
    use ObjectType as K;
    let new = text(stmt.newname.as_ref(), "new name")?;
    let old = || text(stmt.subname.as_ref(), "old name");
    match stmt.rename_type {
        K::ObjectTabconstraint | K::ObjectDomconstraint => relation::rename_constraint(s, stmt),
        K::ObjectSchema => rename_schema(s, old()?, new),
        K::ObjectDatabase => rename_database(s, old()?, new),
        K::ObjectRole => crate::role::rename_role(s, old()?, new),
        K::ObjectTablespace => rename_tablespace(s, old()?, new),
        K::ObjectTable
        | K::ObjectSequence
        | K::ObjectView
        | K::ObjectMatview
        | K::ObjectIndex
        | K::ObjectForeignTable => relation::rename_relation(s, stmt),
        K::ObjectColumn | K::ObjectAttribute => relation::rename_column(s, stmt),
        K::ObjectRule => crate::rule::rename_rule(s, stmt),
        K::ObjectDomain | K::ObjectType => {
            types::rename(s, stmt.rename_type, node(stmt.object.as_ref())?, new)
        }
        K::ObjectAggregate
        | K::ObjectCollation
        | K::ObjectConversion
        | K::ObjectEventTrigger
        | K::ObjectFdw
        | K::ObjectForeignServer
        | K::ObjectFunction
        | K::ObjectOpclass
        | K::ObjectOpfamily
        | K::ObjectLanguage
        | K::ObjectProcedure
        | K::ObjectRoutine
        | K::ObjectStatisticExt
        | K::ObjectTsconfiguration
        | K::ObjectTsdictionary
        | K::ObjectTsparser
        | K::ObjectTstemplate
        | K::ObjectPublication
        | K::ObjectSubscription => {
            let of = object_address(s, stmt.rename_type, node(stmt.object.as_ref())?, HOW)?.address;
            object::rename(s, of, new)?;
            Ok(of)
        }
        other => Err(SqlError::internal(format!("unrecognized rename stmt type: {other:?}"))),
    }
}

/// `ALTER … SET SCHEMA`: `ExecAlterObjectSchemaStmt`. It gives the object and the schema it was in.
pub fn set_schema(
    s: &mut Session,
    stmt: &AlterObjectSchemaStmt,
) -> SqlResult<(ObjectAddress, ObjectAddress)> {
    use ObjectType as K;
    let new = text(stmt.newschema.as_ref(), "new schema")?;
    let (of, old) = match stmt.object_type {
        K::ObjectForeignTable
        | K::ObjectSequence
        | K::ObjectTable
        | K::ObjectView
        | K::ObjectMatview => relation::set_schema(s, stmt, new)?,
        K::ObjectDomain | K::ObjectType => {
            types::set_schema(s, stmt.object_type, node(stmt.object.as_ref())?, new)?
        }
        K::ObjectExtension => crate::extension::set_schema(s, word(stmt.object.as_ref())?, new)?,
        K::ObjectAggregate
        | K::ObjectCollation
        | K::ObjectConversion
        | K::ObjectFunction
        | K::ObjectOperator
        | K::ObjectOpclass
        | K::ObjectOpfamily
        | K::ObjectProcedure
        | K::ObjectRoutine
        | K::ObjectStatisticExt
        | K::ObjectTsconfiguration
        | K::ObjectTsdictionary
        | K::ObjectTsparser
        | K::ObjectTstemplate => {
            let of = object_address(s, stmt.object_type, node(stmt.object.as_ref())?, HOW)?.address;
            let to = lookup_creation_namespace(s, new)?;
            (of, object::set_schema(s, of, to)?)
        }
        other => {
            let text = format!("unrecognized AlterObjectSchemaStmt type: {other:?}");
            return Err(SqlError::internal(text));
        }
    };
    Ok((of, ObjectAddress::new(PgNamespace::CATALOG, old)))
}

/// `ALTER … OWNER TO`: `ExecAlterOwnerStmt`.
pub fn owner(s: &mut Session, stmt: &AlterOwnerStmt) -> SqlResult<ObjectAddress> {
    use ObjectType as K;
    let role = stmt.newowner.as_deref().ok_or_else(|| incomplete("new owner"))?;
    let to = rolespec_oid(s, role, false)?;
    let of = stmt.object.as_ref();
    match stmt.object_type {
        K::ObjectSchema => {
            let name = word(of)?;
            let schema = teseladb_rel_catalog::namespace::get_namespace_oid(s, name, false)?;
            change_schema_owner(s, schema, to)?;
            Ok(ObjectAddress::new(PgNamespace::CATALOG, schema))
        }
        K::ObjectDatabase => change_database_owner(s, word(of)?, to),
        K::ObjectPublication => crate::publication::owner(s, word(of)?, to),
        K::ObjectFdw => {
            let wrapper = wrapper_oid(s, word(of)?, false)?;
            change_wrapper_owner(s, wrapper, to)?;
            Ok(ObjectAddress::new(PgForeignDataWrapper::CATALOG, wrapper))
        }
        K::ObjectForeignServer => {
            let server = server_oid(s, word(of)?, false)?;
            change_server_owner(s, server, to)?;
            Ok(ObjectAddress::new(PgForeignServer::CATALOG, server))
        }
        K::ObjectType | K::ObjectDomain => types::owner(s, stmt.object_type, node(of)?, to),
        K::ObjectAggregate
        | K::ObjectCollation
        | K::ObjectConversion
        | K::ObjectFunction
        | K::ObjectLanguage
        | K::ObjectLargeobject
        | K::ObjectOperator
        | K::ObjectOpclass
        | K::ObjectOpfamily
        | K::ObjectProcedure
        | K::ObjectRoutine
        | K::ObjectStatisticExt
        | K::ObjectTablespace
        | K::ObjectTsdictionary
        | K::ObjectTsconfiguration => {
            let of = object_address(s, stmt.object_type, node(of)?, HOW)?.address;
            set_owner(s, of, to)?;
            Ok(of)
        }
        other => Err(SqlError::internal(format!("unrecognized AlterOwnerStmt type: {other:?}"))),
    }
}

/// `ALTER … DEPENDS ON EXTENSION`: `ExecAlterObjectDependsStmt`. It gives the object and the extension.
pub fn depends(
    s: &mut Session,
    stmt: &AlterObjectDependsStmt,
) -> SqlResult<(ObjectAddress, ObjectAddress)> {
    let object = node(stmt.object.as_ref());
    // The name of the relation goes before that of what is in it.
    let written = match (&stmt.relation, stmt.object.as_ref()) {
        (Some(var), object) => {
            let mut names: Vec<Node> = [&var.catalogname, &var.schemaname, &var.relname]
                .into_iter()
                .flatten()
                .map(|n| Node::string(n.as_str()))
                .collect();
            match object {
                Some(Node::List(rest)) => names.extend(rest.iter().cloned()),
                Some(name) => names.push(name.clone()),
                None => {}
            }
            Node::List(names)
        }
        (None, _) => object?.clone(),
    };
    let found = object_address(s, stmt.object_type, &written, HOW)?;
    let user = s.user;
    check_ownership(s, user, stmt.object_type, found, &written)?;
    let of = found.address;
    let extension = node(stmt.extname.as_ref())?;
    let extension = object_address(s, ObjectType::ObjectExtension, extension, HOW)?.address;
    let how = DependencyType::AutoExtension;
    if stmt.remove {
        delete_records_on(s, of.catalog, of.object, how, extension)?;
    } else if !auto_extensions_of(s, of.catalog, of.object)?.contains(&extension.object) {
        record(s, of, extension, how)?;
    }
    Ok((of, extension))
}
