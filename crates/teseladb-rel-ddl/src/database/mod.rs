//! Translated from commands/dbcommands.c of the reference (see NOTICE): the databases (FR-013).

mod create;
#[cfg(test)]
mod tests;

pub(crate) use create::create_database;

use teseladb_rel_catalog::acl::{
    Acl, AclResult, check_can_set_role, denied, has_createdb_privilege, has_privs_of_role,
    is_superuser, object_check, owner_check, require,
};
use teseladb_rel_catalog::bootstrap::{CONNLIMIT_INVALID, GLOBAL_TABLESPACE};
use teseladb_rel_catalog::dependency::{change_owner, drop_database_records, lock_and_check};
use teseladb_rel_catalog::forms::{
    Form, PgClass, PgDatabase, PgDbRoleSetting, PgShseclabel, PgSubscription,
};
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_INDEX, RELKIND_PARTITIONED_TABLE};
use teseladb_rel_core::ids::{
    pg_authid, pg_class, pg_collation, pg_database, pg_db_role_setting, pg_shseclabel,
    pg_subscription,
};
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::{
    ACL_CREATE, AlterDatabaseRefreshCollStmt, AlterDatabaseSetStmt, AlterDatabaseStmt, DefElem,
    DropdbStmt, ObjectType,
};
use teseladb_rel_types::collation::actual_version;

use crate::comment::set_shared_comment;
use crate::links::Links;
use crate::rows::{erase, forms, save};
use crate::tablespace::tablespace_oid;
use crate::{define, role};

/// The functions of SQL of the databases.
pub(crate) const FUNCTIONS: &[(&str, PgFn)] =
    &[("pg_database_collation_actual_version", collation_version)];

const DATABASES: Oid = PgDatabase::CATALOG;
const KIND: ObjectType = ObjectType::ObjectDatabase;
/// A database with no limit of connections.
const UNLIMITED: i32 = -1;
/// How many times it is looked whether the others left a database, and the microseconds from one to the next.
const TRIES: usize = 50;
const PAUSE: u64 = 100_000;

fn missing(name: &str) -> SqlError {
    SqlError::new(states::UNDEFINED_DATABASE, format!("database \"{name}\" does not exist"))
}

fn exists(name: &str) -> SqlError {
    SqlError::new(states::DUPLICATE_DATABASE, format!("database \"{name}\" already exists"))
}

fn in_use(text: String) -> SqlError {
    SqlError::new(states::OBJECT_IN_USE, text)
}

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

fn no_global() -> SqlError {
    invalid("pg_global cannot be used as default tablespace".to_owned())
}

fn no_name() -> SqlError {
    SqlError::internal("a command of a database has no name")
}

/// Fails for a name that a script cannot have in a line.
fn check_name(name: &str) -> SqlResult<()> {
    if !name.contains(['\n', '\r']) {
        return Ok(());
    }
    Err(invalid(format!(
        "database name \"{name}\" contains a newline or carriage return character"
    )))
}

/// The database with a name.
fn named(s: &mut Session, name: &str) -> SqlResult<Option<PgDatabase>> {
    Ok(forms::<PgDatabase>(s, &[(pg_database::DATNAME, name.into())])?.into_iter().next())
}

/// The database with a name, locked: `get_db_info`. It is looked for again if it was renamed meanwhile.
fn locked(s: &mut Session, name: &str, mode: i32) -> SqlResult<Option<PgDatabase>> {
    while let Some(found) = named(s, name)? {
        lock_object(s, ObjectAddress::new(DATABASES, found.oid), mode)?;
        let now = named(s, name)?;
        if now.as_ref().is_some_and(|now| now.oid == found.oid) {
            return Ok(now);
        }
    }
    Ok(None)
}

fn check_owner(s: &mut Session, form: &PgDatabase) -> SqlResult<()> {
    let user = s.user;
    if owner_check(s, DATABASES, form.oid, user)? {
        return Ok(());
    }
    Err(denied(AclResult::NotOwner, KIND, &form.datname))
}

/// Whether the user can make databases.
fn can_create(s: &mut Session) -> SqlResult<bool> {
    let user = s.user;
    has_createdb_privilege(s, user)
}

