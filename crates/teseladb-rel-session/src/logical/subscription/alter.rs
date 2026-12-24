//! `ALTER SUBSCRIPTION`.

use teseladb_rel_catalog::acl::{denied, owner_check};
use teseladb_rel_catalog::dependency::{DependencyType, delete_records_on, record};
use teseladb_rel_catalog::foreign::server_oid;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_subscription::{
    LOGICALREP_TWOPHASE_STATE_DISABLED, LOGICALREP_TWOPHASE_STATE_ENABLED,
    LOGICALREP_TWOPHASE_STATE_PENDING,
};
use teseladb_rel_core::ids::pg_subscription_rel::SUBREL_STATE_INIT;
use teseladb_rel_nodes::{AlterSubscriptionStmt, AlterSubscriptionType as Kind};
use teseladb_rel_txn::xact::block::prevent_in_transaction_block;

use super::create::{publications, target, warn_unmapped};
use super::options::{self, FAILOVER, Given, TWO_PHASE};
use super::publisher::{self, Origins, Publisher};
use super::*;
use crate::logical::workers::{self, Work};
use crate::logical::{node, not_now, origin, shown as shown_place};

const REFRESHES: &str = "ALTER SUBSCRIPTION with refresh";
const LATER: &str = "Try again after some time.";

/// What the command changes in the catalog and what it is left to do in the publisher.
struct Changed {
    sub: PgSubscription,
    failover: Option<bool>,
    two_phase: Option<bool>,
}

/// Tells that a time was given that means nothing, as the rows that were deleted are not kept.
pub(super) fn useless_retention(s: &mut Session) {
    let text = "max_retention_duration is ineffective when retain_dead_tuples is disabled";
    let e = SqlError::notice(text);
    s.notice(SqlError { code: states::INVALID_PARAMETER_VALUE, ..e });
}

