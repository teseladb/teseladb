//! Translated from the commands of commands/event_trigger.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{AclResult, denied, is_superuser, owner_check};
use teseladb_rel_catalog::dependency::{
    DependencyType, change_owner as change_owner_record, record, record_on_current_extension,
    record_owner,
};
use teseladb_rel_catalog::forms::{Form, PgDatabase, PgEventTrigger, PgProc};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_catalog::syscache::object_row;
use teseladb_rel_core::ids::{pg_database, pg_type};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterEventTrigStmt, CreateEventTrigStmt, Node, ObjectType};
use teseladb_rel_parse::analyze::func::lookup_function;

use super::{DISABLED, Event, tags};
use crate::trigger_ddl::FIRES_ON_ORIGIN;

fn syntax(message: String) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, message)
}

fn not_superuser(message: String, hint: &str) -> SqlError {
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, message).hint(hint)
}

fn missing(name: &str) -> SqlError {
    let message = format!("event trigger \"{name}\" does not exist");
    SqlError::new(states::UNDEFINED_OBJECT, message)
}

fn named(s: &mut Session, name: &str) -> SqlResult<Option<PgEventTrigger>> {
    let row = s.lookup(CacheId::Eventtriggername, &[name.into()])?;
    row.map(|row| PgEventTrigger::of(&row)).transpose()
}

/// The filter of the tags, or none.
fn filter(stmt: &CreateEventTrigStmt) -> SqlResult<Option<Vec<String>>> {
    let mut tags = None;
    for def in &stmt.whenclause {
        let Node::DefElem(def) = def else {
            return Err(SqlError::internal("a filter of an event trigger is malformed"));
        };
        let variable = def.defname.as_deref().unwrap_or_default();
        if variable != "tag" {
            return Err(syntax(format!("unrecognized filter variable \"{variable}\"")));
        }
        if tags.is_some() {
            return Err(syntax(format!("filter variable \"{variable}\" specified more than once")));
        }
        let list = if let Some(Node::List(list)) = &def.arg { &list[..] } else { &[] };
        tags = Some(list.iter().filter_map(Node::as_string).map(str::to_owned).collect());
    }
    Ok(tags)
}

fn check_tags(event: Event, given: &[String]) -> SqlResult<()> {
    if event == Event::Login {
        let message = "tag filtering is not supported for login event triggers";
        return Err(SqlError::unsupported(message));
    }
    for tag in given {
        let supported = if event == Event::Rewrite {
            tags::rewrites(tag)
        } else if tags::is_known(tag) {
            tags::fires(tag)
        } else {
            return Err(syntax(format!(
                "filter value \"{tag}\" not recognized for filter variable \"tag\""
            )));
        };
        if !supported {
            let message = format!("event triggers are not supported for {tag}");
            return Err(SqlError::unsupported(message));
        }
    }
    Ok(())
}