/// Fails if others use a database after waiting for them: `CountOtherDBBackends`, with the error of whoever asks. The
/// lock on the database keeps new ones out.
fn check_alone(s: &mut Session, database: Oid, text: String) -> SqlResult<()> {
    let users = s.slot::<Links>().database_use;
    let mut found = users(s, database)?;
    for _ in 1..TRIES {
        if found.sessions.is_empty() && found.prepared == 0 {
            return Ok(());
        }
        s.check()?;
        s.env().sleep(PAUSE)?;
        found = users(s, database)?;
    }
    let detail = match (found.sessions.len(), found.prepared) {
        (0, 0) => return Ok(()),
        (0, 1) => "There is 1 prepared transaction using the database.".to_owned(),
        (0, n) => format!("There are {n} prepared transactions using the database."),
        (1, 0) => "There is 1 other session using the database.".to_owned(),
        (n, 0) => format!("There are {n} other sessions using the database."),
        (n, p) => format!(
            "There are {n} other session(s) and {p} prepared transaction(s) using the database."
        ),
    };
    Err(in_use(text).detail(detail))
}

/// Ends the other sessions of a database, if the user can end all of them: `TerminateOtherDBBackends`.
fn stop_others(s: &mut Session, form: &PgDatabase) -> SqlResult<()> {
    let users = s.slot::<Links>().database_use;
    let found = users(s, form.oid)?;
    if found.prepared > 0 {
        let text = format!("database \"{}\" is being used by prepared transactions", form.datname);
        let detail = match found.prepared {
            1 => "There is 1 prepared transaction using the database.".to_owned(),
            n => format!("There are {n} prepared transactions using the database."),
        };
        return Err(in_use(text).detail(detail));
    }
    let user = s.user;
    let refused = |detail: &str| {
        let text = "permission denied to terminate process";
        Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).detail(detail))
    };
    let signalers = Oid(pg_authid::ROLE_PG_SIGNAL_BACKEND as u32);
    for (_, role) in &found.sessions {
        if is_superuser(s, *role)? && !is_superuser(s, user)? {
            return refused(
                "Only roles with the SUPERUSER attribute may terminate processes of roles with the SUPERUSER attribute.",
            );
        }
        if !has_privs_of_role(s, user, *role)? && !has_privs_of_role(s, user, signalers)? {
            return refused(
                "Only roles with privileges of the role whose process is being terminated or with privileges of the \"pg_signal_backend\" role may terminate this process.",
            );
        }
    }
    let stop = s.slot::<Links>().stop_session;
    for (backend, _) in found.sessions {
        stop(s, backend)?;
    }
    Ok(())
}

/// `DROP DATABASE`.
pub(crate) fn drop_database(s: &mut Session, stmt: &DropdbStmt, text: &str) -> SqlResult<()> {
    let mut force = false;
    for option in define::options(&stmt.options)? {
        if define::name(option) != "force" {
            let name = define::name(option);
            let said = format!("unrecognized DROP DATABASE option \"{name}\"");
            return Err(SqlError::new(states::SYNTAX_ERROR, said).at(text, option.location));
        }
        force = true;
    }
    let name = stmt.dbname.as_deref().ok_or_else(no_name)?;
    let Some(form) = locked(s, name, ACCESS_EXCLUSIVE)? else {
        if stmt.missing_ok {
            let said = format!("database \"{name}\" does not exist, skipping");
            s.notice(SqlError::notice(said));
            return Ok(());
        }
        return Err(missing(name));
    };
    check_owner(s, &form)?;
    if form.datistemplate {
        let said = "cannot drop a template database";
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, said));
    }
    if form.oid == s.database {
        return Err(in_use("cannot drop the currently open database".to_owned()));
    }
    let users = s.slot::<Links>().database_use;
    let active = match users(s, form.oid)?.slots {
        0 => None,
        1 => Some("There is 1 active slot.".to_owned()),
        n => Some(format!("There are {n} active slots.")),
    };
    if let Some(detail) = active {
        let said = format!("database \"{name}\" is used by an active logical replication slot");
        return Err(in_use(said).detail(detail));
    }
    let of_it = [(pg_subscription::SUBDBID, Datum::from(form.oid))];
    let detail = match forms::<PgSubscription>(s, &of_it)?.len() {
        0 => None,
        1 => Some("There is 1 subscription.".to_owned()),
        n => Some(format!("There are {n} subscriptions.")),
    };
    if let Some(detail) = detail {
        let said = format!("database \"{name}\" is being used by logical replication subscription");
        return Err(in_use(said).detail(detail));
    }
    if force {
        stop_others(s, &form)?;
    }
    check_alone(s, form.oid, format!("database \"{name}\" is being accessed by other users"))?;
    let address = ObjectAddress::new(DATABASES, form.oid);
    set_shared_comment(s, address, None)?;
    let labels =
        [(pg_shseclabel::OBJOID, form.oid.into()), (pg_shseclabel::CLASSOID, DATABASES.into())];
    erase(s, PgShseclabel::CATALOG, &labels)?;
    let settings = [(pg_db_role_setting::SETDATABASE, form.oid.into())];
    erase(s, PgDbRoleSetting::CATALOG, &settings)?;
    drop_database_records(s, form.oid)?;
    erase(s, DATABASES, &[(pg_database::OID, form.oid.into())])?;
    let forget = s.slot::<Links>().forget_database;
    forget(s, form.oid)
}

