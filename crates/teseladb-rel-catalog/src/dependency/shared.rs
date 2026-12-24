//! Translated from catalog/pg_shdepend.c of the reference (see NOTICE): what depends on the roles, the databases and the
//! tablespaces.

use teseladb_rel_core::ids::*;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use super::{SharedType, is_pinned, is_shared, remove};
use crate::describe::description;
use crate::forms::{Form, PgShdepend};
use crate::lock;
use crate::object::ObjectAddress;
use crate::object::address::lock_object;
use crate::syscache::object_row;

const ROLES: Oid = pg_authid::AUTH_ID_RELATION_ID;
const TABLESPACES: Oid = pg_tablespace::TABLE_SPACE_RELATION_ID;
const DATABASES: Oid = pg_database::DATABASE_RELATION_ID;

/// How many objects a message names.
const REPORTED: usize = 100;

fn rows(s: &mut Session, filter: &[(i16, Datum)]) -> SqlResult<Vec<PgShdepend>> {
    let catalog = s.catalog();
    catalog.scan(s, PgShdepend::CATALOG, filter)?.iter().map(|r| PgShdepend::of(r)).collect()
}

/// The database of the rows of an object: none for one of the whole cluster.
fn database_of(s: &Session, catalog: Oid) -> Oid {
    if is_shared(catalog) { Oid::INVALID } else { s.database }
}

fn rows_of(s: &mut Session, object: ObjectAddress, parts: bool) -> SqlResult<Vec<PgShdepend>> {
    let mut filter = vec![
        (pg_shdepend::DBID, database_of(s, object.catalog).into()),
        (pg_shdepend::CLASSID, object.catalog.into()),
        (pg_shdepend::OBJID, object.object.into()),
    ];
    if !parts {
        filter.push((pg_shdepend::OBJSUBID, object.sub.into()));
    }
    rows(s, &filter)
}

