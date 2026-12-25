//! Translated from catalog/pg_subscription.c and commands/subscriptioncmds.c of the reference (see NOTICE): the subscriptions
//! to the publications of other servers, and in what state is each table they bring.

mod alter;
mod create;
mod leave;
mod options;
pub(crate) mod publisher;

pub(crate) use create::counted;

use teseladb_rel_catalog::acl::{AclResult, is_superuser, object_check, require, role_name};
use teseladb_rel_catalog::foreign::{Server, server, wrapper};
use teseladb_rel_catalog::forms::{Form, PgSubscription, PgSubscriptionRel};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{get_database_name, get_rel_relkind};
use teseladb_rel_core::ids::pg_class::RELKIND_SEQUENCE;
use teseladb_rel_core::ids::pg_database::DATABASE_RELATION_ID;
use teseladb_rel_core::ids::pg_foreign_server::FOREIGN_SERVER_RELATION_ID;
use teseladb_rel_core::ids::pg_subscription_rel::{SUBREL_STATE_READY, SUBREL_STATE_SYNCDONE};
use teseladb_rel_core::ids::{pg_subscription as c, pg_subscription_rel as r};
use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_CREATE, ACL_USAGE, Node, ObjectType};

use super::{Lsn, not_now};
use crate::portal::with_snapshot;

/// Runs a command on subscriptions; `None` when it is another command.
pub(crate) fn command(
    s: &mut Session,
    node: &Node,
    text: &str,
    top: bool,
) -> SqlResult<Option<()>> {
    match node {
        Node::CreateSubscriptionStmt(stmt) => create::create(s, stmt, text, top)?,
        Node::AlterSubscriptionStmt(stmt) => alter::alter(s, stmt, text, top)?,
        Node::DropSubscriptionStmt(stmt) => leave::drop(s, stmt, top)?,
        Node::AlterOwnerStmt(stmt) if stmt.object_type == ObjectType::ObjectSubscription => {
            leave::change_owner(s, stmt)?;
        }
        _ => return Ok(None),
    }
    Ok(Some(()))
}

/// How the copy of a table goes.
pub(crate) use teseladb_rel_core::ids::pg_subscription_rel::{
    SUBREL_STATE_CATCHUP as CATCHUP, SUBREL_STATE_DATASYNC as DATASYNC,
    SUBREL_STATE_FINISHEDCOPY as FINISHEDCOPY, SUBREL_STATE_INIT as INIT,
    SUBREL_STATE_READY as READY, SUBREL_STATE_SYNCDONE as SYNCDONE,
    SUBREL_STATE_SYNCWAIT as SYNCWAIT,
};

/// A subscription of this database, if it is there: `GetSubscription`.
pub(crate) fn get(s: &mut Session, id: Oid) -> SqlResult<Option<PgSubscription>> {
    let row = s.lookup(CacheId::Subscriptionoid, &[id.into()])?;
    row.map(|row| PgSubscription::of(&row)).transpose()
}

/// The subscriptions of every database: `get_subscription_list`.
pub(crate) fn all(s: &mut Session) -> SqlResult<Vec<PgSubscription>> {
    let catalog = s.catalog();
    let rows = catalog.scan(s, c::SUBSCRIPTION_RELATION_ID, &[])?;
    rows.iter().map(|row| PgSubscription::of(row)).collect()
}

/// Changes a subscription that has to be there, unless `change` finds nothing to do.
fn change(
    s: &mut Session,
    id: Oid,
    change: impl FnOnce(&mut PgSubscription) -> bool,
) -> SqlResult<bool> {
    lock_subscriptions(s)?;
    lock_one(s, id, lock::ACCESS_SHARE)?;
    with_snapshot(s, |s| {
        let missing = || SqlError::internal(format!("cache lookup failed for subscription {id}"));
        let mut of = get(s, id)?.ok_or_else(missing)?;
        let changes = change(&mut of);
        if changes {
            update(s, &of)?;
        }
        Ok(changes)
    })
}

/// Leaves a subscription disabled: `DisableSubscription`.
pub(crate) fn disable(s: &mut Session, id: Oid) -> SqlResult<()> {
    change(s, id, |of| std::mem::replace(&mut of.subenabled, false)).map(drop)
}

/// Notes whether a subscription takes prepared transactions: `UpdateTwoPhaseState`.
pub(crate) fn set_two_phase(s: &mut Session, id: Oid, state: u8) -> SqlResult<()> {
    change(s, id, |of| std::mem::replace(&mut of.subtwophasestate, state) != state).map(drop)
}

/// Forgets the transaction that a subscription skips, if it is still this one.
pub(crate) fn clear_skip(s: &mut Session, id: Oid, skip: i64) -> SqlResult<bool> {
    change(s, id, |of| {
        let is_it = of.subskiplsn == skip;
        if is_it {
            of.subskiplsn = 0;
        }
        is_it
    })
}