/// `ALTER DATABASE … RENAME TO`.
pub(crate) fn rename_database(s: &mut Session, old: &str, new: &str) -> SqlResult<ObjectAddress> {
    check_name(new)?;
    let form = locked(s, old, ACCESS_EXCLUSIVE)?.ok_or_else(|| missing(old))?;
    check_owner(s, &form)?;
    if !can_create(s)? {
        let text = "permission denied to rename database";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    if named(s, new)?.is_some() {
        return Err(exists(new));
    }
    if form.oid == s.database {
        return Err(SqlError::unsupported("current database cannot be renamed"));
    }
    check_alone(s, form.oid, format!("database \"{old}\" is being accessed by other users"))?;
    let address = ObjectAddress::new(DATABASES, form.oid);
    save(s, &PgDatabase { datname: new.to_owned(), ..form })?;
    Ok(address)
}

/// Whether a database has relations that say to be in a tablespace. A database is in another one from the one of the
/// session, so its own `pg_class` is read.
pub(crate) fn has_relations_in(s: &mut Session, database: Oid, space: Oid) -> SqlResult<bool> {
    let own = std::mem::replace(&mut s.database, database);
    let found = forms::<PgClass>(s, &[(pg_class::RELTABLESPACE, space.into())]);
    s.database = own;
    let has_files = |c: &PgClass| {
        c.relkind != RELKIND_PARTITIONED_TABLE && c.relkind != RELKIND_PARTITIONED_INDEX
    };
    Ok(found?.iter().any(has_files))
}

/// `ALTER DATABASE … SET TABLESPACE`: `movedb`. The keys of a database are the same wherever it is, so only its row says
/// it.
fn move_database(s: &mut Session, name: &str, space: &str) -> SqlResult<()> {
    let form = locked(s, name, ACCESS_EXCLUSIVE)?.ok_or_else(|| missing(name))?;
    check_owner(s, &form)?;
    if form.oid == s.database {
        let text = "cannot change the tablespace of the currently open database";
        return Err(in_use(text.to_owned()));
    }
    let to = tablespace_oid(s, space, false)?;
    let user = s.user;
    let result = object_check(s, crate::tablespace::TABLESPACES, to, user, ACL_CREATE)?;
    require(result, ObjectType::ObjectTablespace, space)?;
    if to == GLOBAL_TABLESPACE {
        return Err(no_global());
    }
    if to == form.dattablespace {
        return Ok(());
    }
    check_alone(s, form.oid, format!("database \"{name}\" is being accessed by other users"))?;
    if has_relations_in(s, form.oid, to)? {
        let text =
            format!("some relations of database \"{name}\" are already in tablespace \"{space}\"");
        let hint = "You must move them back to the database's default tablespace before using this command.";
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text).hint(hint));
    }
    save(s, &PgDatabase { dattablespace: to, ..form })
}

/// The value of an option that says yes or no.
fn flag(s: &mut Session, option: Option<&DefElem>, default: bool) -> SqlResult<bool> {
    match option.filter(|o| o.arg.is_some()) {
        Some(option) => define::boolean(s, option),
        None => Ok(default),
    }
}

/// The value of `CONNECTION LIMIT`.
fn limit(option: Option<&DefElem>) -> SqlResult<i32> {
    let Some(option) = option.filter(|o| o.arg.is_some()) else { return Ok(UNLIMITED) };
    let limit = define::int32(option)?;
    if limit < UNLIMITED {
        return Err(invalid(format!("invalid connection limit: {limit}")));
    }
    Ok(limit)
}

fn not_recognized(option: &DefElem, text: &str) -> SqlError {
    let said = format!("option \"{}\" not recognized", define::name(option));
    SqlError::new(states::SYNTAX_ERROR, said).at(text, option.location)
}

