//! Translated from replication/logical/origin.c of the reference (see NOTICE): the origins of the changes that come from
//! other servers, and how far each one was replayed.

use teseladb_rel_catalog::acl::is_reserved_name;
use teseladb_rel_catalog::forms::{Form, PgReplicationOrigin};
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_replication_origin::REPLICATION_ORIGIN_RELATION_ID;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_txn::xid::commit_ts;

use teseladb_types::{DecodeError, Decoder, Encoder};

use super::node::{self, Kept, commit_progress, has_written, origins, own, set_progress, sweep};
use super::{Lsn, Value, lsn, not_now, rows, some_lsn, void};
use crate::node::leases::Part;
use crate::portal::with_snapshot;

/// The most bytes of a name.
const MAX_NAME: usize = 512;
/// The last number but one: it says that a change is not sent on.
const DO_NOT_REPLICATE: Oid = Oid(u16::MAX as u32);
const LIMIT: &str = "max_active_replication_origins";
const DEFAULT_LIMIT: i64 = 10;
/// The names that a subscription uses for something else.
const NONE: &str = "none";
const ANY: &str = "any";

/// An origin that was replayed, or that somebody took to do it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    /// Its number in the catalog.
    pub id: Oid,
    /// The session that took it first, 0 for none.
    pub pid: i32,
    /// The sessions that have it.
    pub users: Vec<i32>,
}

impl Kept for Origin {
    const PART: Part = Part::Origins;

    fn encode(&self, e: &mut Encoder) {
        e.u32(self.id.0).u32(self.pid.cast_unsigned()).var(self.users.len() as u64);
        self.users.iter().for_each(|user| {
            e.u32(user.cast_unsigned());
        });
    }

    fn decode(d: &mut Decoder<'_>) -> Result<Origin, DecodeError> {
        let (id, pid) = (Oid(d.u32()?), d.u32()?.cast_signed());
        let users =
            (0..d.var()?).map(|_| d.u32().map(u32::cast_signed)).collect::<Result<_, _>>()?;
        Ok(Origin { id, pid, users })
    }

    fn holders(&self) -> Vec<i32> {
        self.users.clone()
    }

    fn left_by(&mut self, backend: i32, _: i64) -> bool {
        self.users.retain(|user| *user != backend);
        if self.pid == backend {
            self.pid = 0;
        }
        true
    }
}

/// The slot of the session with the origin it replays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionOrigin {
    /// The origin the session took.
    pub taken: Option<Oid>,
    /// What its transactions say of where they come from.
    pub transaction: TransactionOrigin,
}

/// Where a transaction comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransactionOrigin {
    /// Where its commit is there.
    pub at: Lsn,
    /// When it was committed there.
    pub time: i64,
}

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_replication_origin_create", create),
    ("pg_replication_origin_drop", drop),
    ("pg_replication_origin_oid", |s, call| {
        check(s, false)?;
        let found = by_name(s, call.arg_str(0)?, true)?;
        Ok(found.is_valid().then_some(found.into()))
    }),
    ("pg_replication_origin_session_setup", session_setup),
    ("pg_replication_origin_session_reset", session_reset),
    ("pg_replication_origin_session_is_setup", |s, _| {
        check(s, false)?;
        Ok(Some((s.slot::<commit_ts::Origin>().0 != 0).into()))
    }),
    ("pg_replication_origin_session_progress", |s, _| {
        check(s, true)?;
        let taken = taken(s)?;
        progress(s, taken)
    }),
    ("pg_replication_origin_xact_setup", |s, call| {
        check(s, true)?;
        taken(s)?;
        let (at, time) = (call.arg_i64(0)? as Lsn, call.arg_i64(1)?);
        s.slot::<SessionOrigin>().transaction = TransactionOrigin { at, time };
        Ok(Some(void()))
    }),
    ("pg_replication_origin_xact_reset", |s, _| {
        check(s, true)?;
        s.slot::<SessionOrigin>().transaction = TransactionOrigin::default();
        Ok(Some(void()))
    }),
    ("pg_replication_origin_advance", |s, call| {
        check(s, true)?;
        let (name, to) = (call.arg_str(0)?, call.arg_i64(1)? as Lsn);
        lock_catalog(s, lock::ROW_EXCLUSIVE)?;
        let id = by_name(s, name, false)?;
        advance(s, id, to, 0, true)?;
        Ok(Some(void()))
    }),
    ("pg_replication_origin_progress", |s, call| {
        check(s, true)?;
        let id = by_name(s, call.arg_str(0)?, false)?;
        progress(s, id)
    }),
    ("pg_show_replication_origin_status", status),
];