pub(super) fn alter(
    s: &mut Session,
    stmt: &AlterSubscriptionStmt,
    text: &str,
    top: bool,
) -> SqlResult<()> {
    lock_subscriptions(s)?;
    let name = stmt.subname.as_deref().unwrap_or_default();
    let sub = by_name(s, name)?.ok_or_else(|| missing(name))?;
    let user = s.user;
    if !owner_check(s, PgSubscription::CATALOG, sub.oid, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectSubscription, name));
    }
    let known = match stmt.kind {
        Kind::AlterSubscriptionOptions => options::OF_SET,
        Kind::AlterSubscriptionEnabled => options::OF_ENABLE,
        Kind::AlterSubscriptionSetPublication
        | Kind::AlterSubscriptionAddPublication
        | Kind::AlterSubscriptionDropPublication => options::OF_PUBLICATION,
        Kind::AlterSubscriptionRefreshPublication => options::OF_REFRESH,
        Kind::AlterSubscriptionSkip => options::OF_SKIP,
        _ => &[],
    };
    let given = if known.is_empty() {
        Given::default()
    } else {
        options::parse(s, &stmt.options, known, text)?
    };
    // So that what is wrong with it is told before anything else, and only when it is needed.
    let connects = match stmt.kind {
        Kind::AlterSubscriptionRefreshPublication | Kind::AlterSubscriptionRefreshSequences => true,
        Kind::AlterSubscriptionSetPublication
        | Kind::AlterSubscriptionAddPublication
        | Kind::AlterSubscriptionDropPublication => given.refresh.unwrap_or(true),
        Kind::AlterSubscriptionOptions => {
            sub.subslotname.is_some()
                && (given.failover.is_some() || given.two_phase == Some(false))
        }
        _ => false,
    };
    let conninfo = if connects { Some(conninfo(s, &sub)?) } else { None };
    if !sub.subpasswordrequired && !is_superuser(s, user)? {
        return Err(superuser_only());
    }
    lock_one(s, sub.oid, lock::ACCESS_EXCLUSIVE)?;
    let id = sub.oid;
    let conninfo = conninfo.as_deref().unwrap_or_default();
    let copies = given.copy_data.unwrap_or(true);
    let changed = match stmt.kind {
        Kind::AlterSubscriptionOptions => Some(set(s, sub, given, top)?),
        Kind::AlterSubscriptionEnabled => {
            let subenabled = given.enabled.unwrap_or(false);
            if sub.subslotname.is_none() && subenabled {
                return Err(not_now("cannot enable subscription that does not have a slot name"));
            }
            Some(PgSubscription { subenabled, ..sub }.into())
        }
        Kind::AlterSubscriptionServer => {
            let server = stmt.servername.as_deref().unwrap_or_default();
            Some(to_server(s, sub, server)?.into())
        }
        Kind::AlterSubscriptionConnection => {
            leave_server(s, &sub)?;
            let to = stmt.conninfo.clone().unwrap_or_default();
            let needs = needs_password(s, &sub)?;
            publisher::check(&to, needs)?;
            Some(PgSubscription { subserver: Oid::INVALID, subconninfo: Some(to), ..sub }.into())
        }
        Kind::AlterSubscriptionSetPublication => {
            let names = publications(&stmt.publication)?;
            let sub = PgSubscription { subpublications: names.clone(), ..sub };
            if connects {
                may_refresh(s, &sub, copies, top, "SET")?;
                refresh(s, &sub, conninfo, copies, Some(&names))?;
            }
            Some(sub.into())
        }
        Kind::AlterSubscriptionAddPublication | Kind::AlterSubscriptionDropPublication => {
            let adds = stmt.kind == Kind::AlterSubscriptionAddPublication;
            let names = publications(&stmt.publication)?;
            let sub = merge(sub, &names, adds)?;
            if connects {
                may_refresh(s, &sub, copies, top, if adds { "ADD" } else { "DROP" })?;
                refresh(s, &sub, conninfo, copies, adds.then_some(&names))?;
            }
            Some(sub.into())
        }
        Kind::AlterSubscriptionRefreshPublication => {
            const WHAT: &str = "ALTER SUBSCRIPTION ... REFRESH PUBLICATION";
            if !sub.subenabled {
                return Err(not_now(format!("{WHAT} is not allowed for disabled subscriptions")));
            }
            if sub.subtwophasestate == LOGICALREP_TWOPHASE_STATE_ENABLED && copies {
                let text =
                    format!("{WHAT} with copy_data is not allowed when two_phase is enabled");
                return Err(SqlError::new(states::SYNTAX_ERROR, text).hint(format!(
                    "Use {WHAT} with copy_data = false, or use DROP/CREATE SUBSCRIPTION."
                )));
            }
            prevent_in_transaction_block(s, top, WHAT)?;
            refresh(s, &sub, conninfo, copies, None)?;
            None
        }
        Kind::AlterSubscriptionRefreshSequences => {
            if !sub.subenabled {
                let what = "ALTER SUBSCRIPTION ... REFRESH SEQUENCES";
                return Err(not_now(format!("{what} is not allowed for disabled subscriptions")));
            }
            refresh_sequences(s, &sub, conninfo)?;
            None
        }
        Kind::AlterSubscriptionSkip => {
            let at = given.lsn.unwrap_or(0);
            check_skip(s, id, at)?;
            Some(PgSubscription { subskiplsn: at.cast_signed(), ..sub }.into())
        }
    };
    if let Some(Changed { sub, failover, two_phase }) = changed {
        update(s, &sub)?;
        // Last, as what is done there is not undone.
        if failover.is_some() || two_phase.is_some() {
            let needs = needs_password(s, &sub)?;
            let mut publisher = Publisher::need(s, conninfo, needs, &sub.subname)?;
            let slot = sub.subslotname.as_deref().unwrap_or_default();
            publisher.alter_slot(s, slot, failover, two_phase)?;
        }
    }
    workers::wake_at_commit(s, Oid::INVALID);
    Ok(())
}

impl From<PgSubscription> for Changed {
    fn from(sub: PgSubscription) -> Changed {
        Changed { sub, failover: None, two_phase: None }
    }
}

