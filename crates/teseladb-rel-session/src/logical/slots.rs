//! Translated from replication/slotfuncs.c of the reference (see NOTICE), with what it uses of replication/slot.c and
//! replication/logical/logical.c: the replication slots.

mod copy;
pub mod obsolete;
mod view;

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_core::ids::pg_authid;
use teseladb_rel_core::{CacheId, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states};

use teseladb_rel_txn::xact::block;
use teseladb_types::{DecodeError, Decoder, Encoder};

use super::node;
use super::node::{Kept, end_of_log, has_written, own, slots, sweep};
use super::{Lsn, Value, decoding, lsn, not_now, record, shown, void};
use crate::node::leases::Part;

/// The most bytes of a name, and one more.
const MAX_NAME: usize = 64;
const FAILOVER_OF_TEMPORARY: &str = "cannot enable failover for a temporary replication slot";
/// How often somebody that waits for a slot looks whether it is free, in microseconds.
const PAUSE: u64 = 10_000;
const LIMIT: &str = "max_replication_slots";
const DEFAULT_LIMIT: i64 = 10;
/// The slot of the launcher of the subscriptions, which nobody else takes.
const CONFLICT_DETECTION: &str = "pg_conflict_detection";

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_create_physical_replication_slot", create_physical),
    ("pg_create_logical_replication_slot", create_logical),
    ("pg_drop_replication_slot", drop),
    ("pg_get_replication_slots", view::all),
    ("pg_replication_slot_advance", advance),
    ("pg_copy_logical_replication_slot_a", |s, call| copy::copy(s, call, true)),
    ("pg_copy_logical_replication_slot_b", |s, call| copy::copy(s, call, true)),
    ("pg_copy_logical_replication_slot_c", |s, call| copy::copy(s, call, true)),
    ("pg_copy_physical_replication_slot_a", |s, call| copy::copy(s, call, false)),
    ("pg_copy_physical_replication_slot_b", |s, call| copy::copy(s, call, false)),
    ("pg_sync_replication_slots", |s, _| {
        check_permissions(s)?;
        Err(not_now("replication slots can only be synchronized to a standby server"))
    }),
];

/// How long a slot lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Persistence {
    /// Until it is dropped.
    #[default]
    Persistent,
    /// Until its session leaves it: it is not finished yet.
    Ephemeral,
    /// Until its session ends or fails.
    Temporary,
}

/// Why a slot is of no use any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalidation {
    /// The history of the tables does not go back to where it was.
    WalRemoved = 1,
    /// Nobody used it for longer than `idle_replication_slot_timeout`.
    IdleTimeout = 2,
}

impl Invalidation {
    fn name(self) -> &'static str {
        match self {
            Invalidation::WalRemoved => "wal_removed",
            Invalidation::IdleTimeout => "idle_timeout",
        }
    }
}

/// A replication slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Slot {
    /// Its name.
    pub name: String,
    /// What writes the changes of a logical one.
    pub plugin: String,
    /// The database of a logical one, 0 for a physical one.
    pub database: Oid,
    /// How long it lives.
    pub persistence: Persistence,
    /// Whether it gives the prepared transactions when they are prepared.
    pub two_phase: bool,
    /// From where it does, 0 for unknown.
    pub two_phase_at: Lsn,
    /// Whether the nodes that follow this one have it too.
    pub failover: bool,
    /// From where it needs the log, 0 for nowhere.
    pub restart: Lsn,
    /// Up to where a logical one was read, 0 for unknown.
    pub confirmed: Lsn,
    /// Why it is of no use, if it is not.
    pub invalidated: Option<Invalidation>,
    /// The session that has it, 0 for none.
    pub active: i32,
    /// Since when nobody uses it, 0 for in use.
    pub inactive_since: i64,
}

impl Kept for Slot {
    const PART: Part = Part::Slots;

