//! Translated from the members of an extension of commands/extension.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{object_check, require};
use teseladb_rel_catalog::dependency::{
    DependencyType, change_reference, delete_records_of_class, extension_of, record, rows_on,
};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::{Form, PgClass, PgExtension, PgNamespace, PgType};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_array_type, get_namespace_name, get_range_multirange, get_typtype,
};
use teseladb_rel_catalog::namespace::lookup_creation_namespace;
use teseladb_rel_catalog::object::{ObjectAddress, Search, check_ownership, object_address};
use teseladb_rel_core::ids::pg_type::TYPTYPE_RANGE;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::{ACL_CREATE, AlterExtensionContentsStmt, ObjectType};

use super::control::Control;
use super::{address, form, locked, own};
use crate::acl::initial;
use crate::alter::move_object;
use crate::rows::{class, save};

const NOT_READY: SqlState = states::OBJECT_NOT_IN_PREREQUISITE_STATE;

/// `ALTER EXTENSION … ADD` and `DROP`. It gives the extension and the object.
pub fn change_contents(
    s: &mut Session,
    stmt: &AlterExtensionContentsStmt,
) -> SqlResult<(ObjectAddress, ObjectAddress)> {
    use ObjectType as K;
    let name = stmt.extname.as_deref().unwrap_or_default();
    if matches!(
        stmt.objtype,
        K::ObjectDatabase
            | K::ObjectExtension
            | K::ObjectIndex
            | K::ObjectPublication
            | K::ObjectRole
            | K::ObjectStatisticExt
            | K::ObjectSubscription
            | K::ObjectTablespace
    ) {
        let text = "cannot add an object of this type to an extension";
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
    }
    let extension = locked(s, name, false)?;
    own(s, extension, name)?;
    let written =
        stmt.object.as_ref().ok_or_else(|| SqlError::internal("a command has no object"))?;
    let how = Search { lock: lock::SHARE_UPDATE_EXCLUSIVE, missing_ok: false };
    let found = object_address(s, stmt.objtype, written, how)?;
    let object = found.address;
    let user = s.user;
    check_ownership(s, user, stmt.objtype, found, written)?;
    change(s, extension, name, object, stmt.action > 0)?;
    Ok((address(extension), object))
}

/// `ExecAlterExtensionContentsRecurse`: an object and the types that go with it.
fn change(
    s: &mut Session,
    extension: Oid,
    name: &str,
    object: ObjectAddress,
    add: bool,
) -> SqlResult<()> {
    let old = extension_of(s, object.catalog, object.object)?;
    if add {
        if old.is_valid() {
            let what = description(s, object, false)?.unwrap_or_default();
            let of = form(s, old)?.extname;
            let text = format!("{what} is already a member of extension \"{of}\"");
            return Err(SqlError::new(NOT_READY, text));
        }
        if object.catalog == PgNamespace::CATALOG
            && object.object == form(s, extension)?.extnamespace
        {
            let schema = get_namespace_name(s, object.object)?.unwrap_or_default();
            let text = format!(
                "cannot add schema \"{schema}\" to extension \"{name}\" because the schema contains the extension"
            );
            return Err(SqlError::new(NOT_READY, text));
        }
        record(s, object, address(extension), DependencyType::Extension)?;
        initial::enter(s, object)?;
    } else {
        if old != extension {
            let what = description(s, object, false)?.unwrap_or_default();
            let text = format!("{what} is not a member of extension \"{name}\"");
            return Err(SqlError::new(NOT_READY, text));
        }
        let (on, how) = (PgExtension::CATALOG, DependencyType::Extension);
        if delete_records_of_class(s, object.catalog, object.object, on, how)? != 1 {
            return Err(SqlError::internal("unexpected number of extension dependency records"));
        }
        if object.catalog == PgClass::CATALOG {
            remove_config(s, extension, object.object)?;
        }
        initial::leave(s, object)?;
    }
    let mut along = Vec::new();
    if object.catalog == PgType::CATALOG {
        along.push(get_array_type(s, object.object)?);
        if get_typtype(s, object.object)? == TYPTYPE_RANGE {
            let multirange = get_range_multirange(s, object.object)?;
            if !multirange.is_valid() {
                let name = format_type_be(s, object.object)?;
                let text = format!("could not find multirange type for data type {name}");
                return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
            }
            along.push(multirange);
        }
    } else if object.catalog == PgClass::CATALOG {
        along.push(class(s, object.object)?.reltype);
    }
    for other in along.into_iter().filter(|t| t.is_valid()) {
        change(s, extension, name, ObjectAddress::new(PgType::CATALOG, other), add)?;
    }
    Ok(())
}