/// `replorigin_check_prerequisites`.
fn check(s: &mut Session, uses_them: bool) -> SqlResult<()> {
    if uses_them && s.guc.int(LIMIT, DEFAULT_LIMIT) == 0 {
        return Err(not_now(format!(
            "cannot query or manipulate replication origin when \"{LIMIT}\" is 0"
        )));
    }
    Ok(())
}

fn lock_catalog(s: &mut Session, mode: i32) -> SqlResult<()> {
    let txn = s.txn();
    txn.lock_table(s, REPLICATION_ORIGIN_RELATION_ID, mode, WaitPolicy::Block).map(|_| ())
}

/// The number of an origin, 0 if it is not there and that is no error.
pub fn by_name(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    match s.lookup(CacheId::Replorigname, &[name.into()])? {
        Some(row) => Ok(PgReplicationOrigin::of(&row)?.roident),
        None if missing_ok => Ok(Oid::INVALID),
        None => {
            let text = format!("replication origin \"{name}\" does not exist");
            Err(SqlError::new(states::UNDEFINED_OBJECT, text))
        }
    }
}

fn create(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    check(s, false)?;
    let name = call.arg_str(0)?;
    if is_reserved_name(name) || [NONE, ANY].iter().any(|n| name.eq_ignore_ascii_case(n)) {
        let text = format!("replication origin name \"{name}\" is reserved");
        return Err(SqlError::new(states::RESERVED_NAME, text).detail(format!(
            "Origin names \"{ANY}\", \"{NONE}\", and names starting with \"pg_\" are reserved."
        )));
    }
    create_named(s, name).map(|id| Some(id.into()))
}

/// Gives a name the first number that is free. Whoever does the same waits until this transaction ends.
pub fn create_named(s: &mut Session, name: &str) -> SqlResult<Oid> {
    if name.len() > MAX_NAME {
        let text = "replication origin name is too long";
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text)
            .detail(format!("Replication origin names must be no longer than {MAX_NAME} bytes.")));
    }
    lock_catalog(s, lock::EXCLUSIVE)?;
    let catalog = s.catalog();
    let mut used = Vec::new();
    for row in catalog.scan(s, REPLICATION_ORIGIN_RELATION_ID, &[])? {
        used.push(PgReplicationOrigin::of(&row)?.roident);
    }
    let free = (1..DO_NOT_REPLICATE.0).map(Oid).find(|id| !used.contains(id));
    let roident = free.ok_or_else(|| {
        let text = "could not find free replication origin ID";
        SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text)
    })?;
    let row = PgReplicationOrigin { roident, roname: name.to_owned() };
    with_snapshot(s, |s| catalog.insert(s, REPLICATION_ORIGIN_RELATION_ID, row.row()))?;
    increment(s)?;
    Ok(roident)
}

fn drop(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    check(s, false)?;
    drop_named(s, call.arg_str(0)?, false)?;
    Ok(Some(void()))
}

