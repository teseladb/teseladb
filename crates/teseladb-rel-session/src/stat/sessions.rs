//! Translated from the functions of utils/adt/pgstatfuncs.c of the reference (see NOTICE) that tell what the sessions do.
//! The number of a session is the same in every function: the reference has another one for its place in memory.

use teseladb_rel_catalog::acl::has_privs_of_role;
use teseladb_rel_core::ids::{pg_authid, pg_type};
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, TupleDesc, functions,
    states,
};
use teseladb_rel_data::composite::row::anonymous;

use super::Given;
use crate::node::activity::{COMMANDS, everyone, one};
use crate::node::{Activity, Encryption, Kind, State};

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_stat_get_activity", activity),
    ("pg_stat_get_progress_info", progress),
    ("pg_stat_get_backend_idset", numbers),
    ("pg_backend_pid", |s, _| Ok(Some(Datum::Int4(crate::channel::of(s)?.port().backend())))),
    ("pg_stat_get_backend_pid", |s, c| Ok(of(s, c)?.map(|a| Datum::Int4(a.backend)))),
    ("pg_stat_get_backend_dbid", |s, c| Ok(of(s, c)?.map(|a| Datum::Oid(a.database)))),
    ("pg_stat_get_backend_userid", |s, c| Ok(of(s, c)?.map(|a| Datum::Oid(a.user)))),
    ("pg_stat_get_backend_subxact", subtransactions),
    ("pg_stat_get_backend_activity", query),
    ("pg_stat_get_backend_wait_event_type", |s, c| wait(s, c, |(kind, _)| kind)),
    ("pg_stat_get_backend_wait_event", |s, c| wait(s, c, |(_, name)| name)),
    ("pg_stat_get_backend_activity_start", |s, c| moment(s, c, |a| a.statement)),
    ("pg_stat_get_backend_xact_start", |s, c| moment(s, c, |a| a.transaction)),
    ("pg_stat_get_backend_start", |s, c| moment(s, c, |a| a.started)),
    ("pg_stat_get_backend_client_addr", address),
    ("pg_stat_get_backend_client_port", |s, c| {
        let port = |a: Activity| a.address.map(|at| Datum::Int4(i32::from(at.port())));
        Ok(allowed(s, c)?.and_then(port))
    }),
    ("pg_stat_get_db_numbackends", connected),
];

const HIDDEN: &str = "<insufficient privilege>";
const MISSING: &str = "<backend information not available>";
/// The columns of `pg_stat_get_activity`.
const COLUMNS: usize = 31;

/// Whether the user can see what a session of a role does.
pub(crate) fn can_see(s: &mut Session, role: Oid) -> SqlResult<bool> {
    let user = s.user;
    let readers = Oid(pg_authid::ROLE_PG_READ_ALL_STATS as u32);
    Ok(has_privs_of_role(s, user, readers)?
        || (role.is_valid() && has_privs_of_role(s, user, role)?))
}