    fn encode(&self, e: &mut Encoder) {
        e.str(&self.name).str(&self.plugin).u32(self.database.0);
        e.u8(self.persistence as u8).bool(self.two_phase).u64(self.two_phase_at);
        e.bool(self.failover).u64(self.restart).u64(self.confirmed);
        e.u8(self.invalidated.map_or(0, |why| why as u8));
        e.u32(self.active.cast_unsigned()).i64(self.inactive_since);
    }

    fn decode(d: &mut Decoder<'_>) -> Result<Slot, DecodeError> {
        let (name, plugin, database) = (d.str()?.to_owned(), d.str()?.to_owned(), Oid(d.u32()?));
        let persistence = match d.u8()? {
            0 => Persistence::Persistent,
            1 => Persistence::Ephemeral,
            _ => Persistence::Temporary,
        };
        Ok(Slot {
            name,
            plugin,
            database,
            persistence,
            two_phase: d.bool()?,
            two_phase_at: d.u64()?,
            failover: d.bool()?,
            restart: d.u64()?,
            confirmed: d.u64()?,
            invalidated: match d.u8()? {
                0 => None,
                1 => Some(Invalidation::WalRemoved),
                _ => Some(Invalidation::IdleTimeout),
            },
            active: d.u32()?.cast_signed(),
            inactive_since: d.i64()?,
        })
    }

    fn holders(&self) -> Vec<i32> {
        (self.active != 0).then_some(self.active).into_iter().collect()
    }

    fn left_by(&mut self, _: i32, now: i64) -> bool {
        self.active = 0;
        self.set_inactive_since(now);
        self.persistence == Persistence::Persistent
    }
}

impl Slot {
    /// Whether it is of a database.
    pub fn is_logical(&self) -> bool {
        self.database.is_valid()
    }

    /// What is of no use does not change.
    fn set_inactive_since(&mut self, at: i64) {
        if self.invalidated.is_none() {
            self.inactive_since = at;
        }
    }
}

fn check_permissions(s: &mut Session) -> SqlResult<()> {
    let user = s.user;
    if is_superuser(s, user)? {
        return Ok(());
    }
    let row = s.lookup(CacheId::Authoid, &[user.into()])?;
    if row.map_or(Ok(false), |r| r.bool(pg_authid::ROLREPLICATION))? {
        return Ok(());
    }
    let text = "permission denied to use replication slots";
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
        .detail("Only roles with the REPLICATION attribute may use replication slots."))
}

fn check_requirements(s: &Session) -> SqlResult<()> {
    if s.guc.int(LIMIT, DEFAULT_LIMIT) == 0 {
        return Err(not_now(format!("replication slots can only be used if \"{LIMIT}\" > 0")));
    }
    if s.guc.get("wal_level") == Some("minimal") {
        let text = "replication slots can only be used if \"wal_level\" >= \"replica\"";
        return Err(not_now(text));
    }
    Ok(())
}

/// What the functions that decode ask for: the permission is checked before.
pub(super) fn check_decoding(s: &mut Session) -> SqlResult<()> {
    check_requirements(s)?;
    if !s.database.is_valid() {
        return Err(not_now("logical decoding requires a database connection"));
    }
    Ok(())
}

/// Both checks, in their order.
pub(crate) fn check_to_decode(s: &mut Session) -> SqlResult<()> {
    check_permissions(s)?;
    check_decoding(s)
}

pub(crate) fn check_name(name: &str) -> SqlResult<()> {
    if name.is_empty() {
        let text = format!("replication slot name \"{name}\" is too short");
        return Err(SqlError::new(states::INVALID_NAME, text));
    }
    if name.len() >= MAX_NAME {
        let text = format!("replication slot name \"{name}\" is too long");
        return Err(SqlError::new(states::NAME_TOO_LONG, text));
    }
    if !name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_')) {
        let text = format!("replication slot name \"{name}\" contains invalid character");
        return Err(SqlError::new(states::INVALID_NAME, text).hint(
            "Replication slot names may only contain lower case letters, numbers, and the underscore character.",
        ));
    }
    if name == CONFLICT_DETECTION {
        let text = format!("replication slot name \"{name}\" is reserved");
        let hint = format!(
            "The name \"{CONFLICT_DETECTION}\" is reserved for the conflict detection slot."
        );
        return Err(SqlError::new(states::RESERVED_NAME, text).hint(hint));
    }
    Ok(())
}