/// `CheckAlterSubOption`: the options of the slot do not change while somebody has it.
fn check_slot_option(
    s: &mut Session,
    sub: &PgSubscription,
    option: &str,
    of_slot: bool,
    top: bool,
) -> SqlResult<()> {
    if sub.subenabled {
        let text = format!("cannot set option \"{option}\" for enabled subscription");
        return Err(not_now(text));
    }
    if !of_slot {
        return Ok(());
    }
    if sub.subslotname.is_none() {
        return Err(not_now(format!(
            "cannot set option \"{option}\" for a subscription that does not have a slot name"
        )));
    }
    prevent_in_transaction_block(s, top, &format!("ALTER SUBSCRIPTION ... SET ({option})"))
}

/// `ALTER SUBSCRIPTION … SET (…)`.
fn set(s: &mut Session, old: PgSubscription, given: Given, top: bool) -> SqlResult<Changed> {
    let mut to = old.clone();
    let names_slot = given.slot_name.is_some();
    if let Some(name) = given.slot_name {
        if old.subenabled && name.is_none() {
            return Err(not_now("cannot set slot_name = NONE for enabled subscription"));
        }
        to.subslotname = name;
    }
    to.subsynccommit = given.synchronous_commit.unwrap_or(to.subsynccommit);
    to.subbinary = given.binary.unwrap_or(to.subbinary);
    to.substream = given.streaming.unwrap_or(to.substream);
    to.subdisableonerr = given.disable_on_error.unwrap_or(to.subdisableonerr);
    if let Some(required) = given.password_required {
        let user = s.user;
        if !required && !is_superuser(s, user)? {
            return Err(superuser_only());
        }
        to.subpasswordrequired = required;
    }
    to.subrunasowner = given.run_as_owner.unwrap_or(to.subrunasowner);
    if let Some(on) = given.two_phase {
        check_slot_option(s, &old, TWO_PHASE, !on, top)?;
        if !on && names_slot {
            let text = "\"slot_name\" and \"two_phase\" cannot be altered at the same time";
            return Err(SqlError::new(states::SYNTAX_ERROR, text));
        }
        // Those of a subscription that is no longer enabled may take a while to go.
        if !workers::find(s, old.oid)?.is_empty() {
            let text =
                "cannot alter \"two_phase\" when logical replication worker is still running";
            return Err(not_now(text).hint(LATER));
        }
        let was_on = old.subtwophasestate == LOGICALREP_TWOPHASE_STATE_ENABLED;
        if !on && was_on && workers::has_prepared(s, old.oid)? {
            let text = "cannot disable \"two_phase\" when prepared transactions exist";
            return Err(not_now(text).hint("Resolve these transactions and try again."));
        }
        to.subtwophasestate = match (on, was_on) {
            (true, true) => old.subtwophasestate,
            (true, false) => LOGICALREP_TWOPHASE_STATE_PENDING,
            (false, _) => LOGICALREP_TWOPHASE_STATE_DISABLED,
        };
    }
    if let Some(on) = given.failover {
        check_slot_option(s, &old, FAILOVER, true, top)?;
        to.subfailover = on;
    }
    if given.retain_dead_tuples.is_some() {
        check_slot_option(s, &old, options::RETAIN_DEAD_TUPLES, false, top)?;
    }
    to.submaxretention = given.max_retention.unwrap_or(to.submaxretention);
    let of_retention = given.retain_dead_tuples.is_some() || given.max_retention.is_some();
    if of_retention && to.submaxretention > 0 {
        useless_retention(s);
    }
    to.suborigin = given.origin.or(to.suborigin);
    to.subwalrcvtimeout = given.wal_receiver_timeout.unwrap_or(to.subwalrcvtimeout);
    // The slot that changes is the one the subscription had.
    let two_phase = given.two_phase.filter(|on| !on);
    if (given.failover.is_some() || two_phase.is_some()) && to.subslotname != old.subslotname {
        let slot = old.subslotname.as_deref().unwrap_or_default();
        let text = conninfo(s, &old)?;
        let needs = needs_password(s, &old)?;
        update(s, &to)?;
        Publisher::need(s, &text, needs, &old.subname)?.alter_slot(
            s,
            slot,
            given.failover,
            two_phase,
        )?;
        return Ok(to.into());
    }
    Ok(Changed { sub: to, failover: given.failover, two_phase })
}