fn of(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Option<Activity>> {
    one(s, call.arg_i32(0)?)
}

/// The session, if the user can see what it does.
fn allowed(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Option<Activity>> {
    let Some(a) = of(s, call)? else { return Ok(None) };
    Ok(can_see(s, a.user)?.then_some(a))
}

fn at(moment: i64) -> Option<Datum> {
    (moment != 0).then_some(Datum::Int8(moment))
}

fn moment(s: &mut Session, call: &FnCall<'_>, of: fn(&Activity) -> i64) -> Given {
    Ok(allowed(s, call)?.and_then(|a| at(of(&a))))
}

/// What a session waits for. One that waits for its client does not say it.
fn waits_for(a: &Activity) -> Option<(String, String)> {
    let idle =
        matches!(a.state, State::Idle | State::IdleInTransaction | State::IdleInTransactionAborted);
    a.wait.clone().or_else(|| idle.then(|| ("Client".to_owned(), "ClientRead".to_owned())))
}

fn wait(s: &mut Session, call: &FnCall<'_>, part: fn((String, String)) -> String) -> Given {
    let Some(a) = of(s, call)? else { return Ok(Some(Datum::text(MISSING))) };
    if !can_see(s, a.user)? {
        return Ok(Some(Datum::text(HIDDEN)));
    }
    Ok(waits_for(&a).map(|w| Datum::text(part(w))))
}

fn query(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let text = match of(s, call)? {
        None => MISSING.to_owned(),
        Some(a) if !can_see(s, a.user)? => HIDDEN.to_owned(),
        Some(a) if a.query.is_empty() => "<command string not enabled>".to_owned(),
        Some(a) => a.query,
    };
    Ok(Some(Datum::text(text)))
}

fn subtransactions(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let column = |name, of| Attribute::new(name, of, -1, Oid::INVALID);
    let desc = TupleDesc::new(vec![
        column("subxact_count", pg_type::INT4OID),
        column("subxact_overflow", pg_type::BOOLOID),
    ]);
    // The parts of a transaction have its same number, so there is no list of them that can be too long.
    let row = match of(s, call)? {
        Some(_) => vec![Some(Datum::Int4(0)), Some(Datum::Bool(false))],
        None => vec![None, None],
    };
    anonymous(s, &desc, Row(row)).map(Some)
}

/// The address of a client as `inet`.
fn inet(s: &mut Session, a: &Activity) -> Given {
    let Some(address) = a.address else { return Ok(None) };
    let text = Datum::text(address.ip().to_string());
    s.call(functions::F_INET_IN, Oid::INVALID, &[Some(text)])
}

fn address(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    match allowed(s, call)? {
        Some(a) => inet(s, &a),
        None => Ok(None),
    }
}

fn connected(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let database = call.arg_oid(0)?;
    let count = everyone(s)?.iter().filter(|a| a.database == database).count();
    Ok(Some(Datum::Int4(i32::try_from(count).unwrap_or(i32::MAX))))
}

fn numbers(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let all = everyone(s)?;
    let rows = all.iter().map(|a| Row(vec![Some(Datum::Int4(a.backend))])).collect();
    call.state.set.rows = Some(rows);
    Ok(None)
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Starting => "starting",
        State::Idle => "idle",
        State::Running => "active",
        State::IdleInTransaction => "idle in transaction",
        State::FastPath => "fastpath function call",
        State::IdleInTransactionAborted => "idle in transaction (aborted)",
        State::Disabled => "disabled",
    }
}

/// The columns of the encryption, from `ssl` to `ssl_issuer_dn`.
fn encryption(s: &mut Session, of: Option<&Encryption>) -> SqlResult<Vec<Option<Datum>>> {
    let Some(x) = of else {
        let mut row = vec![None; 7];
        row[0] = Some(Datum::Bool(false));
        return Ok(row);
    };
    let text = |t: &str| (!t.is_empty()).then(|| Datum::text(t));
    let [name, serial, issuer] = &x.client;
    let serial = match text(serial) {
        None => None,
        serial => {
            let args = [serial, Some(Datum::Oid(Oid::INVALID)), Some(Datum::Int4(-1))];
            s.call(functions::F_NUMERIC_IN, Oid::INVALID, &args)?
        }
    };
    Ok(vec![
        Some(Datum::Bool(true)),
        Some(Datum::text(&x.version)),
        Some(Datum::text(&x.cipher)),
        Some(Datum::Int4(x.bits)),
        text(name),
        serial,
        text(issuer),
    ])
}

fn activity_row(s: &mut Session, a: &Activity) -> SqlResult<Row> {
    let mut row = vec![None; COLUMNS];
    let valid = |oid: Oid| oid.is_valid().then_some(Datum::Oid(oid));
    let xid = |n: u64| (n != 0).then_some(Datum::Oid(Oid(n as u32)));
    row[0] = valid(a.database);
    row[1] = Some(Datum::Int4(a.backend));
    row[2] = valid(a.user);
    row[3] = Some(Datum::text(&a.application));
    (row[15], row[16]) = (xid(a.xid), xid(a.xmin));
    if !can_see(s, a.user)? {
        row[5] = Some(Datum::text(HIDDEN));
        return Ok(Row(row));
    }
    row[4] = Some(Datum::text(state_name(a.state)));
    row[5] = Some(Datum::text(&a.query));
    if let Some((kind, name)) = waits_for(a) {
        (row[6], row[7]) = (Some(Datum::text(kind)), Some(Datum::text(name)));
    }
    row[8] = at(a.transaction).filter(|_| a.kind != Kind::Sender);
    (row[9], row[10], row[11]) = (at(a.statement), at(a.started), at(a.changed));
    row[12] = inet(s, a)?;
    row[14] = a.address.map(|address| Datum::Int4(i32::from(address.port())));
    row[17] = Some(Datum::text(a.kind.name()));
    for (place, value) in encryption(s, a.encryption.as_ref())?.into_iter().enumerate() {
        row[18 + place] = value;
    }
    for place in [25, 27, 28] {
        row[place] = Some(Datum::Bool(false));
    }
    row[29] = (a.leader != 0).then_some(Datum::Int4(a.leader));
    row[30] = (a.query_id != 0).then_some(Datum::Int8(a.query_id));
    Ok(Row(row))
}

fn activity(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let all = match call.arg_opt(0) {
        Some(backend) => one(s, backend.as_i32()?)?.into_iter().collect(),
        None => everyone(s)?.to_vec(),
    };
    let rows = all.iter().map(|a| activity_row(s, a)).collect::<SqlResult<_>>()?;
    call.state.set.rows = Some(rows);
    Ok(None)
}

fn progress(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let name = call.arg_str(0)?;
    let Some(command) = COMMANDS.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)) else {
        let message = format!("invalid command name: \"{name}\"");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    };
    let mut rows = Vec::new();
    for a in everyone(s)?.iter() {
        let Some(progress) = a.progress.as_ref().filter(|p| p.command == command.0) else {
            continue;
        };
        let mut row = vec![Some(Datum::Int4(a.backend)), Some(Datum::Oid(a.database))];
        if can_see(s, a.user)? {
            row.push(Some(Datum::Oid(progress.target)));
            row.extend(progress.values.iter().map(|n| Some(Datum::Int8(*n))));
        } else {
            row.resize(3 + progress.values.len(), None);
        }
        rows.push(Row(row));
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}