/// `ALTER DATABASE … WITH` and `SET TABLESPACE`.
pub(crate) fn alter_database(
    s: &mut Session,
    stmt: &AlterDatabaseStmt,
    text: &str,
    top: bool,
) -> SqlResult<()> {
    let (mut template, mut connections, mut most, mut space) = (None, None, None, None);
    let options = define::options(&stmt.options)?;
    for option in &options {
        let place = match define::name(option) {
            "is_template" => &mut template,
            "allow_connections" => &mut connections,
            "connection_limit" => &mut most,
            "tablespace" => &mut space,
            _ => return Err(not_recognized(option, text)),
        };
        define::once(place, option, text)?;
    }
    let name = stmt.dbname.as_deref().ok_or_else(no_name)?;
    if let Some(space) = space {
        if options.len() != 1 {
            let said = "option \"tablespace\" cannot be specified with other options";
            return Err(SqlError::unsupported(said).at(text, space.location));
        }
        let prevent = s.slot::<OutsideBlocks>().0;
        prevent(s, top, "ALTER DATABASE SET TABLESPACE")?;
        let space = define::string(s, space)?;
        return move_database(s, name, &space);
    }
    let is_template = flag(s, template, false)?;
    let connects = flag(s, connections, true)?;
    let most_now = limit(most)?;
    let form = named(s, name)?.ok_or_else(|| missing(name))?;
    if form.datconnlimit == CONNLIMIT_INVALID {
        let said = format!("cannot alter invalid database \"{name}\"");
        let hint = "Use DROP DATABASE to drop invalid databases.";
        let said = SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, said).hint(hint);
        return Err(SqlError { severity: teseladb_rel_core::Severity::Fatal, ..said });
    }
    check_owner(s, &form)?;
    if !connects && form.oid == s.database {
        return Err(invalid("cannot disallow connections for current database".to_owned()));
    }
    let datistemplate = template.map_or(form.datistemplate, |_| is_template);
    let datallowconn = connections.map_or(form.datallowconn, |_| connects);
    let datconnlimit = most.map_or(form.datconnlimit, |_| most_now);
    save(s, &PgDatabase { datistemplate, datallowconn, datconnlimit, ..form })
}

/// The name that the version of the order of a database is of.
fn version_now(form: &PgDatabase) -> SqlResult<Option<&'static str>> {
    if form.datlocprovider != pg_collation::COLLPROVIDER_LIBC && form.datlocale.is_none() {
        return Err(SqlError::internal("unexpected null in pg_database"));
    }
    Ok(actual_version(form.datlocprovider))
}

/// `ALTER DATABASE … REFRESH COLLATION VERSION`.
pub(crate) fn refresh_collation(
    s: &mut Session,
    stmt: &AlterDatabaseRefreshCollStmt,
) -> SqlResult<()> {
    let name = stmt.dbname.as_deref().ok_or_else(no_name)?;
    let form = named(s, name)?.ok_or_else(|| missing(name))?;
    check_owner(s, &form)?;
    let text = match (form.datcollversion.as_deref(), version_now(&form)?) {
        (Some(old), Some(new)) if old != new => {
            let text = format!("changing version from {old} to {new}");
            s.notice(SqlError::notice(text));
            return save(s, &PgDatabase { datcollversion: Some(new.to_owned()), ..form });
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(SqlError::internal("invalid collation version change"));
        }
        _ => "version has not changed",
    };
    s.notice(SqlError::notice(text));
    Ok(())
}

/// `ALTER DATABASE … SET` and `RESET`.
pub(crate) fn alter_database_set(s: &mut Session, stmt: &AlterDatabaseSetStmt) -> SqlResult<()> {
    let name = stmt.dbname.as_deref().ok_or_else(no_name)?;
    let form = named(s, name)?.ok_or_else(|| missing(name))?;
    lock_and_check(s, DATABASES, form.oid)?;
    check_owner(s, &form)?;
    let set = stmt.setstmt.as_deref();
    let set = set.ok_or_else(|| SqlError::internal("a command sets nothing"))?;
    role::alter_setting(s, form.oid, Oid::INVALID, set)
}

/// `ALTER DATABASE … OWNER TO`, also from `REASSIGN OWNED`.
pub(crate) fn change_database_owner(
    s: &mut Session,
    name: &str,
    owner: Oid,
) -> SqlResult<ObjectAddress> {
    let form = named(s, name)?.ok_or_else(|| missing(name))?;
    let address = ObjectAddress::new(DATABASES, form.oid);
    if form.datdba == owner {
        return Ok(address);
    }
    check_owner(s, &form)?;
    let user = s.user;
    check_can_set_role(s, user, owner)?;
    if !can_create(s)? {
        let text = "permission denied to change owner of database";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    let datacl = match &form.datacl {
        Some(list) => Some(Acl::from_datum(list)?.with_owner(form.datdba, owner).to_datum()?),
        None => None,
    };
    save(s, &PgDatabase { datdba: owner, datacl, ..form })?;
    change_owner(s, DATABASES, address.object, owner)?;
    Ok(address)
}

fn collation_version(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let oid = call.arg_oid(0)?;
    let found = forms::<PgDatabase>(s, &[(pg_database::OID, oid.into())])?;
    let form = found.first().ok_or_else(|| {
        let text = format!("database with OID {oid} does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })?;
    Ok(version_now(form)?.map(Datum::from))
}
