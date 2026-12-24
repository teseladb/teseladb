//! Translated from access/transam/xlogfuncs.c of the reference (see NOTICE), with what do_pg_backup_start of xlog.c checks:
//! the positions of the log, the recovery and the backups.

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Datum, FnCall, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_types::numeric::Numeric;

use crate::node::{Log, Lsn, Node, Pause, Recovery, lsn, node, some_lsn, some_time};
use crate::{Value, not_now, record, sees_all, void};

/// The most bytes of the name of a restore point, and one more.
const MAX_NAME: usize = 64;
/// The most bytes of the label of a backup.
const MAX_LABEL: usize = 1024;
const NOT_WHILE_RECOVERING: &str = "WAL control functions cannot be executed during recovery.";

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_backup_start", backup_start),
    ("pg_backup_stop", backup_stop),
    ("pg_switch_wal", |s, _| {
        let of = primary(s, NOT_WHILE_RECOVERING)?;
        of.switch_log(s).map(|at| Some(lsn(at)))
    }),
    ("pg_log_standby_snapshot", standby_snapshot),
    ("pg_create_restore_point", restore_point),
    ("pg_current_wal_lsn", |s, _| current(s, |log| log.write)),
    ("pg_current_wal_insert_lsn", |s, _| current(s, |log| log.insert)),
    ("pg_current_wal_flush_lsn", |s, _| current(s, |log| log.flush)),
    ("pg_last_wal_receive_lsn", |s, _| Ok(some_lsn(node(s)?.received()))),
    ("pg_last_wal_replay_lsn", |s, _| {
        Ok(node(s)?.recovery().and_then(|r| some_lsn(r.replayed_end)))
    }),
    ("pg_walfile_name_offset", file_name_offset),
    ("pg_walfile_name", |s, call| {
        let of = primary(s, "pg_walfile_name() cannot be executed during recovery.")?;
        Ok(Some(file_name(&of.log(), call.arg_i64(0)? as Lsn).into()))
    }),
    ("pg_split_walfile_name", split_file_name),
    ("pg_wal_replay_pause", |s, _| pause(s, "pg_wal_replay_pause", true)),
    ("pg_wal_replay_resume", |s, _| pause(s, "pg_wal_replay_resume", false)),
    ("pg_is_wal_replay_paused", |s, _| Ok(Some((recovering(s)?.pause != Pause::Running).into()))),
    ("pg_get_wal_replay_pause_state", |s, _| Ok(Some(pause_name(recovering(s)?.pause).into()))),
    ("pg_last_xact_replay_timestamp", |s, _| {
        Ok(node(s)?.recovery().and_then(|r| some_time(r.last_transaction)))
    }),
    ("pg_is_in_recovery", |s, _| Ok(Some(node(s)?.recovery().is_some().into()))),
    ("pg_wal_lsn_diff", |_, call| {
        let (a, b) = (call.arg_i64(0)? as Lsn, call.arg_i64(1)? as Lsn);
        let far = teseladb_rel_types::numeric::sub(&Numeric::from(a), &Numeric::from(b))?;
        Ok(Some(Datum::from(far)))
    }),
    ("pg_promote", promote),
    ("pg_stat_get_recovery", stat_recovery),
];

/// The node, if it follows no other.
fn primary(s: &mut Session, hint: &str) -> SqlResult<std::rc::Rc<dyn Node>> {
    let of = node(s)?;
    if of.recovery().is_some() {
        return Err(not_now("recovery is in progress").hint(hint));
    }
    Ok(of)
}

/// What a node that follows another knows of it.
fn recovering(s: &mut Session) -> SqlResult<Recovery> {
    node(s)?.recovery().ok_or_else(|| {
        not_now("recovery is not in progress")
            .hint("Recovery control functions can only be executed during recovery.")
    })
}

fn current(s: &mut Session, of: fn(Log) -> Lsn) -> Value {
    Ok(Some(lsn(of(primary(s, NOT_WHILE_RECOVERING)?.log()))))
}

/// Whether the log has what a standby or a backup needs.
fn keeps_enough(s: &Session) -> bool {
    s.guc.get("wal_level") != Some("minimal")
}

fn not_enough(text: &str) -> SqlError {
    not_now(text).hint("\"wal_level\" must be set to \"replica\" or \"logical\" at server start.")
}

/// Whether the session has a backup under way.
#[derive(Default)]
struct Backing(bool);