fn does_not_exist(name: &str) -> SqlError {
    let text = format!("replication slot \"{name}\" does not exist");
    SqlError::new(states::UNDEFINED_OBJECT, text)
}

/// Whether the session has taken a slot, so that there is something to look for when it ends.
#[derive(Default)]
struct Took(bool);

/// The slot with a name as it is now.
pub(super) fn find(s: &mut Session, name: &str) -> SqlResult<Option<Slot>> {
    sweep::<Slot>(s)?;
    Ok(node::all::<Slot>(s)?.into_iter().find(|slot| slot.name == name))
}

/// Changes a slot that is there.
fn change(s: &mut Session, name: &str, how: &mut dyn FnMut(&mut Slot)) -> SqlResult<()> {
    slots(s, &mut |all| {
        let slot = all.iter_mut().find(|slot| slot.name == name);
        how(slot.ok_or_else(|| does_not_exist(name))?);
        Ok(())
    })
}

/// Adds a slot that the session has.
pub(super) fn create(s: &mut Session, slot: &Slot) -> SqlResult<()> {
    check_name(&slot.name)?;
    if slot.failover && slot.persistence == Persistence::Temporary {
        return Err(SqlError::unsupported(FAILOVER_OF_TEMPORARY));
    }
    sweep::<Slot>(s)?;
    let limit = s.guc.int(LIMIT, DEFAULT_LIMIT);
    let active = own(s)?;
    s.slot::<Took>().0 = true;
    slots(s, &mut |all| {
        if all.iter().any(|other| other.name == slot.name) {
            let text = format!("replication slot \"{}\" already exists", slot.name);
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        if all.len() as i64 >= limit {
            let text = "all replication slots are in use";
            return Err(SqlError::new(states::CONFIGURATION_LIMIT_EXCEEDED, text)
                .hint(format!("Free one or increase \"{LIMIT}\".")));
        }
        all.push(Slot { active, ..slot.clone() });
        Ok(())
    })
}

/// Takes a slot for the session. With `valid`, only if it is still of use.
pub(crate) fn acquire(s: &mut Session, name: &str, valid: bool) -> SqlResult<Slot> {
    sweep::<Slot>(s)?;
    let own = own(s)?;
    s.slot::<Took>().0 = true;
    slots(s, &mut |all| {
        let slot = all.iter_mut().find(|slot| slot.name == name);
        let slot = slot.ok_or_else(|| does_not_exist(name))?;
        if name == CONFLICT_DETECTION {
            let text = format!("cannot acquire replication slot \"{name}\"");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text).detail(
                "The slot is reserved for conflict detection and can only be acquired by logical replication launcher.",
            ));
        }
        if slot.active != 0 && slot.active != own {
            let text = format!("replication slot \"{name}\" is active for PID {}", slot.active);
            return Err(SqlError::new(states::OBJECT_IN_USE, text));
        }
        if let Some(why) = slot.invalidated.filter(|_| valid) {
            let text = format!("can no longer access replication slot \"{name}\"");
            return Err(not_now(text).detail(format!(
                "This replication slot has been invalidated due to \"{}\".",
                why.name()
            )));
        }
        slot.active = own;
        slot.set_inactive_since(0);
        Ok(slot.clone())
    })
}

/// Leaves a slot. One that was not finished goes away, and a temporary one is still of the session.
pub(crate) fn release(s: &mut Session, name: &str) -> SqlResult<()> {
    let now = s.env().now();
    slots(s, &mut |all| {
        all.retain(|slot| slot.name != name || slot.persistence != Persistence::Ephemeral);
        if let Some(slot) = all.iter_mut().find(|slot| slot.name == name) {
            if slot.persistence == Persistence::Persistent {
                slot.active = 0;
            }
            slot.set_inactive_since(now);
        }
        Ok(())
    })
}