/// `CREATE EVENT TRIGGER`
pub fn create(s: &mut Session, stmt: &CreateEventTrigStmt) -> SqlResult<ObjectAddress> {
    let name = stmt.trigname.as_deref().unwrap_or_default();
    let owner = s.user;
    if !is_superuser(s, owner)? {
        let message = format!("permission denied to create event trigger \"{name}\"");
        return Err(not_superuser(message, "Must be superuser to create an event trigger."));
    }
    let event = stmt.eventname.as_deref().unwrap_or_default();
    let event = Event::named(event)
        .ok_or_else(|| syntax(format!("unrecognized event name \"{event}\"")))?;
    let tags = filter(stmt)?;
    if let Some(tags) = &tags {
        check_tags(event, tags)?;
    }
    if named(s, name)?.is_some() {
        let message = format!("event trigger \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, message));
    }
    let function = lookup_function(s, &stmt.funcname, Some(&[]), false)?;
    if s.function(function)?.result_type != pg_type::EVENT_TRIGGEROID {
        let function = name_list_to_string(&stmt.funcname);
        let message = format!("function {function} must return type event_trigger");
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
    }
    let catalog = PgEventTrigger::CATALOG;
    let oid = s.catalog().new_oid(s, catalog)?;
    let row = PgEventTrigger {
        oid,
        evtname: name.to_owned(),
        evtevent: event.name().to_owned(),
        evtowner: owner,
        evtfoid: function,
        evtenabled: FIRES_ON_ORIGIN,
        evttags: tags.map(|tags| tags.iter().map(|t| t.to_ascii_uppercase()).collect()),
    };
    s.catalog().insert(s, catalog, row.row())?;
    if event == Event::Login {
        set_login(s)?;
    }
    record_owner(s, catalog, oid, owner)?;
    let itself = ObjectAddress::new(catalog, oid);
    record(s, itself, ObjectAddress::new(PgProc::CATALOG, function), DependencyType::Normal)?;
    record_on_current_extension(s, itself, false)?;
    Ok(itself)
}

/// The row of the database of the session, as it is now: the caller has it locked, or decides with it to lock it.
pub(super) fn database(s: &mut Session) -> SqlResult<PgDatabase> {
    let database = s.database;
    let filter = [(pg_database::OID, database.into())];
    let row = s.catalog().scan(s, PgDatabase::CATALOG, &filter)?.into_iter().next();
    let lost = || SqlError::internal(format!("cache lookup failed for database {database}"));
    PgDatabase::of(&*row.ok_or_else(lost)?)
}

/// Says in the row of the database that it has triggers of the start of a session, for each start to look for them.
fn set_login(s: &mut Session) -> SqlResult<()> {
    let itself = ObjectAddress::new(PgDatabase::CATALOG, s.database);
    lock_object(s, itself, ACCESS_EXCLUSIVE)?;
    let row = database(s)?;
    if row.dathasloginevt {
        return Ok(());
    }
    let row = PgDatabase { dathasloginevt: true, ..row };
    s.catalog().update(s, PgDatabase::CATALOG, row.row())?;
    increment(s)
}

/// `ALTER EVENT TRIGGER … ENABLE` and `DISABLE`
pub fn alter(s: &mut Session, stmt: &AlterEventTrigStmt) -> SqlResult<ObjectAddress> {
    let name = stmt.trigname.as_deref().unwrap_or_default();
    let row = named(s, name)?.ok_or_else(|| missing(name))?;
    let user = s.user;
    if !owner_check(s, PgEventTrigger::CATALOG, row.oid, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectEventTrigger, name));
    }
    let row = PgEventTrigger { evtenabled: stmt.tgenabled, ..row };
    s.catalog().update(s, PgEventTrigger::CATALOG, row.row())?;
    if row.evtevent == Event::Login.name() && row.evtenabled != DISABLED {
        set_login(s)?;
    }
    Ok(ObjectAddress::new(PgEventTrigger::CATALOG, row.oid))
}

/// `ALTER EVENT TRIGGER … OWNER TO`
pub fn owner_by_name(s: &mut Session, name: &str, owner: Oid) -> SqlResult<ObjectAddress> {
    let row = named(s, name)?.ok_or_else(|| missing(name))?;
    let itself = ObjectAddress::new(PgEventTrigger::CATALOG, row.oid);
    set_owner(s, row, owner)?;
    Ok(itself)
}

/// Gives a trigger to another role, for `REASSIGN OWNED`.
pub fn change_owner(s: &mut Session, trigger: Oid, owner: Oid) -> SqlResult<()> {
    let row = object_row(s, PgEventTrigger::CATALOG, trigger)?.ok_or_else(|| {
        let message = format!("event trigger with OID {trigger} does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, message)
    })?;
    set_owner(s, PgEventTrigger::of(&row)?, owner)
}

fn set_owner(s: &mut Session, row: PgEventTrigger, owner: Oid) -> SqlResult<()> {
    if row.evtowner == owner {
        return Ok(());
    }
    let user = s.user;
    if !owner_check(s, PgEventTrigger::CATALOG, row.oid, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectEventTrigger, &row.evtname));
    }
    if !is_superuser(s, owner)? {
        let name = &row.evtname;
        let message = format!("permission denied to change owner of event trigger \"{name}\"");
        return Err(not_superuser(message, "The owner of an event trigger must be a superuser."));
    }
    let row = PgEventTrigger { evtowner: owner, ..row };
    s.catalog().update(s, PgEventTrigger::CATALOG, row.row())?;
    change_owner_record(s, PgEventTrigger::CATALOG, row.oid, owner)
}

/// The event trigger with a name. The invalid identifier if there is none and it may be missing.
pub fn trigger_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    match named(s, name)? {
        Some(row) => Ok(row.oid),
        None if missing_ok => Ok(Oid::INVALID),
        None => Err(missing(name)),
    }
}