/// Forgets the server that a subscription has.
fn leave_server(s: &mut Session, sub: &PgSubscription) -> SqlResult<()> {
    if sub.subserver.is_valid() {
        let on = ObjectAddress::new(FOREIGN_SERVER_RELATION_ID, sub.subserver);
        delete_records_on(s, PgSubscription::CATALOG, sub.oid, DependencyType::Normal, on)?;
    }
    Ok(())
}

fn to_server(s: &mut Session, sub: PgSubscription, name: &str) -> SqlResult<PgSubscription> {
    leave_server(s, &sub)?;
    let id = server_oid(s, name, false)?;
    let to = server(s, id)?;
    may_use(s, sub.subowner, &to)?;
    warn_unmapped(s, sub.subowner, id)?;
    let text = connection_of(s, sub.subowner, &to)?;
    let needs = needs_password(s, &sub)?;
    publisher::check(&text, needs)?;
    let on = ObjectAddress::new(FOREIGN_SERVER_RELATION_ID, id);
    let of = ObjectAddress::new(PgSubscription::CATALOG, sub.oid);
    record(s, of, on, DependencyType::Normal)?;
    let subconninfo = if sub.subserver.is_valid() { sub.subconninfo } else { None };
    Ok(PgSubscription { subserver: id, subconninfo, ..sub })
}

/// The publications of a subscription with some more, or some less: `merge_publications`.
fn merge(sub: PgSubscription, names: &[String], adds: bool) -> SqlResult<PgSubscription> {
    let mut all = sub.subpublications.clone();
    for name in names {
        let found = all.iter().position(|other| other == name);
        let of = &sub.subname;
        match found {
            Some(_) if adds => {
                let text = format!("publication \"{name}\" is already in subscription \"{of}\"");
                return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
            }
            Some(at) => {
                all.remove(at);
            }
            None if adds => all.push(name.clone()),
            None => {
                let text = format!("publication \"{name}\" is not in subscription \"{of}\"");
                return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
            }
        }
    }
    if all.is_empty() {
        let text = "cannot drop all the publications from a subscription";
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
    }
    Ok(PgSubscription { subpublications: all, ..sub })
}

/// Fails if the tables cannot be looked for now. `verb` is what is done with the publications.
fn may_refresh(
    s: &mut Session,
    sub: &PgSubscription,
    copies: bool,
    top: bool,
    verb: &str,
) -> SqlResult<()> {
    let command = format!("ALTER SUBSCRIPTION ... {verb} PUBLICATION");
    if !sub.subenabled {
        let instead = if verb == "SET" { "" } else { " instead" };
        let text = format!("{REFRESHES} is not allowed for disabled subscriptions");
        return Err(
            not_now(text).hint(format!("Use {command} ... WITH (refresh = false){instead}."))
        );
    }
    if sub.subtwophasestate == LOGICALREP_TWOPHASE_STATE_ENABLED && copies {
        let text = format!("{REFRESHES} and copy_data is not allowed when two_phase is enabled");
        return Err(not_now(text).hint(format!(
            "Use {command} with refresh = false, or with copy_data = false, or use DROP/CREATE SUBSCRIPTION."
        )));
    }
    prevent_in_transaction_block(s, top, REFRESHES)
}

