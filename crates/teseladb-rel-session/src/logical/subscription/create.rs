//! `CREATE SUBSCRIPTION`.

use teseladb_rel_catalog::acl::{has_privs_of_role, is_superuser, require};
use teseladb_rel_catalog::dependency::{DependencyType, record, record_owner};
use teseladb_rel_catalog::foreign::mapping;
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_authid::ROLE_PG_CREATE_SUBSCRIPTION;
use teseladb_rel_core::ids::pg_foreign_server::FOREIGN_SERVER_RELATION_ID;
use teseladb_rel_core::ids::pg_subscription::{
    LOGICALREP_STREAM_PARALLEL, LOGICALREP_TWOPHASE_STATE_DISABLED,
    LOGICALREP_TWOPHASE_STATE_ENABLED, LOGICALREP_TWOPHASE_STATE_PENDING,
};
use teseladb_rel_core::ids::pg_subscription_rel::SUBREL_STATE_INIT;
use teseladb_rel_exec::check_subscription_target;
use teseladb_rel_nodes::{CreateSubscriptionStmt, RangeVar};
use teseladb_rel_txn::xact::block::prevent_in_transaction_block;

use super::options::{self, ORIGIN_ANY};
use super::publisher::SlotSnapshot;
use super::publisher::{self, Origins, Published, Publisher};
use super::*;
use crate::logical::{origin, workers};
use crate::stat;
use crate::stat::pending::Fate;
use crate::stat::table::{Key, Kind};

const NOT_CONNECTED: &str = "To initiate replication, you must manually create the replication slot, enable the \
                             subscription, and alter the subscription to refresh publications.";