/// The state of a table of a subscription and its place, 0 if it is not of it.
pub(crate) fn place_of(s: &mut Session, id: Oid, relation: Oid) -> SqlResult<(u8, Lsn)> {
    let of = state_of(s, id, relation)?;
    Ok(of.map_or((0, 0), |of| (of.srsubstate, of.srsublsn.unwrap_or(0).cast_unsigned())))
}

/// Whether a subscription has tables and all of them are ready: `AllTablesyncsReady`.
pub(crate) fn are_ready(s: &mut Session, id: Oid) -> SqlResult<bool> {
    let all = relations(s, id, Wanted::Tables, false)?;
    Ok(!all.is_empty() && all.iter().all(|of| of.srsubstate == READY))
}

/// Some names one after another, to be written in a statement: `GetPublicationsStr`.
pub(crate) fn literals(names: &[String]) -> String {
    names.iter().map(|n| quote_literal(n)).collect::<Vec<_>>().join(", ")
}

/// The same, to be read.
fn shown(names: &[String]) -> String {
    names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ")
}

fn by_name(s: &mut Session, name: &str) -> SqlResult<Option<PgSubscription>> {
    let keys = [s.database.into(), name.into()];
    let row = s.lookup(CacheId::Subscriptionname, &keys)?;
    row.map(|row| PgSubscription::of(&row)).transpose()
}

fn missing(name: &str) -> SqlError {
    let text = format!("subscription \"{name}\" does not exist");
    SqlError::new(states::UNDEFINED_OBJECT, text)
}

/// Writes a subscription that changed.
pub(crate) fn update(s: &mut Session, to: &PgSubscription) -> SqlResult<()> {
    let catalog = s.catalog();
    with_snapshot(s, |s| catalog.update(s, PgSubscription::CATALOG, to.row()))
}

/// Whether what a subscription connects with has to be proved with a password.
pub(crate) fn needs_password(s: &mut Session, of: &PgSubscription) -> SqlResult<bool> {
    Ok(of.subpasswordrequired && !is_superuser(s, of.subowner)?)
}

/// The text of the connection that a server gives to a role: `ForeignServerConnectionString`.
fn connection_of(s: &mut Session, user: Oid, server: &Server) -> SqlResult<String> {
    let function = connects(s, server)?;
    let given = [Some(user.into()), Some(server.oid.into()), None];
    let text = s.call(function, Oid::INVALID, &given)?;
    let text =
        text.ok_or_else(|| SqlError::internal(format!("function {function} returned NULL")))?;
    Ok(text.as_str()?.to_owned())
}

/// The function of the wrapper of a server that gives the text of a connection.
fn connects(s: &mut Session, server: &Server) -> SqlResult<Oid> {
    let wrapper = wrapper(s, server.wrapper)?;
    if wrapper.connection.is_valid() {
        return Ok(wrapper.connection);
    }
    let text = format!(
        "foreign-data wrapper \"{}\" does not support subscription connections",
        wrapper.name
    );
    Err(SqlError::unsupported(text)
        .detail("Foreign-data wrapper must be defined with CONNECTION specified."))
}

/// Fails unless the owner of a subscription can use its server.
fn may_use(s: &mut Session, owner: Oid, of: &Server) -> SqlResult<()> {
    let result = object_check(s, FOREIGN_SERVER_RELATION_ID, of.oid, owner, ACL_USAGE)?;
    if result == AclResult::Ok {
        return Ok(());
    }
    let text = format!(
        "subscription owner \"{}\" does not have permission on foreign server \"{}\"",
        role_name(s, owner)?,
        of.name
    );
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text))
}

/// The text of the connection of a subscription: `SubscriptionConninfo`.
pub(crate) fn conninfo(s: &mut Session, of: &PgSubscription) -> SqlResult<String> {
    if !of.subserver.is_valid() {
        let missing = || SqlError::internal("no connection string provided for subscription");
        return of.subconninfo.clone().ok_or_else(missing);
    }
    let server = server(s, of.subserver)?;
    may_use(s, of.subowner, &server)?;
    connection_of(s, of.subowner, &server)
}

/// Fails unless the user can create in the database.
fn may_create(s: &mut Session) -> SqlResult<()> {
    let (user, database) = (s.user, s.database);
    let result = object_check(s, DATABASE_RELATION_ID, database, user, ACL_CREATE)?;
    let name = get_database_name(s, database)?.unwrap_or_default();
    require(result, ObjectType::ObjectDatabase, &name)
}

/// The error for who may not let a subscription connect without a password.
fn superuser_only() -> SqlError {
    let text = "password_required=false is superuser-only";
    SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).hint(
        "Subscriptions with the password_required option set to false may only be created or modified by the superuser.",
    )
}

/// Waits for whoever changes the subscriptions, or this one of them, and has the others wait.
fn lock_subscriptions(s: &mut Session) -> SqlResult<()> {
    let txn = s.txn();
    txn.lock_table(s, PgSubscription::CATALOG, lock::ROW_EXCLUSIVE, WaitPolicy::Block).map(|_| ())
}

