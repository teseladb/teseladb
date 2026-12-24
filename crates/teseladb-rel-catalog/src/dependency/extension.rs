//! Translated from catalog/pg_depend.c of the reference (see NOTICE): the members of the extensions.

use teseladb_rel_core::ids::{pg_extension, pg_type};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::{DependencyType, record, rows_of, rows_on};
use crate::describe::description;
use crate::object::ObjectAddress;
use crate::syscache::object_row;

const EXTENSIONS: Oid = pg_extension::EXTENSION_RELATION_ID;

/// The extension whose script runs in this session: what it creates is of it.
#[derive(Clone, Copy, Debug, Default)]
pub struct CurrentExtension(pub Option<Oid>);

/// The extension an object is a member of, or 0.
pub fn extension_of(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Oid> {
    let found = rows_of(s, ObjectAddress::new(catalog, object))?;
    let member = DependencyType::Extension.letter();
    let own = found.iter().find(|r| r.refclassid == EXTENSIONS && r.deptype == member);
    Ok(own.map(|r| r.refobjid).unwrap_or_default())
}

/// The extensions an object goes with without being a member.
pub fn auto_extensions_of(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Vec<Oid>> {
    let found = rows_of(s, ObjectAddress::new(catalog, object))?;
    let goes = DependencyType::AutoExtension.letter();
    let own = found.iter().filter(|r| r.refclassid == EXTENSIONS && r.deptype == goes);
    Ok(own.map(|r| r.refobjid).collect())
}

/// The type of a name an extension has as a member, or 0.
pub fn extension_type(s: &mut Session, extension: Oid, name: &str) -> SqlResult<Oid> {
    for row in rows_on(s, ObjectAddress::new(EXTENSIONS, extension))? {
        if row.classid == pg_type::TYPE_RELATION_ID
            && row.deptype == DependencyType::Extension.letter()
            && let Some(found) = object_row(s, row.classid, row.objid)?
            && found.str(pg_type::TYPNAME)? == name
        {
            return Ok(row.objid);
        }
    }
    Ok(Oid::INVALID)
}

fn error(s: &mut Session, object: ObjectAddress, how: &str, extension: Oid) -> SqlResult<SqlError> {
    let what = description(s, object, false)?.unwrap_or_default();
    let row = object_row(s, EXTENSIONS, extension)?;
    let name = row.map(|r| r.str(pg_extension::EXTNAME).map(str::to_owned)).transpose()?;
    let text = format!("{what} is {how} member of extension \"{}\"", name.unwrap_or_default());
    Ok(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text))
}

/// Notes that an object is a member of the extension whose script runs, if one does. `replaced` says that `CREATE OR
/// REPLACE` found it there: the extension has to have it already.
pub fn record_on_current_extension(
    s: &mut Session,
    object: ObjectAddress,
    replaced: bool,
) -> SqlResult<()> {
    let Some(current) = s.slot::<CurrentExtension>().0 else { return Ok(()) };
    if replaced {
        let old = extension_of(s, object.catalog, object.object)?;
        if old == current {
            return Ok(());
        }
        if old.is_valid() {
            return Err(error(s, object, "already a", old)?);
        }
        return Err(error(s, object, "not a", current)?
            .detail("An extension is not allowed to replace an object that it does not own."));
    }
    record(s, object, ObjectAddress::new(EXTENSIONS, current), DependencyType::Extension)
}

/// Fails when `CREATE … IF NOT EXISTS` in the script of an extension finds an object that is not of the extension.
pub fn check_membership(s: &mut Session, object: ObjectAddress) -> SqlResult<()> {
    let Some(current) = s.slot::<CurrentExtension>().0 else { return Ok(()) };
    if extension_of(s, object.catalog, object.object)? == current {
        return Ok(());
    }
    Err(error(s, object, "not a", current)?.detail(
        "An extension may only use CREATE ... IF NOT EXISTS to skip object creation if the conflicting object is one that it already owns.",
    ))
}