/// Adds the relations the publications have now and takes out those they do not: `AlterSubscription_refresh`.
fn refresh(
    s: &mut Session,
    sub: &PgSubscription,
    conninfo: &str,
    copies: bool,
    check: Option<&[String]>,
) -> SqlResult<()> {
    let needs = needs_password(s, sub)?;
    let mut publisher = Publisher::need(s, conninfo, needs, &sub.subname)?;
    if let Some(names) = check {
        publisher.check_publications(s, names)?;
    }
    let there = publisher.relations(s, &sub.subpublications)?;
    let (mut tables, mut sequences) = (Vec::new(), Vec::new());
    for row in relations(s, sub.oid, Wanted::Both, false)? {
        let is_sequence = get_rel_relkind(s, row.srrelid)? == RELKIND_SEQUENCE;
        if is_sequence { &mut sequences } else { &mut tables }.push(row.srrelid);
    }
    let origins = Origins {
        subscription: &sub.subname,
        publications: &sub.subpublications,
        origin: sub.suborigin.as_deref().unwrap_or_default(),
        copies,
    };
    publisher.check_origins(s, &origins, false, &tables)?;
    publisher.check_origins(s, &origins, true, &sequences)?;
    let mut here = Vec::with_capacity(there.len());
    for of in &there {
        let relation = target(s, of)?;
        here.push(relation);
        if !tables.contains(&relation) && !sequences.contains(&relation) {
            let state = if copies { SUBREL_STATE_INIT } else { SUBREL_STATE_READY };
            add_state(s, sub.oid, relation, state)?;
        }
    }
    tables.retain(|t| !here.contains(t));
    sequences.retain(|t| !here.contains(t));
    if !tables.is_empty() || !sequences.is_empty() {
        // A worker that starts again for one of them waits, and then it does not find it.
        let txn = s.txn();
        txn.lock_table(s, PgSubscriptionRel::CATALOG, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    }
    let mut slots = Vec::new();
    for relation in tables {
        let row = state_of(s, sub.oid, relation)?;
        remove_states(s, sub.oid, Some(relation))?;
        workers::stop(s, sub.oid, |work| work == Work::Table(relation))?;
        if row.as_ref().is_some_and(|r| r.srsubstate != SUBREL_STATE_READY) {
            origin::drop_named(s, &origin_name(sub.oid, relation), true)?;
        }
        if row.as_ref().is_some_and(has_slot) {
            slots.push(slot_name(s, sub.oid, relation)?);
        }
    }
    for relation in sequences {
        remove_states(s, sub.oid, Some(relation))?;
    }
    // Last, as what is done there is not undone.
    for slot in slots {
        publisher.drop_slot(s, &slot, true)?;
    }
    Ok(())
}

/// Has every sequence copied again: `AlterSubscription_refresh_seq`.
fn refresh_sequences(s: &mut Session, sub: &PgSubscription, conninfo: &str) -> SqlResult<()> {
    let needs = needs_password(s, sub)?;
    let mut publisher = Publisher::need(s, conninfo, needs, &sub.subname)?;
    publisher.needs_sequences()?;
    let origins = Origins {
        subscription: &sub.subname,
        publications: &sub.subpublications,
        origin: sub.suborigin.as_deref().unwrap_or_default(),
        copies: true,
    };
    publisher.check_origins(s, &origins, true, &[])?;
    drop(publisher);
    // One that has read a value would write it over what is asked for now.
    workers::stop(s, sub.oid, |work| work == Work::Sequences)?;
    for row in relations(s, sub.oid, Wanted::Sequences, false)? {
        set_state(s, sub.oid, row.srrelid, SUBREL_STATE_INIT, 0)?;
    }
    Ok(())
}

/// Fails if a transaction to skip has gone by.
fn check_skip(s: &mut Session, id: Oid, at: Lsn) -> SqlResult<()> {
    if at == 0 {
        return Ok(());
    }
    let of = origin::by_name(s, &origin_name(id, Oid::INVALID), false)?;
    let (done, _) = node::progress(s, of)?;
    if done == 0 || at >= done {
        return Ok(());
    }
    let text = format!(
        "skip WAL location (LSN {}) must be greater than origin LSN {}",
        shown_place(at),
        shown_place(done)
    );
    Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text))
}