/// Locks a subscription, which has a number no table has.
pub(crate) fn lock_one(s: &mut Session, id: Oid, mode: i32) -> SqlResult<()> {
    let txn = s.txn();
    txn.lock_table(s, id, mode, WaitPolicy::Block).map(|_| ())
}

/// The name of the origin of a subscription, or of the one that copies one of its tables:
/// `ReplicationOriginNameForLogicalRep`.
pub(crate) fn origin_name(id: Oid, relation: Oid) -> String {
    if relation.is_valid() { format!("pg_{id}_{relation}") } else { format!("pg_{id}") }
}

/// The name of the slot with which a table is copied: `ReplicationSlotNameForTablesync`.
pub(crate) fn slot_name(s: &mut Session, id: Oid, relation: Oid) -> SqlResult<String> {
    let system = super::node::system_identifier(s)?;
    Ok(format!("pg_{id}_sync_{relation}_{system}"))
}

/// The state of a table of a subscription: `GetSubscriptionRelState`.
pub(crate) fn state_of(
    s: &mut Session,
    id: Oid,
    relation: Oid,
) -> SqlResult<Option<PgSubscriptionRel>> {
    let keys = [relation.into(), id.into()];
    let row = s.lookup(CacheId::Subscriptionrelmap, &keys)?;
    row.map(|row| PgSubscriptionRel::of(&row)).transpose()
}

fn at_place(at: Lsn) -> Option<i64> {
    (at != 0).then_some(at.cast_signed())
}

/// Adds a table to a subscription: `AddSubscriptionRelState`.
fn add_state(s: &mut Session, id: Oid, relation: Oid, state: u8) -> SqlResult<()> {
    let txn = s.txn();
    txn.lock_table(s, PgSubscriptionRel::CATALOG, lock::ROW_EXCLUSIVE, WaitPolicy::Block)?;
    if state_of(s, id, relation)?.is_some() {
        let text = format!("subscription relation {relation} in subscription {id} already exists");
        return Err(SqlError::internal(text));
    }
    let row =
        PgSubscriptionRel { srsubid: id, srrelid: relation, srsubstate: state, srsublsn: None };
    let catalog = s.catalog();
    catalog.insert(s, PgSubscriptionRel::CATALOG, row.row())
}

/// Changes the state of a table: `UpdateSubscriptionRelState`.
pub(crate) fn set_state(
    s: &mut Session,
    id: Oid,
    relation: Oid,
    state: u8,
    at: Lsn,
) -> SqlResult<()> {
    let txn = s.txn();
    lock_one(s, id, lock::ACCESS_SHARE)?;
    txn.lock_table(s, PgSubscriptionRel::CATALOG, lock::ROW_EXCLUSIVE, WaitPolicy::Block)?;
    let Some(row) = state_of(s, id, relation)? else {
        let text = format!("subscription relation {relation} in subscription {id} does not exist");
        return Err(SqlError::internal(text));
    };
    let row = PgSubscriptionRel { srsubstate: state, srsublsn: at_place(at), ..row };
    let catalog = s.catalog();
    with_snapshot(s, |s| catalog.update(s, PgSubscriptionRel::CATALOG, row.row()))
}

/// Which relations of a subscription are wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    Tables,
    Sequences,
    Both,
}

/// The relations of a subscription, or only those that are not ready: `GetSubscriptionRelations`.
pub(crate) fn relations(
    s: &mut Session,
    id: Oid,
    wanted: Wanted,
    not_ready: bool,
) -> SqlResult<Vec<PgSubscriptionRel>> {
    let catalog = s.catalog();
    let mut out = Vec::new();
    for row in catalog.scan(s, PgSubscriptionRel::CATALOG, &[(r::SRSUBID, id.into())])? {
        let row = PgSubscriptionRel::of(&row)?;
        if not_ready && row.srsubstate == SUBREL_STATE_READY {
            continue;
        }
        let is_sequence = get_rel_relkind(s, row.srrelid)? == RELKIND_SEQUENCE;
        let skipped = if is_sequence { Wanted::Tables } else { Wanted::Sequences };
        if wanted != skipped {
            out.push(row);
        }
    }
    Ok(out)
}

/// Whether the slot that copied a table may still be there.
fn has_slot(row: &PgSubscriptionRel) -> bool {
    row.srsubstate != SUBREL_STATE_READY && row.srsubstate != SUBREL_STATE_SYNCDONE
}

/// Takes a table out of a subscription, or all of them: `RemoveSubscriptionRel`.
fn remove_states(s: &mut Session, id: Oid, relation: Option<Oid>) -> SqlResult<()> {
    let catalog = s.catalog();
    let mut filter = vec![(r::SRSUBID, id.into())];
    filter.extend(relation.map(|relation| (r::SRRELID, relation.into())));
    for row in catalog.scan(s, PgSubscriptionRel::CATALOG, &filter)? {
        catalog.delete(s, PgSubscriptionRel::CATALOG, &row)?;
    }
    Ok(())
}