/// Takes an origin away with how far it was replayed.
pub fn drop_named(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<()> {
    // The reference locks the origin alone; here who drops one waits for who drops or adds another.
    lock_catalog(s, lock::EXCLUSIVE)?;
    let id = by_name(s, name, missing_ok)?;
    let Some(row) = s.lookup(CacheId::Replorigident, &[id.into()])? else {
        if missing_ok {
            return Ok(());
        }
        let text = format!("cache lookup failed for replication origin with ID {id}");
        return Err(SqlError::internal(text));
    };
    sweep::<Origin>(s)?;
    origins(s, &mut |all| {
        if let Some(used) = all.iter().find(|o| o.id == id && !o.users.is_empty()) {
            let by = if used.pid == 0 {
                String::from("another process")
            } else {
                format!("PID {}", used.pid)
            };
            let text = format!("could not drop replication origin with ID {id}, in use by {by}");
            return Err(SqlError::new(states::OBJECT_IN_USE, text));
        }
        all.retain(|o| o.id != id);
        Ok(())
    })?;
    set_progress(s, id, None)?;
    let catalog = s.catalog();
    with_snapshot(s, |s| catalog.delete(s, REPLICATION_ORIGIN_RELATION_ID, &row))?;
    increment(s)
}

fn is_active(origin: &Origin) -> SqlError {
    let by = if origin.pid == 0 {
        String::from("in another process")
    } else {
        format!("for PID {}", origin.pid)
    };
    let text = format!("replication origin with ID {} is already active {by}", origin.id);
    SqlError::new(states::OBJECT_IN_USE, text)
}

/// The place of a new origin among those in use.
fn new_place(all: &mut Vec<Origin>, id: Oid, limit: i64) -> SqlResult<&mut Origin> {
    if all.len() as i64 >= limit {
        let text = format!(
            "could not find free replication state slot for replication origin with ID {id}"
        );
        return Err(SqlError::new(states::CONFIGURATION_LIMIT_EXCEEDED, text)
            .hint(format!("Increase \"{LIMIT}\" and try again.")));
    }
    all.push(Origin { id, ..Origin::default() });
    let last = all.len() - 1;
    Ok(&mut all[last])
}

/// Says how far an origin that no session has was replayed: `replorigin_advance`. Only with `back` it can be less.
pub fn advance(s: &mut Session, id: Oid, remote: Lsn, local: Lsn, back: bool) -> SqlResult<()> {
    if id == DO_NOT_REPLICATE {
        return Ok(());
    }
    let limit = s.guc.int(LIMIT, DEFAULT_LIMIT);
    sweep::<Origin>(s)?;
    origins(s, &mut |all| match all.iter().find(|o| o.id == id) {
        Some(of) if !of.users.is_empty() => Err(is_active(of)),
        Some(_) => Ok(()),
        None => new_place(all, id, limit).map(|_| ()),
    })?;
    let before = node::progress(s, id)?;
    let remote = if back { remote } else { remote.max(before.0) };
    let local = if local != 0 && (back || before.1 < local) { local } else { before.1 };
    set_progress(s, id, Some((remote, local)))
}

/// How far an origin was replayed. A commit of this server is safe before anybody reads that it was done, so there is
/// nothing to wait for.
fn progress(s: &mut Session, id: Oid) -> Value {
    Ok(some_lsn(node::progress(s, id)?.0))
}

/// The origin that the session took.
fn taken(s: &mut Session) -> SqlResult<Oid> {
    let taken = s.slot::<SessionOrigin>().taken;
    taken.ok_or_else(|| not_now("no replication origin is configured"))
}

fn session_setup(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    check(s, true)?;
    let id = by_name(s, call.arg_str(0)?, false)?;
    take(s, id, call.arg_i32(1)?)?;
    s.slot::<commit_ts::Origin>().0 = number(id)?;
    Ok(Some(void()))
}

/// Takes an origin for the session, with the one that has it if its number is given: `replorigin_session_setup`.
pub fn take(s: &mut Session, id: Oid, with: i32) -> SqlResult<()> {
    if s.slot::<SessionOrigin>().taken.is_some() {
        return Err(not_now("cannot setup replication origin when one is already setup"));
    }
    let limit = s.guc.int(LIMIT, DEFAULT_LIMIT);
    sweep::<Origin>(s)?;
    let own = own(s)?;
    origins(s, &mut |all| {
        let of = match all.iter().position(|o| o.id == id) {
            Some(at) if with == 0 && (all[at].pid != 0 || !all[at].users.is_empty()) => {
                return Err(is_active(&all[at]));
            }
            Some(at) if with != 0 && all[at].pid != with => {
                let text = format!("replication origin with ID {id} is not active for PID {with}");
                return Err(SqlError::new(states::OBJECT_IN_USE, text));
            }
            Some(at) => &mut all[at],
            None if with != 0 => {
                return Err(not_now(format!(
                    "cannot use PID {with} for inactive replication origin with ID {id}"
                )));
            }
            None => new_place(all, id, limit)?,
        };
        if with == 0 {
            of.pid = own;
        }
        of.users.push(own);
        Ok(())
    })?;
    s.slot::<SessionOrigin>().taken = Some(id);
    Ok(())
}

/// Takes an origin that the transactions of the session write from now on.
pub(super) fn follow(s: &mut Session, id: Oid) -> SqlResult<()> {
    take(s, id, 0)?;
    s.slot::<commit_ts::Origin>().0 = number(id)?;
    Ok(())
}

/// Leaves it.
pub(super) fn unfollow(s: &mut Session) -> SqlResult<()> {
    end_session(s)?;
    forget_transaction(s);
    *s.slot::<SessionOrigin>() = SessionOrigin::default();
    Ok(())
}

/// The transactions of the session no longer say where they come from.
pub(super) fn forget_transaction(s: &mut Session) {
    s.slot::<SessionOrigin>().transaction = TransactionOrigin::default();
    s.slot::<commit_ts::Origin>().0 = 0;
}

/// Leaves an origin for others.
fn leave(s: &mut Session, id: Oid) -> SqlResult<()> {
    let own = own(s)?;
    origins(s, &mut |all| {
        all.retain_mut(|o| o.id != id || o.left_by(own, 0));
        Ok(())
    })?;
    s.slot::<SessionOrigin>().taken = None;
    Ok(())
}

fn session_reset(s: &mut Session, _: &mut FnCall<'_>) -> Value {
    check(s, true)?;
    let id = taken(s)?;
    sweep::<Origin>(s)?;
    let own = own(s)?;
    origins(s, &mut |all| {
        if !all.iter().any(|o| o.id == id && o.pid == own && o.users.len() > 1) {
            return Ok(());
        }
        let text = format!(
            "cannot reset replication origin with ID {id} because it is still in use by other processes"
        );
        Err(not_now(text)
            .detail(
                "This session is the first process for this replication origin, and other processes are \
                 currently sharing it.",
            )
            .hint("Reset the replication origin in all other processes before retrying."))
    })?;
    leave(s, id)?;
    *s.slot::<SessionOrigin>() = SessionOrigin::default();
    s.slot::<commit_ts::Origin>().0 = 0;
    Ok(Some(void()))
}

/// Leaves what the session took when it ends.
pub(crate) fn end_session(s: &mut Session) -> SqlResult<()> {
    match s.slot::<SessionOrigin>().taken {
        Some(id) => leave(s, id),
        None => Ok(()),
    }
}

/// The number of an origin as the commits write it.
fn number(id: Oid) -> SqlResult<u16> {
    u16::try_from(id.0).map_err(|_| SqlError::internal(format!("origin {id} out of its limits")))
}

/// What a transaction leaves of the origin of the session when it commits: how far it was replayed.
pub(crate) fn before_commit(s: &mut Session) -> SqlResult<()> {
    let id = Oid(u32::from(s.slot::<commit_ts::Origin>().0));
    if id == Oid::INVALID || id == DO_NOT_REPLICATE || !has_written(s)? {
        return Ok(());
    }
    let to = s.slot::<SessionOrigin>().transaction.at.max(node::progress(s, id)?.0);
    commit_progress(s, id, to)
}

fn status(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    check(s, false)?;
    let all = node::all::<Origin>(s)?;
    let mut out = Vec::with_capacity(all.len());
    for of in all {
        let row = s.lookup(CacheId::Replorigident, &[of.id.into()])?;
        let (remote, local) = node::progress(s, of.id)?;
        let name = row.map(|r| PgReplicationOrigin::of(&r)).transpose()?;
        out.push(Row(vec![
            Some(of.id.into()),
            name.map(|n| Datum::from(n.roname)),
            Some(lsn(remote)),
            Some(lsn(local)),
        ]));
    }
    rows(call, out)
}