fn backup_start(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let (label, fast) = (call.arg_str(0)?, call.arg_bool(1)?);
    if s.slot::<Backing>().0 {
        return Err(not_now("a backup is already in progress in this session"));
    }
    let of = node(s)?;
    if of.recovery().is_none() && !keeps_enough(s) {
        return Err(not_enough("WAL level not sufficient for making an online backup"));
    }
    if label.len() > MAX_LABEL {
        let text = format!("backup label too long (max {MAX_LABEL} bytes)");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    let start = of.start_backup(s, label, fast)?;
    s.slot::<Backing>().0 = true;
    Ok(Some(lsn(start)))
}

fn backup_stop(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let wait = call.arg_bool(0)?;
    if !s.slot::<Backing>().0 {
        return Err(not_now("backup is not in progress").hint("Did you call pg_backup_start()?"));
    }
    let done = node(s)?.stop_backup(s, wait)?;
    s.slot::<Backing>().0 = false;
    let values = vec![Some(lsn(done.stop)), Some(done.label.into()), Some(done.tablespaces.into())];
    record(s, call, values)
}

fn standby_snapshot(s: &mut Session, _: &mut FnCall<'_>) -> Value {
    let of = primary(s, "pg_log_standby_snapshot() cannot be executed during recovery.")?;
    if !keeps_enough(s) {
        return Err(not_now(
            "pg_log_standby_snapshot() can only be used if \"wal_level\" >= \"replica\"",
        ));
    }
    of.standby_snapshot(s).map(|at| Some(lsn(at)))
}

fn restore_point(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let of = primary(s, NOT_WHILE_RECOVERING)?;
    if !keeps_enough(s) {
        return Err(not_enough("WAL level not sufficient for creating a restore point"));
    }
    let name = call.arg_str(0)?;
    if name.len() >= MAX_NAME {
        let most = MAX_NAME - 1;
        let text = format!("value too long for restore point (maximum {most} characters)");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    of.restore_point(s, name).map(|at| Some(lsn(at)))
}

/// The files of the log that one half of a position numbers.
fn files_by_half(segment: u64) -> u64 {
    (1 << 32) / segment
}

/// The name of the file with a position.
pub(crate) fn file_name(log: &Log, at: Lsn) -> String {
    let (file, by_half) = (at / log.segment, files_by_half(log.segment));
    format!("{:08X}{:08X}{:08X}", log.timeline, file / by_half, file % by_half)
}

fn file_name_offset(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let of = primary(s, "pg_walfile_name_offset() cannot be executed during recovery.")?;
    let (log, at) = (of.log(), call.arg_i64(0)? as Lsn);
    let offset = Datum::Int4((at % log.segment) as i32);
    record(s, call, vec![Some(file_name(&log, at).into()), Some(offset)])
}

fn split_file_name(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    const LENGTH: usize = 24;
    let name = call.arg_str(0)?;
    let part = |from: usize| u64::from_str_radix(&name[from..from + LENGTH / 3], 16).unwrap_or(0);
    if name.len() != LENGTH || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
        let text = format!("invalid WAL file name \"{name}\"");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
    }
    let by_half = files_by_half(node(s)?.log().segment);
    let file = Numeric::from(part(8) * by_half + part(16));
    record(s, call, vec![Some(Datum::from(file)), Some(Datum::Int8(part(0) as i64))])
}

fn pause(s: &mut Session, function: &str, pause: bool) -> Value {
    if recovering(s)?.promoted {
        let hint = format!("{function}() cannot be executed after promotion is triggered.");
        return Err(not_now("standby promotion is ongoing").hint(hint));
    }
    node(s)?.pause_recovery(s, pause)?;
    Ok(Some(void()))
}

fn pause_name(state: Pause) -> &'static str {
    match state {
        Pause::Running => "not paused",
        Pause::Requested => "pause requested",
        Pause::Paused => "paused",
    }
}

fn promote(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let (wait, seconds) = (call.arg_bool(0)?, call.arg_i32(1)?);
    recovering(s)?;
    if seconds <= 0 {
        let text = "\"wait_seconds\" must not be negative or zero";
        return Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, text));
    }
    let done = node(s)?.promote(s, wait.then_some(seconds))?;
    if wait && !done {
        let unit = if seconds == 1 { "second" } else { "seconds" };
        let text = format!("server did not promote within {seconds} {unit}");
        s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
        return Ok(Some(false.into()));
    }
    Ok(Some(true.into()))
}

/// Null outside a recovery and for who may not see what others do.
fn stat_recovery(s: &mut Session, call: &mut FnCall<'_>) -> Value {
    let Some(r) = node(s)?.recovery() else { return Ok(None) };
    if !sees_all(s)? {
        return Ok(None);
    }
    let timeline = |at: Lsn, of: u32| (at != 0).then_some(Datum::Int4(of as i32));
    let values = vec![
        Some(r.promoted.into()),
        some_lsn(r.replayed_read),
        some_lsn(r.replayed_end),
        timeline(r.replayed_end, r.replayed_timeline),
        some_lsn(r.replay_end),
        timeline(r.replay_end, r.replay_timeline),
        some_time(r.last_transaction),
        some_time(r.chunk_start),
        Some(pause_name(r.pause).into()),
    ];
    record(s, call, values)
}

#[cfg(test)]
mod tests;