/// Does something with a slot that the session has, and leaves it however it ends.
pub(crate) fn holding<T>(
    s: &mut Session,
    name: &str,
    work: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let done = work(s);
    let left = release(s, name);
    let done = done?;
    left.map(|()| done)
}

/// Drops the temporary slots of the session: when it ends and when a statement of it fails.
pub(crate) fn end_session(s: &mut Session) -> SqlResult<()> {
    if !std::mem::take(&mut s.slot::<Took>().0) {
        return Ok(());
    }
    let (own, now) = (own(s)?, s.env().now());
    slots(s, &mut |all| {
        all.retain_mut(|slot| slot.active != own || slot.left_by(own, now));
        Ok(())
    })
}

fn create_physical(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let name = call.arg_str(0)?;
    let (reserve, temporary) = (call.arg_bool(1)?, call.arg_bool(2)?);
    check_permissions(s)?;
    check_requirements(s)?;
    let restart = if reserve { end_of_log(s)? } else { 0 };
    let persistence = if temporary { Persistence::Temporary } else { Persistence::Persistent };
    create(s, &Slot { name: name.to_owned(), persistence, restart, ..Slot::default() })?;
    release(s, name)?;
    record(s, call, vec![Some(name.into()), reserve.then(|| lsn(restart))])
}

/// Adds a logical slot and finds where it starts. The session has it, and it is not finished unless it is temporary.
fn start_logical(s: &mut Session, slot: &Slot, from: Lsn) -> SqlResult<(Lsn, Lsn)> {
    create(s, slot)?;
    begin(s, slot, from).or_else(|error| {
        slots(s, &mut |all| {
            all.retain(|other| other.name != slot.name);
            Ok(())
        })?;
        Err(error)
    })
}

/// Finds where a logical slot that the session made starts.
pub(super) fn begin(s: &mut Session, slot: &Slot, from: Lsn) -> SqlResult<(Lsn, Lsn)> {
    if block::is_transaction_or_transaction_block(s) && has_written(s)? {
        let text =
            "cannot create logical replication slot in transaction that has performed writes";
        return Err(SqlError::new(states::ACTIVE_SQL_TRANSACTION, text));
    }
    decoding::start(s, slot, from)
}

/// Writes where a logical slot starts: from now on it is there for good, unless it is temporary.
pub(super) fn finish(
    s: &mut Session,
    name: &str,
    (restart, confirmed): (Lsn, Lsn),
) -> SqlResult<()> {
    change(s, name, &mut |slot| {
        (slot.restart, slot.confirmed) = (restart, confirmed);
        // The prepared transactions before this place were not seen.
        slot.two_phase_at = if slot.two_phase { confirmed } else { 0 };
        finished(slot);
    })
}

/// How a logical slot is until it is finished.
pub(super) fn unfinished(temporary: bool) -> Persistence {
    if temporary { Persistence::Temporary } else { Persistence::Ephemeral }
}

/// How it is then.
fn finished(slot: &mut Slot) {
    if slot.persistence == Persistence::Ephemeral {
        slot.persistence = Persistence::Persistent;
    }
}

fn create_logical(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let (name, plugin) = (call.arg_str(0)?, call.arg_str(1)?);
    let slot = Slot {
        name: name.to_owned(),
        plugin: plugin.to_owned(),
        database: s.database,
        persistence: unfinished(call.arg_bool(2)?),
        two_phase: call.arg_bool(3)?,
        failover: call.arg_bool(4)?,
        ..Slot::default()
    };
    check_to_decode(s)?;
    let (restart, confirmed) = start_logical(s, &slot, 0)?;
    finish(s, name, (restart, confirmed))?;
    release(s, name)?;
    record(s, call, vec![Some(name.into()), Some(lsn(confirmed))])
}

/// How many slots of a database a session has.
pub(crate) fn active_of(s: &mut Session, database: Oid) -> SqlResult<usize> {
    sweep::<Slot>(s)?;
    let all = node::all::<Slot>(s)?;
    Ok(all.iter().filter(|slot| slot.database == database && slot.active != 0).count())
}