/// The names in a list of publications, which has none twice.
pub(super) fn publications(list: &[Node]) -> SqlResult<Vec<String>> {
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for node in list {
        let name = node.as_string().unwrap_or_default();
        if out.iter().any(|other| other == name) {
            let text = format!("publication name \"{name}\" used more than once");
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        out.push(name.to_owned());
    }
    Ok(out)
}

/// Warns if a role is nobody in a server.
pub(super) fn warn_unmapped(s: &mut Session, user: Oid, of: Oid) -> SqlResult<()> {
    match mapping(s, user, of) {
        Ok(_) => Ok(()),
        Err(e) if e.code == states::UNDEFINED_OBJECT => {
            s.notice(SqlError { severity: Severity::Warning, ..e });
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// The table of here with the name of one of there: it has to be there and to take its changes.
pub(super) fn target(s: &mut Session, of: &Published) -> SqlResult<Oid> {
    let var = RangeVar {
        schemaname: Some(of.schema.clone()),
        relname: Some(of.name.clone()),
        inh: true,
        location: -1,
        ..RangeVar::default()
    };
    let how = Lookup { lock: lock::ACCESS_SHARE, missing_ok: false, wait: WaitPolicy::Block };
    let relation = range_var_relid(s, &var, how, None)?;
    check_subscription_target(s, relation, of.kind, (&of.schema, &of.name))?;
    Ok(relation)
}

/// The key of what is counted of a subscription.
pub(crate) fn counted(id: Oid) -> Key {
    Key { kind: Kind::Subscription, database: Oid::INVALID, object: u64::from(id.0) }
}

pub(super) fn create(
    s: &mut Session,
    stmt: &CreateSubscriptionStmt,
    text: &str,
    top: bool,
) -> SqlResult<()> {
    let mut given = options::parse(s, &stmt.options, options::OF_CREATE, text)?;
    options::combine(&mut given)?;
    let creates = given.create_slot.unwrap_or(true);
    if creates {
        let what = "CREATE SUBSCRIPTION ... WITH (create_slot = true)";
        prevent_in_transaction_block(s, top, what)?;
    }
    let owner = s.user;
    if !has_privs_of_role(s, owner, Oid(ROLE_PG_CREATE_SUBSCRIPTION as u32))? {
        let text = "permission denied to create subscription";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).detail(
            "Only roles with privileges of the \"pg_create_subscription\" role may create subscriptions.",
        ));
    }
    may_create(s)?;
    let needs = given.password_required.unwrap_or(true);
    let is_super = is_superuser(s, owner)?;
    if !needs && !is_super {
        return Err(superuser_only());
    }
    lock_subscriptions(s)?;
    let name = stmt.subname.clone().unwrap_or_default();
    if by_name(s, &name)?.is_some() {
        let text = format!("subscription \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    if given.max_retention.unwrap_or(0) > 0 {
        alter::useless_retention(s);
    }
    let connects_now = given.connect.unwrap_or(true);
    let (server, conninfo) = match &stmt.servername {
        Some(server) => {
            let (id, text) = from_server(s, server, owner, connects_now)?;
            (id, text)
        }
        None => (Oid::INVALID, stmt.conninfo.clone()),
    };
    if let Some(conninfo) = &conninfo {
        publisher::check(conninfo, needs && !is_super)?;
    }
    let catalog = s.catalog();
    let id = catalog.new_oid(s, PgSubscription::CATALOG)?;
    let copies = given.copy_data.unwrap_or(true);
    let two_phase = given.two_phase.unwrap_or(false);
    let sub = PgSubscription {
        oid: id,
        subdbid: s.database,
        subskiplsn: 0,
        subname: name.clone(),
        subowner: owner,
        subenabled: given.enabled.unwrap_or(true),
        subbinary: given.binary.unwrap_or(false),
        substream: given.streaming.unwrap_or(LOGICALREP_STREAM_PARALLEL),
        subtwophasestate: if two_phase {
            LOGICALREP_TWOPHASE_STATE_PENDING
        } else {
            LOGICALREP_TWOPHASE_STATE_DISABLED
        },
        subdisableonerr: given.disable_on_error.unwrap_or(false),
        subpasswordrequired: needs,
        subrunasowner: given.run_as_owner.unwrap_or(false),
        subfailover: given.failover.unwrap_or(false),
        subretaindeadtuples: false,
        submaxretention: given.max_retention.unwrap_or(0),
        subretentionactive: false,
        subserver: server,
        subconninfo: stmt.conninfo.clone(),
        subslotname: given.slot_name.unwrap_or_else(|| Some(name.clone())),
        subsynccommit: given.synchronous_commit.unwrap_or_else(|| "off".to_owned()),
        subwalrcvtimeout: given.wal_receiver_timeout.unwrap_or_else(|| "-1".to_owned()),
        subpublications: publications(&stmt.publication)?,
        suborigin: Some(given.origin.unwrap_or_else(|| ORIGIN_ANY.to_owned())),
    };
    catalog.insert(s, PgSubscription::CATALOG, sub.row())?;
    record_owner(s, PgSubscription::CATALOG, id, owner)?;
    if server.is_valid() {
        let on = ObjectAddress::new(FOREIGN_SERVER_RELATION_ID, server);
        record(s, ObjectAddress::new(PgSubscription::CATALOG, id), on, DependencyType::Normal)?;
    }
    origin::create_named(s, &origin_name(id, Oid::INVALID))?;
    let txn = s.txn();
    txn.command_counter_increment(s)?;
    if connects_now {
        let conninfo = conninfo.unwrap_or_default();
        let mut publisher = Publisher::need(s, &conninfo, needs && !is_super, &name)?;
        begin(s, &mut publisher, sub, copies, creates)?;
    } else {
        let (level, code) = (Severity::Warning, states::WARNING);
        let text = "subscription was created, but is not connected";
        s.notice(SqlError::message(level, code, text).hint(NOT_CONNECTED));
    }
    stat::fated(s, counted(id), Fate::Made);
    if given.enabled.unwrap_or(true) {
        workers::wake_at_commit(s, id);
    }
    Ok(())
}

/// Notes the tables that the publisher has, and makes the slot there.
fn begin(
    s: &mut Session,
    publisher: &mut Publisher,
    sub: PgSubscription,
    copies: bool,
    creates: bool,
) -> SqlResult<()> {
    let names = &sub.subpublications;
    publisher.check_publications(s, names)?;
    let origins = Origins {
        subscription: &sub.subname,
        publications: names,
        origin: sub.suborigin.as_deref().unwrap_or_default(),
        copies,
    };
    publisher.check_origins(s, &origins, false, &[])?;
    publisher.check_origins(s, &origins, true, &[])?;
    let state = if copies { SUBREL_STATE_INIT } else { SUBREL_STATE_READY };
    let mut has_tables = false;
    for of in publisher.relations(s, names)? {
        let relation = target(s, &of)?;
        has_tables |= get_rel_relkind(s, relation)? != RELKIND_SEQUENCE;
        add_state(s, sub.oid, relation, state)?;
    }
    let Some(slot) = sub.subslotname.clone().filter(|_| creates) else { return Ok(()) };
    // With tables to copy, it waits until they are all ready.
    let waits = sub.subtwophasestate == LOGICALREP_TWOPHASE_STATE_PENDING;
    let two_phase = waits && !copies && has_tables;
    publisher.create_slot(s, &slot, two_phase, sub.subfailover, SlotSnapshot::Nothing)?;
    if two_phase {
        let subtwophasestate = LOGICALREP_TWOPHASE_STATE_ENABLED;
        update(s, &PgSubscription { subtwophasestate, ..sub })?;
    }
    s.notice(SqlError::notice(format!("created replication slot \"{slot}\" on publisher")));
    Ok(())
}

/// The server of a subscription and, if it is about to connect, the text of its connection.
fn from_server(
    s: &mut Session,
    name: &str,
    owner: Oid,
    connects_now: bool,
) -> SqlResult<(Oid, Option<String>)> {
    let id = teseladb_rel_catalog::foreign::server_oid(s, name, false)?;
    let server = server(s, id)?;
    let result = object_check(s, FOREIGN_SERVER_RELATION_ID, id, owner, ACL_USAGE)?;
    require(result, ObjectType::ObjectForeignServer, &server.name)?;
    warn_unmapped(s, owner, id)?;
    if connects_now {
        return Ok((id, Some(connection_of(s, owner, &server)?)));
    }
    connects(s, &server)?;
    Ok((id, None))
}