/// The tables whose rows a dump keeps, with their conditions.
fn config(row: &PgExtension) -> SqlResult<(Vec<Oid>, Vec<String>)> {
    let tables = row.extconfig.clone().unwrap_or_default();
    let conditions = row.extcondition.clone().unwrap_or_default();
    if tables.len() != conditions.len() {
        return Err(SqlError::internal("extconfig and extcondition arrays do not match"));
    }
    Ok((tables, conditions))
}

/// Notes a table whose rows a dump keeps: the end of `pg_extension_config_dump`.
pub(super) fn add_config(
    s: &mut Session,
    extension: Oid,
    table: Oid,
    condition: &str,
) -> SqlResult<()> {
    let row = form(s, extension)?;
    let (mut tables, mut conditions) = config(&row)?;
    match tables.iter().position(|t| *t == table) {
        Some(at) => condition.clone_into(&mut conditions[at]),
        None => {
            tables.push(table);
            conditions.push(condition.to_owned());
        }
    }
    let row = PgExtension { extconfig: Some(tables), extcondition: Some(conditions), ..row };
    save(s, &row)
}

/// Forgets a table whose rows a dump keeps: `extension_config_remove`.
pub(crate) fn remove_config(s: &mut Session, extension: Oid, table: Oid) -> SqlResult<()> {
    let row = form(s, extension)?;
    if !row.extconfig.as_ref().is_some_and(|t| t.contains(&table)) {
        return Ok(());
    }
    let (tables, conditions) = config(&row)?;
    let left = tables.into_iter().zip(conditions).filter(|(t, _)| *t != table);
    let (tables, conditions): (Vec<_>, Vec<_>) = left.unzip();
    let any = !tables.is_empty();
    let row = PgExtension {
        extconfig: any.then_some(tables),
        extcondition: any.then_some(conditions),
        ..row
    };
    save(s, &row)
}

/// `ALTER EXTENSION … SET SCHEMA`: `AlterExtensionNamespace`. It gives the old schema too.
pub fn set_schema(s: &mut Session, name: &str, new: &str) -> SqlResult<(ObjectAddress, Oid)> {
    let extension = locked(s, name, false)?;
    let to = lookup_creation_namespace(s, new)?;
    own(s, extension, name)?;
    let user = s.user;
    let result = object_check(s, PgNamespace::CATALOG, to, user, ACL_CREATE)?;
    require(result, ObjectType::ObjectSchema, new)?;
    if extension_of(s, PgNamespace::CATALOG, to)? == extension {
        let text = format!(
            "cannot move extension \"{name}\" into schema \"{new}\" because the extension contains the schema"
        );
        return Err(SqlError::new(NOT_READY, text));
    }
    let row = form(s, extension)?;
    let from = row.extnamespace;
    if from == to {
        return Ok((ObjectAddress::default(), Oid::INVALID));
    }
    let cannot =
        || SqlError::unsupported(format!("extension \"{name}\" does not support SET SCHEMA"));
    if !row.extrelocatable {
        return Err(cannot());
    }
    let mut moved = Vec::new();
    for on in rows_on(s, address(extension))? {
        if on.deptype == DependencyType::Normal.letter() && on.classid == PgExtension::CATALOG {
            let other = form(s, on.objid)?.extname;
            if Control::of(s, &other)?.no_relocate.iter().any(|n| n == name) {
                let text = format!(
                    "cannot SET SCHEMA of extension \"{name}\" because other extensions prevent it"
                );
                let detail = format!(
                    "Extension \"{other}\" requests no relocation of extension \"{name}\"."
                );
                return Err(SqlError::unsupported(text).detail(detail));
            }
        }
        if on.deptype != DependencyType::Extension.letter() {
            continue;
        }
        if on.objsubid != 0 {
            let text = "extension should not have a sub-object dependency";
            return Err(SqlError::internal(text));
        }
        let member = ObjectAddress::new(on.classid, on.objid);
        let was = move_object(s, member, to, &mut moved)?;
        if was.is_valid() && was != from {
            let what = description(s, member, false)?.unwrap_or_default();
            let schema = get_namespace_name(s, from)?.unwrap_or_default();
            let detail = format!("{what} is not in the extension's schema \"{schema}\".");
            return Err(cannot().detail(detail));
        }
    }
    save(s, &PgExtension { extnamespace: to, ..row })?;
    if change_reference(s, address(extension), PgNamespace::CATALOG, from, to)? != 1 {
        let text = format!("could not change schema dependency for extension {name}");
        return Err(SqlError::internal(text));
    }
    Ok((address(extension), from))
}