/// The rows of what depends on an object of the cluster, in any database.
pub fn shared_rows_on(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Vec<PgShdepend>> {
    let filter =
        [(pg_shdepend::REFCLASSID, catalog.into()), (pg_shdepend::REFOBJID, object.into())];
    rows(s, &filter)
}

/// Locks an object of the cluster, so that it stays, and looks whether it is still there.
pub fn lock_and_check(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<()> {
    lock_object(s, ObjectAddress::new(catalog, object), lock::ACCESS_SHARE)?;
    let kind = match catalog {
        ROLES => "role",
        TABLESPACES => "tablespace",
        DATABASES => "database",
        _ => {
            return Err(SqlError::internal(format!("unrecognized shared classId: {catalog}")));
        }
    };
    if object_row(s, catalog, object)?.is_some() {
        return Ok(());
    }
    let text = format!("{kind} {object} was concurrently dropped");
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

fn add(s: &mut Session, of: ObjectAddress, on: ObjectAddress, how: SharedType) -> SqlResult<()> {
    lock_and_check(s, on.catalog, on.object)?;
    let row = PgShdepend {
        dbid: database_of(s, of.catalog),
        classid: of.catalog,
        objid: of.object,
        objsubid: of.sub,
        refclassid: on.catalog,
        refobjid: on.object,
        deptype: how.letter(),
    };
    s.catalog().insert(s, PgShdepend::CATALOG, row.row())
}

/// Notes that an object depends on one of the cluster.
pub fn record_shared(
    s: &mut Session,
    of: ObjectAddress,
    on: ObjectAddress,
    how: SharedType,
) -> SqlResult<()> {
    if is_pinned(on.catalog, on.object) { Ok(()) } else { add(s, of, on, how) }
}

/// Notes who owns a new object.
pub fn record_owner(s: &mut Session, catalog: Oid, object: Oid, owner: Oid) -> SqlResult<()> {
    let on = ObjectAddress::new(ROLES, owner);
    record_shared(s, ObjectAddress::new(catalog, object), on, SharedType::Owner)
}

/// Notes the tablespace of a new object.
pub fn record_tablespace(s: &mut Session, catalog: Oid, object: Oid, on: Oid) -> SqlResult<()> {
    let on = ObjectAddress::new(TABLESPACES, on);
    record_shared(s, ObjectAddress::new(catalog, object), on, SharedType::Tablespace)
}

/// Changes the only dependency of a kind an object has.
fn change(s: &mut Session, of: ObjectAddress, on: ObjectAddress, how: SharedType) -> SqlResult<()> {
    lock_and_check(s, on.catalog, on.object)?;
    let mut old = rows_of(s, of, false)?;
    old.retain(|r| r.deptype == how.letter());
    if old.len() > 1 {
        return Err(SqlError::internal(format!(
            "multiple pg_shdepend entries for object {}/{}/{} deptype {}",
            of.catalog,
            of.object,
            of.sub,
            char::from(how.letter())
        )));
    }
    if old.first().is_some_and(|r| (r.refclassid, r.refobjid) == (on.catalog, on.object)) {
        return Ok(());
    }
    remove(s, &old)?;
    record_shared(s, of, on, how)
}

/// Forgets the dependencies of an object, or of it and its parts, on one of the cluster or on all, of a kind or of all.
fn forget(
    s: &mut Session,
    of: ObjectAddress,
    parts: bool,
    on: Option<ObjectAddress>,
    how: Option<SharedType>,
) -> SqlResult<()> {
    let mut found = rows_of(s, of, parts)?;
    found.retain(|r| {
        on.is_none_or(|o| (r.refclassid, r.refobjid) == (o.catalog, o.object))
            && how.is_none_or(|h| r.deptype == h.letter())
    });
    remove(s, &found)
}

/// Changes who owns an object.
pub fn change_owner(s: &mut Session, catalog: Oid, object: Oid, owner: Oid) -> SqlResult<()> {
    let (of, on) = (ObjectAddress::new(catalog, object), ObjectAddress::new(ROLES, owner));
    change(s, of, on, SharedType::Owner)?;
    // The new owner may have been in its list of privileges, where an owner is not counted.
    forget(s, of, true, Some(on), Some(SharedType::Acl))
}

/// Changes the tablespace of an object. The default one needs no row.
pub fn change_tablespace(s: &mut Session, catalog: Oid, object: Oid, to: Oid) -> SqlResult<()> {
    let of = ObjectAddress::new(catalog, object);
    if to.is_valid() && to != pg_tablespace::DEFAULTTABLESPACE_OID {
        return change(s, of, ObjectAddress::new(TABLESPACES, to), SharedType::Tablespace);
    }
    forget(s, of, true, None, None)
}

/// Notes the roles that enter and leave the list of privileges of an object. Its owner is not counted.
pub fn update_acl(
    s: &mut Session,
    of: ObjectAddress,
    owner: Oid,
    old: &[Oid],
    new: &[Oid],
) -> SqlResult<()> {
    update(s, of, Some(owner), SharedType::Acl, old, new)
}

/// The same for the list of privileges an object had at first.
pub fn update_initial_acl(
    s: &mut Session,
    of: ObjectAddress,
    old: &[Oid],
    new: &[Oid],
) -> SqlResult<()> {
    update(s, of, None, SharedType::InitialAcl, old, new)
}

fn update(
    s: &mut Session,
    of: ObjectAddress,
    owner: Option<Oid>,
    how: SharedType,
    old: &[Oid],
    new: &[Oid],
) -> SqlResult<()> {
    let counts = |role: &Oid| Some(*role) != owner && !is_pinned(ROLES, *role);
    for role in new.iter().filter(|r| !old.contains(r)).filter(|r| counts(r)) {
        add(s, of, ObjectAddress::new(ROLES, *role), how)?;
    }
    for role in old.iter().filter(|r| !new.contains(r)).filter(|r| counts(r)) {
        forget(s, of, false, Some(ObjectAddress::new(ROLES, *role)), Some(how))?;
    }
    Ok(())
}

/// Forgets the dependencies of an object, and those of its parts for a whole one, on those of the cluster.
pub fn delete_shared_records(s: &mut Session, of: ObjectAddress) -> SqlResult<()> {
    forget(s, of, of.sub == 0, None, None)
}

/// Copies the dependencies of the objects of a database to those of one made from it.
pub fn copy_template(s: &mut Session, template: Oid, database: Oid) -> SqlResult<()> {
    let catalog = s.catalog();
    for row in rows(s, &[(pg_shdepend::DBID, template.into())])? {
        let row = PgShdepend { dbid: database, ..row };
        catalog.insert(s, PgShdepend::CATALOG, row.row())?;
    }
    Ok(())
}

/// Forgets the dependencies of a database and of all it has.
pub fn drop_database_records(s: &mut Session, database: Oid) -> SqlResult<()> {
    let found = rows(s, &[(pg_shdepend::DBID, database.into())])?;
    remove(s, &found)?;
    forget(s, ObjectAddress::new(DATABASES, database), true, None, None)
}

fn line(text: &mut String, line: &str) {
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(line);
}

/// What depends on an object of the cluster, one in each line up to a hundred, or `None` when it can go.
pub fn shared_dependents(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Option<String>> {
    let on = ObjectAddress::new(catalog, object);
    if is_pinned(catalog, object) {
        let what = description(s, on, false)?.unwrap_or_default();
        let text = format!("cannot drop {what} because it is required by the database system");
        return Err(SqlError::new(states::DEPENDENT_OBJECTS_STILL_EXIST, text));
    }
    let (mut here, mut away) = (Vec::new(), Vec::<(Oid, usize)>::new());
    for row in shared_rows_on(s, catalog, object)? {
        if row.dbid == s.database || !row.dbid.is_valid() {
            here.push(row);
            continue;
        }
        match away.iter_mut().find(|(database, _)| *database == row.dbid) {
            Some((_, count)) => *count += 1,
            None => away.push((row.dbid, 1)),
        }
    }
    here.sort_by_key(|r| (r.objid, r.classid, r.objsubid as u32, r.deptype));
    let mut out = String::new();
    let mut reported = 0;
    for row in &here {
        let of = ObjectAddress { catalog: row.classid, object: row.objid, sub: row.objsubid };
        let what = description(s, of, false)?.filter(|_| reported < REPORTED);
        if let Some(what) = what {
            line(&mut out, &format!("{} {what}", relation_to(row.deptype)?));
        }
        reported += 1;
    }
    let others = reported.saturating_sub(REPORTED);
    let mut databases = 0;
    for (database, count) in &away {
        let what = description(s, ObjectAddress::new(DATABASES, *database), false)?;
        if let Some(what) = what.filter(|_| reported < REPORTED) {
            let noun = if *count == 1 { "object" } else { "objects" };
            line(&mut out, &format!("{count} {noun} in {what}"));
        }
        databases += usize::from(reported >= REPORTED);
        reported += 1;
    }
    if out.is_empty() {
        return Ok(None);
    }
    if others > 0 {
        let noun = if others == 1 { "object" } else { "objects" };
        line(&mut out, &format!("and {others} other {noun} (see server log for list)"));
    }
    if databases > 0 {
        let noun = if databases == 1 { "database" } else { "databases" };
        let text = format!("and objects in {databases} other {noun} (see server log for list)");
        line(&mut out, &text);
    }
    Ok(Some(out))
}

fn relation_to(letter: u8) -> SqlResult<&'static str> {
    const NAMES: [(SharedType, &str); 5] = [
        (SharedType::Owner, "owner of"),
        (SharedType::Acl, "privileges for"),
        (SharedType::InitialAcl, "initial privileges for"),
        (SharedType::Policy, "target of"),
        (SharedType::Tablespace, "tablespace for"),
    ];
    let found = NAMES.iter().find(|(kind, _)| kind.letter() == letter).map(|(_, name)| *name);
    found.ok_or_else(|| SqlError::internal(format!("unrecognized dependency type: {letter}")))
}
