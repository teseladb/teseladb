//! Translated from catalog/pg_depend.c of the reference (see NOTICE): the rows that say what an object depends on.

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

use super::{DependencyType, is_pinned, remove, rows_of, rows_on, unique};
use crate::describe::description;
use crate::forms::{Form, PgDepend};
use crate::object::address::lock_object;
use crate::object::{ObjectAddress, property};
use crate::syscache::object_row;
use crate::{increment, lock};

/// Notes that an object depends on another.
pub fn record(
    s: &mut Session,
    depender: ObjectAddress,
    referenced: ObjectAddress,
    how: DependencyType,
) -> SqlResult<()> {
    record_all(s, depender, &[referenced], how)
}

/// Notes that an object depends on others.
pub fn record_all(
    s: &mut Session,
    depender: ObjectAddress,
    referenced: &[ObjectAddress],
    how: DependencyType,
) -> SqlResult<()> {
    let catalog = s.catalog();
    for on in referenced {
        if is_pinned(on.catalog, on.object) {
            continue;
        }
        lock_and_check(s, on.catalog, on.object)?;
        let row = PgDepend {
            classid: depender.catalog,
            objid: depender.object,
            objsubid: depender.sub,
            refclassid: on.catalog,
            refobjid: on.object,
            refobjsubid: on.sub,
            deptype: how.letter(),
        };
        catalog.insert(s, PgDepend::CATALOG, row.row())?;
    }
    Ok(())
}

/// The same, each of them once.
pub fn record_unique(
    s: &mut Session,
    depender: ObjectAddress,
    referenced: Vec<ObjectAddress>,
    how: DependencyType,
) -> SqlResult<()> {
    record_all(s, depender, &unique(referenced), how)
}

/// Locks an object something will depend on, so that it stays, and looks whether it is still there.
fn lock_and_check(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<()> {
    lock_object(s, ObjectAddress::new(catalog, object), lock::ACCESS_SHARE)?;
    if object_row(s, catalog, object)?.is_some() {
        return Ok(());
    }
    // The same command may have made it.
    increment(s)?;
    if object_row(s, catalog, object)?.is_some() {
        return Ok(());
    }
    let name = property(catalog).map_or("object", |p| p.name);
    let text = format!("referenced {name} was concurrently dropped");
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

/// Forgets what an object depends on, and says how many rows there were. The membership in an extension can stay.
pub fn delete_records(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
    keep_extension: bool,
) -> SqlResult<usize> {
    let kept = |r: &PgDepend| keep_extension && r.deptype == DependencyType::Extension.letter();
    delete_where(s, catalog, object, |r| !kept(r))
}

/// Forgets the dependencies of a kind an object has on those of a catalog.
pub fn delete_records_of_class(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
    on: Oid,
    how: DependencyType,
) -> SqlResult<usize> {
    delete_where(s, catalog, object, |r| r.refclassid == on && r.deptype == how.letter())
}

/// Forgets the dependencies of a kind an object has on another.
pub fn delete_records_on(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
    how: DependencyType,
    on: ObjectAddress,
) -> SqlResult<usize> {
    delete_where(s, catalog, object, |r| {
        (r.refclassid, r.refobjid, r.deptype) == (on.catalog, on.object, how.letter())
    })
}

fn delete_where(
    s: &mut Session,
    catalog: Oid,
    object: Oid,
    which: impl Fn(&PgDepend) -> bool,
) -> SqlResult<usize> {
    let mut found = rows_of(s, ObjectAddress::new(catalog, object))?;
    found.retain(which);
    remove(s, &found)?;
    Ok(found.len())
}

/// Writes some rows again with a change; without one they go.
fn rewrite(
    s: &mut Session,
    found: &[PgDepend],
    change: Option<&dyn Fn(&mut PgDepend)>,
) -> SqlResult<usize> {
    remove(s, found)?;
    if let Some(change) = change {
        let catalog = s.catalog();
        for row in found {
            let mut row = row.clone();
            change(&mut row);
            catalog.insert(s, PgDepend::CATALOG, row.row())?;
        }
    }
    Ok(found.len())
}

/// Makes an object depend on another in place of an old one of the same catalog, and says how many rows changed.
pub fn change_reference(
    s: &mut Session,
    depender: ObjectAddress,
    on: Oid,
    old: Oid,
    new: Oid,
) -> SqlResult<usize> {
    let depender = ObjectAddress::new(depender.catalog, depender.object);
    let pinned = is_pinned(on, new);
    if is_pinned(on, old) {
        // The old one has no rows. It is taken as a normal dependency, as those on a schema are.
        if !pinned {
            record(s, depender, ObjectAddress::new(on, new), DependencyType::Normal)?;
        }
        return Ok(1);
    }
    if !pinned {
        lock_and_check(s, on, new)?;
    }
    let mut found = rows_of(s, depender)?;
    found.retain(|r| (r.refclassid, r.refobjid) == (on, old));
    let change = |r: &mut PgDepend| r.refobjid = new;
    rewrite(s, &found, if pinned { None } else { Some(&change) })
}

/// Gives to an object what another of its catalog depends on.
pub fn move_depender(s: &mut Session, catalog: Oid, old: Oid, new: Oid) -> SqlResult<usize> {
    let found = rows_of(s, ObjectAddress::new(catalog, old))?;
    rewrite(s, &found, Some(&|r: &mut PgDepend| r.objid = new))
}

/// Makes what depends on an object depend on another of its catalog.
pub fn move_references(s: &mut Session, catalog: Oid, old: Oid, new: Oid) -> SqlResult<usize> {
    let from = ObjectAddress::new(catalog, old);
    if is_pinned(catalog, old) {
        let what = description(s, from, false)?.unwrap_or_default();
        return Err(SqlError::unsupported(format!(
            "cannot remove dependency on {what} because it is a system object"
        )));
    }
    let found = rows_on(s, from)?;
    let change = |r: &mut PgDepend| r.refobjid = new;
    rewrite(s, &found, if is_pinned(catalog, new) { None } else { Some(&change) })
}
