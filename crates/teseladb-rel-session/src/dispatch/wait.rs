//! Translated from commands/wait.c and access/transam/xlogwait.c of the reference (see NOTICE): `WAIT`, which goes on once
//! the log is at a place. No node follows another by its files, so only what is written here can be waited for.

use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_ddl::define;
use teseladb_rel_nodes::WaitStmt;
use teseladb_rel_nodes::pipeline::Dest;
use teseladb_rel_types::ids::parse_lsn;

use super::utility::text_column;
use crate::guc::table::Unit;
use crate::guc::units::parse_int;
use crate::logical::{Lsn, node, shown};
use crate::txn::keeps_snapshot;

/// How long to sleep between two looks at the log, in microseconds.
const LOOK: i64 = 10_000;
const MILLI: i64 = 1_000;

/// What is waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// A place in a node that follows another, by the name of the mode.
    Standby(&'static str),
    /// A place in the log of this one.
    Primary,
}

const MODES: [(&str, Mode); 4] = [
    ("standby_replay", Mode::Standby("standby_replay")),
    ("standby_write", Mode::Standby("standby_write")),
    ("standby_flush", Mode::Standby("standby_flush")),
    ("primary_flush", Mode::Primary),
];

struct Options {
    mode: Mode,
    /// In milliseconds; 0 for no limit.
    timeout: i32,
    throws: bool,
}

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

fn options(s: &mut Session, stmt: &WaitStmt, text: &str) -> SqlResult<Options> {
    let mut out = Options { mode: MODES[0].1, timeout: 0, throws: true };
    let (mut mode, mut timeout, mut no_throw) = (None, None, None);
    for option in define::options(&stmt.options)? {
        let (name, at) = (define::name(option), option.location);
        match name {
            "mode" => {
                define::once(&mut mode, option, text)?;
                let given = define::string(s, option)?;
                let found = MODES.iter().find(|(name, _)| name.eq_ignore_ascii_case(&given));
                out.mode = found.map(|(_, mode)| *mode).ok_or_else(|| {
                    invalid(format!("unrecognized value for WAIT option \"{name}\": \"{given}\""))
                        .at(text, at)
                })?;
            }
            "timeout" => {
                define::once(&mut timeout, option, text)?;
                let given = define::string(s, option)?;
                out.timeout = parse_int(&given, Some(Unit::Ms)).map_err(|bad| {
                    let e = invalid(format!("invalid timeout value: \"{given}\"")).at(text, at);
                    match bad.hint() {
                        Some(hint) => e.hint(hint),
                        None => e,
                    }
                })?;
                if out.timeout < 0 {
                    return Err(invalid("timeout cannot be negative".into()).at(text, at));
                }
            }
            "no_throw" => {
                define::once(&mut no_throw, option, text)?;
                out.throws = !define::boolean(s, option)?;
            }
            _ => {
                let what = format!("option \"{name}\" not recognized");
                return Err(SqlError::new(states::SYNTAX_ERROR, what).at(text, at));
            }
        }
    }
    Ok(out)
}

/// Waits until the log is at a place, and gives the place it was at when the time was over: `WaitForLSN`.
fn wait_for(s: &mut Session, to: Lsn, timeout: i32) -> SqlResult<Option<Lsn>> {
    let end = (timeout > 0).then(|| s.env().now() + i64::from(timeout) * MILLI);
    loop {
        let at = node::end_of_log(s)?;
        if to <= at {
            return Ok(None);
        }
        s.check()?;
        let left = end.map_or(LOOK, |end| end - s.env().now());
        if left <= 0 {
            return Ok(Some(at));
        }
        s.env().sleep(left.min(LOOK).unsigned_abs())?;
    }
}

/// `WAIT FOR LSN`: `ExecWaitStmt`.
pub(super) fn wait(
    s: &mut Session,
    stmt: &WaitStmt,
    text: &str,
    top: bool,
    dest: &mut dyn Dest,
) -> SqlResult<()> {
    if !top {
        let what = "WAIT can only be executed as a top-level statement";
        return Err(SqlError::unsupported(what)
            .detail("WAIT cannot be used within a function, procedure, or DO block."));
    }
    let to = parse_lsn(stmt.lsn_literal.as_deref().unwrap_or_default())?;
    let options = options(s, stmt, text)?;
    if keeps_snapshot(s) {
        let what = "WAIT cannot be executed while the current transaction holds a snapshot";
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, what).detail(
            "This transaction runs at an isolation level higher than READ COMMITTED, so it holds a snapshot from its first query until it ends.",
        ));
    }
    let status = match options.mode {
        Mode::Standby(name) if options.throws => {
            let what = "recovery is not in progress";
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, what).hint(
                format!("Waiting for the {name} LSN can only be executed during recovery."),
            ));
        }
        Mode::Standby(_) => "not in recovery",
        Mode::Primary => match wait_for(s, to, options.timeout)? {
            None => "success",
            Some(at) if options.throws => {
                return Err(SqlError::new(
                    states::QUERY_CANCELED,
                    format!(
                        "timed out while waiting for target LSN {} to be flushed; current primary_flush LSN {}",
                        shown(to),
                        shown(at)
                    ),
                ));
            }
            Some(_) => "timeout",
        },
    };
    let desc = text_column("status").ok_or_else(|| SqlError::internal("no columns"))?;
    dest.start(s, &desc)?;
    dest.row(s, &Row(vec![Some(Datum::text(status))]))?;
    Ok(())
}
