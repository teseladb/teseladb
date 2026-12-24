//! Translated from commands/tablespace.c of the reference (see NOTICE): the tablespaces, and which one a new relation goes to.

mod command;
mod functions;
#[cfg(test)]
mod tests;

pub(crate) use command::{
    alter_options, create_tablespace, drop_tablespace, move_all, rename_tablespace,
};
pub(crate) use functions::FUNCTIONS;

use teseladb_rel_catalog::acl::{AclResult, object_check, require};
use teseladb_rel_catalog::forms::{Form, PgDatabase, PgTablespace};
use teseladb_rel_catalog::lsyscache::get_tablespace_name;
use teseladb_rel_catalog::namespace::split_identifiers;
use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_TEMP;
use teseladb_rel_core::ids::pg_tablespace::SPCNAME;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_CREATE, ObjectType};

use crate::rows::{cached, forms};

/// Their catalog.
pub(crate) const TABLESPACES: Oid = PgTablespace::CATALOG;

/// Which of the tablespaces of the temporary relations is next: each relation goes to the one after that of the last.
#[derive(Default)]
struct NextTemporary(usize);

/// The tablespace with a name, or 0 if it may be missing.
pub fn tablespace_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let found = forms::<PgTablespace>(s, &[(SPCNAME, name.into())])?;
    match found.first() {
        Some(form) => Ok(form.oid),
        None if missing_ok => Ok(Oid::INVALID),
        None => {
            let text = format!("tablespace \"{name}\" does not exist");
            Err(SqlError::new(states::UNDEFINED_OBJECT, text))
        }
    }
}

/// The tablespace of the database of the session.
pub fn of_database(s: &mut Session) -> SqlResult<Oid> {
    let database = s.database;
    let what = format!("database {database}");
    let form: PgDatabase = cached(s, CacheId::Databaseoid, &[database.into()], &what)?;
    Ok(form.dattablespace)
}

/// The error of a partitioned relation in the tablespace of the database, whose partitions would not follow it.
pub(crate) fn not_for_partitioned() -> SqlError {
    SqlError::unsupported("cannot specify default tablespace for partitioned relations")
}

/// Where a relation goes when its command does not say it: 0 is the tablespace of the database.
pub fn default_tablespace(s: &mut Session, persistence: u8, partitioned: bool) -> SqlResult<Oid> {
    if persistence == RELPERSISTENCE_TEMP {
        return next_temporary(s);
    }
    let name = s.guc.get("default_tablespace").unwrap_or_default().to_owned();
    if name.is_empty() {
        return Ok(Oid::INVALID);
    }
    let found = tablespace_oid(s, &name, true)?;
    if !found.is_valid() || found != of_database(s)? {
        return Ok(found);
    }
    if partitioned { Err(not_for_partitioned()) } else { Ok(Oid::INVALID) }
}

/// Those of `temp_tablespaces` the user can use. The names that stand for nothing do not count.
fn temporary(s: &mut Session) -> SqlResult<Vec<Oid>> {
    let list = s.guc.get("temp_tablespaces").unwrap_or_default().to_owned();
    let own = of_database(s)?;
    let user = s.user;
    let mut out = Vec::new();
    for name in split_identifiers(&list, ',').unwrap_or_default() {
        let found = if name.is_empty() { own } else { tablespace_oid(s, &name, true)? };
        if found == own {
            out.push(Oid::INVALID);
        } else if found.is_valid()
            && object_check(s, PgTablespace::CATALOG, found, user, ACL_CREATE)? == AclResult::Ok
        {
            out.push(found);
        }
    }
    Ok(out)
}

fn next_temporary(s: &mut Session) -> SqlResult<Oid> {
    let all = temporary(s)?;
    if all.is_empty() {
        return Ok(Oid::INVALID);
    }
    let next = &mut s.slot::<NextTemporary>().0;
    *next = (*next + 1) % all.len();
    Ok(all[*next])
}

/// Fails if the user cannot make things in a tablespace. Everybody can in that of the database.
pub(crate) fn can_create(s: &mut Session, tablespace: Oid) -> SqlResult<()> {
    if !tablespace.is_valid() || tablespace == of_database(s)? {
        return Ok(());
    }
    let user = s.user;
    let result = object_check(s, PgTablespace::CATALOG, tablespace, user, ACL_CREATE)?;
    if result == AclResult::Ok {
        return Ok(());
    }
    let name = get_tablespace_name(s, tablespace)?.unwrap_or_default();
    require(result, ObjectType::ObjectTablespace, &name)
}