/// Drops the slots of a database that goes. Unlike the rest of it, they do not come back if the command fails later.
pub(crate) fn drop_of(s: &mut Session, database: Oid) -> SqlResult<()> {
    slots(s, &mut |all| {
        if let Some(slot) = all.iter().find(|slot| slot.database == database && slot.active != 0) {
            let text =
                format!("replication slot \"{}\" is active for PID {}", slot.name, slot.active);
            return Err(SqlError::new(states::OBJECT_IN_USE, text));
        }
        all.retain(|slot| slot.database != database);
        Ok(())
    })
}

fn drop(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let name = call.arg_str(0)?;
    check_permissions(s)?;
    check_requirements(s)?;
    drop_slot(s, name, false)?;
    Ok(Some(void()))
}

/// `ReplicationSlotDrop`: drops a slot once nobody uses it, if it may wait for that.
pub(super) fn drop_slot(s: &mut Session, name: &str, wait: bool) -> SqlResult<()> {
    while let Err(error) = acquire(s, name, false) {
        if !wait || error.code != states::OBJECT_IN_USE {
            return Err(error);
        }
        s.env().sleep(PAUSE)?;
    }
    slots(s, &mut |all| {
        all.retain(|slot| slot.name != name);
        Ok(())
    })
}

/// `ReplicationSlotAlter`: changes what is given of a logical slot.
pub(super) fn alter(
    s: &mut Session,
    name: &str,
    failover: Option<bool>,
    two_phase: Option<bool>,
) -> SqlResult<()> {
    let slot = acquire(s, name, true)?;
    holding(s, name, |s| {
        if !slot.is_logical() {
            let text = "cannot use ALTER_REPLICATION_SLOT with a physical replication slot";
            return Err(SqlError::unsupported(text));
        }
        if failover == Some(true) && slot.persistence == Persistence::Temporary {
            return Err(SqlError::unsupported(FAILOVER_OF_TEMPORARY));
        }
        if two_phase == Some(true) {
            return Err(decoding::no_two_phase());
        }
        change(s, name, &mut |slot| {
            slot.failover = failover.unwrap_or(slot.failover);
            slot.two_phase = two_phase.unwrap_or(slot.two_phase);
        })
    })
}

fn advance(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let (name, to) = (call.arg_str(0)?, call.arg_i64(1)? as Lsn);
    check_permissions(s)?;
    if to == 0 {
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, "invalid target WAL LSN"));
    }
    let to = to.min(end_of_log(s)?);
    let slot = acquire(s, name, true)?;
    let end = holding(s, name, |s| move_to(s, &slot, to))?;
    record(s, call, vec![Some(name.into()), Some(lsn(end))])
}

fn move_to(s: &mut Session, slot: &Slot, to: Lsn) -> SqlResult<Lsn> {
    let name = &slot.name;
    if slot.restart == 0 {
        let detail = "This slot has never previously reserved WAL, or it has been invalidated.";
        return Err(
            not_now(format!("replication slot \"{name}\" cannot be advanced")).detail(detail)
        );
    }
    let least = if slot.is_logical() { slot.confirmed } else { slot.restart };
    if to < least {
        return Err(not_now(format!(
            "cannot advance replication slot to {}, minimum is {}",
            shown(to),
            shown(least)
        )));
    }
    if !slot.is_logical() {
        change(s, name, &mut |slot| slot.restart = to)?;
        return Ok(to);
    }
    confirm(s, name, to, to)?;
    Ok(to)
}

/// Writes up to where a logical slot was read, and from where it needs the log. It never goes back.
pub(crate) fn confirm(s: &mut Session, name: &str, restart: Lsn, to: Lsn) -> SqlResult<()> {
    change(s, name, &mut |slot| {
        slot.restart = slot.restart.max(restart);
        slot.confirmed = slot.confirmed.max(to);
    })
}
