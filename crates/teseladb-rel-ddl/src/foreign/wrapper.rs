//! `CREATE FOREIGN DATA WRAPPER` and `ALTER FOREIGN DATA WRAPPER`.

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::dependency::{
    DependencyType, change_owner, delete_records_of_class, record, record_on_current_extension,
    record_owner,
};
use teseladb_rel_catalog::foreign::wrapper_oid;
use teseladb_rel_catalog::forms::{Form, PgForeignDataWrapper, PgProc};
use teseladb_rel_catalog::lsyscache::get_func_rettype;
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_type::{FDW_HANDLEROID, INTERNALOID, OIDOID, TEXTARRAYOID, TEXTOID};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterFdwStmt, CreateFdwStmt, DefElem, Node};
use teseladb_rel_parse::analyze::func::lookup_function;

use super::{owned_by, repeated, word};
use crate::alter_table::generic_options;
use crate::define;
use crate::rows::{add, cached, new_oid, save};

/// What a command says of the functions of a wrapper: nothing, or a function, which is 0 for `NO`.
#[derive(Clone, Copy, Debug, Default)]
struct Functions {
    handler: Option<Oid>,
    validator: Option<Oid>,
    connection: Option<Oid>,
}

/// A function of an option, which has to return this type if one is said; 0 for `NO`.
fn function(
    s: &mut Session,
    option: &DefElem,
    arguments: &[Oid],
    result: Option<(Oid, &str)>,
) -> SqlResult<Oid> {
    let name = match &option.arg {
        None => return Ok(Oid::INVALID),
        Some(Node::List(name)) => name,
        Some(other) => {
            return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
        }
    };
    let found = lookup_function(s, name, Some(arguments), false)?;
    if let Some((result, noun)) = result
        && get_func_rettype(s, found)? != result
    {
        let text = format!("function {} must return type {noun}", name_list_to_string(name));
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    Ok(found)
}

fn functions(s: &mut Session, given: &[Node], text: &str) -> SqlResult<Functions> {
    let mut out = Functions::default();
    for option in define::options(given)? {
        let place = match define::name(option) {
            "handler" => &mut out.handler,
            "validator" => &mut out.validator,
            "connection" => &mut out.connection,
            other => {
                return Err(SqlError::internal(format!("option \"{other}\" not recognized")));
            }
        };
        if place.is_some() {
            return Err(define::conflicting(option, text));
        }
        *place = Some(match define::name(option) {
            "handler" => function(s, option, &[], Some((FDW_HANDLEROID, "fdw_handler")))?,
            // What it returns is not looked at.
            "validator" => function(s, option, &[TEXTARRAYOID, OIDOID], None)?,
            _ => {
                let arguments = [OIDOID, OIDOID, INTERNALOID];
                function(s, option, &arguments, Some((TEXTOID, "text")))?
            }
        });
    }
    Ok(out)
}

fn record_functions(s: &mut Session, of: &PgForeignDataWrapper) -> SqlResult<()> {
    let own = ObjectAddress::new(PgForeignDataWrapper::CATALOG, of.oid);
    for function in [of.fdwhandler, of.fdwvalidator, of.fdwconnection] {
        if function.is_valid() {
            let on = ObjectAddress::new(PgProc::CATALOG, function);
            record(s, own, on, DependencyType::Normal)?;
        }
    }
    Ok(())
}

fn only_superusers(s: &mut Session, doing: &str, name: &str) -> SqlResult<()> {
    let user = s.user;
    if is_superuser(s, user)? {
        return Ok(());
    }
    let hint = format!("Must be superuser to {doing} a foreign-data wrapper.");
    Err(refused(doing, name).hint(hint))
}

fn refused(doing: &str, name: &str) -> SqlError {
    let text = format!("permission denied to {doing} foreign-data wrapper \"{name}\"");
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
}

/// `CREATE FOREIGN DATA WRAPPER`: `CreateForeignDataWrapper`.
pub(crate) fn create_wrapper(
    s: &mut Session,
    stmt: &CreateFdwStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let name = word(stmt.fdwname.as_ref());
    only_superusers(s, "create", name)?;
    if wrapper_oid(s, name, true)?.is_valid() {
        return Err(repeated(format!("foreign-data wrapper \"{name}\" already exists")));
    }
    let oid = new_oid::<PgForeignDataWrapper>(s)?;
    let given = functions(s, &stmt.func_options, text)?;
    let fdwvalidator = given.validator.unwrap_or_default();
    let catalog = PgForeignDataWrapper::CATALOG;
    let row = PgForeignDataWrapper {
        oid,
        fdwname: name.to_owned(),
        fdwowner: s.user,
        fdwhandler: given.handler.unwrap_or_default(),
        fdwvalidator,
        fdwconnection: given.connection.unwrap_or_default(),
        fdwacl: None,
        fdwoptions: generic_options(s, catalog, None, &stmt.options, fdwvalidator)?,
    };
    add(s, &row)?;
    record_functions(s, &row)?;
    record_owner(s, catalog, oid, row.fdwowner)?;
    let own = ObjectAddress::new(catalog, oid);
    record_on_current_extension(s, own, false)?;
    Ok(own)
}

fn warn(s: &mut Session, text: &str) {
    s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
}

/// `ALTER FOREIGN DATA WRAPPER`: `AlterForeignDataWrapper`.
pub(crate) fn alter_wrapper(
    s: &mut Session,
    stmt: &AlterFdwStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let name = word(stmt.fdwname.as_ref());
    only_superusers(s, "alter", name)?;
    let oid = wrapper_oid(s, name, false)?;
    let mut row = form(s, oid)?;
    let given = functions(s, &stmt.func_options, text)?;
    if let Some(handler) = given.handler {
        row.fdwhandler = handler;
        warn(
            s,
            "changing the foreign-data wrapper handler can change behavior of existing foreign tables",
        );
    }
    if let Some(validator) = given.validator {
        row.fdwvalidator = validator;
        if validator.is_valid() {
            warn(
                s,
                "changing the foreign-data wrapper validator can cause the options for dependent objects to become invalid",
            );
        }
    }
    if let Some(connection) = given.connection {
        let old = std::mem::replace(&mut row.fdwconnection, connection);
        if old.is_valid() && connection.is_valid() {
            warn(
                s,
                "changing the foreign-data wrapper connection function can cause the options for dependent objects to become invalid",
            );
        } else if old.is_valid() {
            warn(
                s,
                "removing the foreign-data wrapper connection function will cause dependent subscriptions to fail",
            );
        }
    }
    let catalog = PgForeignDataWrapper::CATALOG;
    if !stmt.options.is_empty() {
        let old = row.fdwoptions.take();
        row.fdwoptions = generic_options(s, catalog, old, &stmt.options, row.fdwvalidator)?;
    }
    save(s, &row)?;
    if given.handler.or(given.validator).or(given.connection).is_some() {
        delete_records_of_class(s, catalog, oid, PgProc::CATALOG, DependencyType::Normal)?;
        record_functions(s, &row)?;
    }
    Ok(ObjectAddress::new(catalog, oid))
}

fn form(s: &mut Session, oid: Oid) -> SqlResult<PgForeignDataWrapper> {
    let what = format!("foreign-data wrapper {oid}");
    cached(s, CacheId::Foreigndatawrapperoid, &[oid.into()], &what)
}

/// Gives a wrapper to another role: only superusers can, and only to one of them.
pub(crate) fn change_wrapper_owner(s: &mut Session, wrapper: Oid, to: Oid) -> SqlResult<()> {
    let mut row = form(s, wrapper)?;
    only_superusers(s, "change owner of", &row.fdwname)?;
    if !is_superuser(s, to)? {
        return Err(refused("change owner of", &row.fdwname)
            .hint("The owner of a foreign-data wrapper must be a superuser."));
    }
    if row.fdwowner == to {
        return Ok(());
    }
    row.fdwacl = owned_by(row.fdwacl.take(), row.fdwowner, to)?;
    row.fdwowner = to;
    save(s, &row)?;
    change_owner(s, PgForeignDataWrapper::CATALOG, wrapper, to)
}
