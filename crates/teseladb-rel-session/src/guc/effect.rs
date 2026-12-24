//! What changes in a session when some variables do: the hooks that assign of the reference.

use teseladb_rel_core::services::TxnModes;
use teseladb_rel_core::{Datum, Oid, Session, Severity, SqlResult, functions};

use super::check;
use super::state::{Extra, Held};
use crate::encoding::Encoding;
use crate::{channel, prepare};

/// The severity a level has by its name.
fn severity(name: &str) -> Severity {
    match name {
        "debug1" => Severity::Debug(1),
        "debug2" | "debug" => Severity::Debug(2),
        "debug3" => Severity::Debug(3),
        "debug4" => Severity::Debug(4),
        "debug5" => Severity::Debug(5),
        "log" => Severity::Log,
        "info" => Severity::Info,
        "notice" => Severity::Notice,
        "error" => Severity::Error,
        "fatal" | "panic" => Severity::Fatal,
        _ => Severity::Warning,
    }
}

/// The level of the log of the sessions, among those of the other kinds of processes.
fn log_level(value: &str) -> Severity {
    let mut level = Severity::Warning;
    for word in check::split(value).unwrap_or_default() {
        match word.split_once(':') {
            None => level = severity(&word),
            Some(("backend", own)) => return severity(own),
            Some(_) => {}
        }
    }
    level
}

/// Does what the new value of a variable asks for.
pub(super) fn assign(s: &mut Session, name: &str, held: &Held) -> SqlResult<()> {
    let value = held.value.as_deref().unwrap_or_default();
    match name {
        "client_encoding" => {
            if let (Some(encoding), Ok(channel)) = (Encoding::named(value), channel::of(s)) {
                channel.set_encoding(encoding);
            }
        }
        "client_min_messages" | "log_min_messages" => {
            let client = severity(s.guc.get("client_min_messages").unwrap_or("notice"));
            let log = log_level(s.guc.get("log_min_messages").unwrap_or("warning"));
            if let Ok(channel) = channel::of(s) {
                channel.set_levels(client, log);
            }
        }
        "session_authorization" => {
            if let Extra::Role(role) = held.extra {
                (s.session_user, s.user) = (role, role);
            }
        }
        "role" => match held.extra {
            Extra::Role(role) if role.is_valid() => s.user = role,
            _ => s.user = s.session_user,
        },
        "seed" if held.extra == Extra::Seed => {
            let seed = value.parse().unwrap_or_default();
            s.call(functions::F_SETSEED, Oid::INVALID, &[Some(Datum::Float8(seed))])?;
        }
        "plan_cache_mode" => prepare::reset_plans(s),
        _ => {}
    }
    Ok(())
}

/// Changes a mode of the transaction in course.
pub(super) fn set_mode(s: &mut Session, name: &str, value: &str) -> SqlResult<()> {
    if s.txn().depth(s) == 0 {
        return Ok(());
    }
    let mut modes = TxnModes::default();
    match name {
        "transaction_isolation" => modes.isolation = Some(check::isolation(value)),
        "transaction_read_only" => modes.read_only = Some(value == "on"),
        _ => modes.deferrable = Some(value == "on"),
    }
    s.txn().set_modes(s, modes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_has_the_level_of_the_sessions() {
        assert_eq!(log_level("warning"), Severity::Warning);
        assert_eq!(log_level("error, walwriter:debug1"), Severity::Error);
        assert_eq!(log_level("backend:debug3, error"), Severity::Debug(3));
    }
}
