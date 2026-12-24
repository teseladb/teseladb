//! `DROP SUBSCRIPTION` and `ALTER SUBSCRIPTION … OWNER TO`.

use teseladb_rel_catalog::acl::{check_can_set_role, denied, owner_check, rolespec_oid};
use teseladb_rel_catalog::dependency::{
    self, Dropped, Droppers, delete_records, delete_shared_records,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_nodes::{AlterOwnerStmt, DropSubscriptionStmt};
use teseladb_rel_txn::xact::block::prevent_in_transaction_block;

use super::create::{counted, warn_unmapped};
use super::publisher::Publisher;
use super::*;
use crate::logical::{origin, workers};
use crate::stat;
use crate::stat::pending::Fate;

pub(super) fn drop(s: &mut Session, stmt: &DropSubscriptionStmt, top: bool) -> SqlResult<()> {
    lock_subscriptions(s)?;
    let name = stmt.subname.as_deref().unwrap_or_default();
    let Some(sub) = by_name(s, name)? else {
        if !stmt.missing_ok {
            return Err(missing(name));
        }
        let text = format!("subscription \"{name}\" does not exist, skipping");
        s.notice(SqlError::notice(text));
        return Ok(());
    };
    let (id, user) = (sub.oid, s.user);
    let needs = needs_password(s, &sub)?;
    if !owner_check(s, PgSubscription::CATALOG, id, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectSubscription, name));
    }
    lock_one(s, id, lock::ACCESS_EXCLUSIVE)?;
    if sub.subslotname.is_some() {
        // The slot does not come back if the transaction is undone.
        prevent_in_transaction_block(s, top, "DROP SUBSCRIPTION")?;
    }
    let address = ObjectAddress::new(PgSubscription::CATALOG, id);
    if let Some(watch) = s.slot::<Droppers>().watch {
        watch(s, &[Dropped { address, original: true, normal: true }])?;
    }
    let catalog = s.catalog();
    catalog.delete(s, PgSubscription::CATALOG, &sub.row())?;
    // None starts again, as this has the subscription until it ends.
    workers::stop(s, id, |_| true)?;
    workers::forget(s, id)?;
    let copying = relations(s, id, Wanted::Tables, true)?;
    for row in &copying {
        origin::drop_named(s, &origin_name(id, row.srrelid), true)?;
    }
    delete_records(s, PgSubscription::CATALOG, id, false)?;
    delete_shared_records(s, address)?;
    remove_states(s, id, None)?;
    origin::drop_named(s, &origin_name(id, Oid::INVALID), true)?;
    stat::fated(s, counted(id), Fate::Dropped);
    if sub.subslotname.is_none() && copying.is_empty() {
        return Ok(());
    }
    drop_slots(s, &sub, needs, &copying)
}

/// Drops the slots of a subscription in its publisher. Without one of its own, those of its tables are left there if it
/// cannot be reached.
fn drop_slots(
    s: &mut Session,
    sub: &PgSubscription,
    needs: bool,
    copying: &[PgSubscriptionRel],
) -> SqlResult<()> {
    let reached = match reachable(s, sub)? {
        Ok(text) => Publisher::connect(s, &text, needs, &sub.subname)?,
        Err(why) => Err(why),
    };
    let mut slots = Vec::new();
    for row in copying.iter().filter(|row| has_slot(row)) {
        slots.push(slot_name(s, sub.oid, row.srrelid)?);
    }
    let mut publisher = match (reached, &sub.subslotname) {
        (Ok(publisher), _) => publisher,
        (Err(_), None) => return Ok(()),
        (Err(why), Some(slot)) => {
            for slot in slots {
                let text = format!("could not drop tablesync replication slot \"{slot}\"");
                s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
            }
            let text = format!(
                "could not connect to publisher when attempting to drop replication slot \"{slot}\": {why}"
            );
            return Err(SqlError::new(states::CONNECTION_FAILURE, text).hint(
                "Use ALTER SUBSCRIPTION ... DISABLE to disable the subscription, and then use ALTER SUBSCRIPTION ... SET (slot_name = NONE) to disassociate it from the slot.",
            ));
        }
    };
    for slot in slots {
        publisher.drop_slot(s, &slot, true)?;
    }
    match &sub.subslotname {
        Some(slot) => publisher.drop_slot(s, slot, false),
        None => Ok(()),
    }
}

/// The text of the connection, or why its owner has none: `construct_subserver_conninfo`.
fn reachable(s: &mut Session, sub: &PgSubscription) -> SqlResult<Result<String, String>> {
    if !sub.subserver.is_valid() {
        return Ok(sub.subconninfo.clone().ok_or_else(String::new));
    }
    let server = server(s, sub.subserver)?;
    match may_use(s, sub.subowner, &server) {
        Ok(()) => connection_of(s, sub.subowner, &server).map(Ok),
        Err(e) if e.code == states::INSUFFICIENT_PRIVILEGE => Ok(Err(e.message.to_string())),
        Err(e) => Err(e),
    }
}

/// `ALTER SUBSCRIPTION … OWNER TO`.
pub(super) fn change_owner(s: &mut Session, stmt: &AlterOwnerStmt) -> SqlResult<()> {
    let role = stmt.newowner.as_deref().cloned().unwrap_or_default();
    let to = rolespec_oid(s, &role, false)?;
    let name = stmt.object.as_ref().and_then(Node::as_string).unwrap_or_default();
    lock_subscriptions(s)?;
    let sub = by_name(s, name)?.ok_or_else(|| missing(name))?;
    if sub.subowner == to {
        return Ok(());
    }
    let user = s.user;
    if !owner_check(s, PgSubscription::CATALOG, sub.oid, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectSubscription, name));
    }
    if !sub.subpasswordrequired && !is_superuser(s, user)? {
        return Err(superuser_only());
    }
    check_can_set_role(s, user, to)?;
    may_create(s)?;
    if sub.subserver.is_valid() {
        warn_unmapped(s, to, sub.subserver)?;
    }
    let id = sub.oid;
    update(s, &PgSubscription { subowner: to, ..sub })?;
    dependency::change_owner(s, PgSubscription::CATALOG, id, to)?;
    workers::wake_at_commit(s, Oid::INVALID);
    Ok(())
}
