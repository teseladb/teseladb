//! Translated from replication/logical/logical.c of the reference (see NOTICE): what is checked before the changes of the
//! tables are given to a client.

use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use super::Lsn;
use super::node::end_of_log;
use super::slots::Slot;
use crate::guc;

const LIBRARIES: &str = "output_plugin_libraries";
const DEFAULT_LIBRARIES: &str = "pgoutput, test_decoding";
/// What writes the changes for a subscription, the only one that there is.
pub(crate) const PGOUTPUT: &str = "pgoutput";
/// What the reference uses for its own command.
const REPACK: &str = "pgrepack";

/// Whether somebody can use what is to write the changes.
pub(super) fn check_plugin(s: &Session, plugin: &str) -> SqlResult<()> {
    if plugin == REPACK {
        let text = format!("unsupported use of logical decoding plugin \"{REPACK}\"");
        let detail = "This plugin can only be used by REPACK (CONCURRENTLY).";
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, text).detail(detail));
    }
    let allowed = guc::check::split(s.guc.get(LIBRARIES).unwrap_or(DEFAULT_LIBRARIES));
    if !allowed.is_some_and(|names| names.iter().any(|name| name == plugin)) {
        let text = format!("library \"{plugin}\" may not be used as an output plugin");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).hint(format!(
            "If it is safe for all REPLICATION users to use this library as an output plugin, add it to \"{LIBRARIES}\" and reload the server configuration.",
        )));
    }
    if plugin != PGOUTPUT {
        let text = format!("could not access file \"{plugin}\": No such file or directory");
        return Err(SqlError::new(states::UNDEFINED_FILE, text));
    }
    Ok(())
}

/// What is told to whoever asks for the prepared transactions.
pub(super) fn no_two_phase() -> SqlError {
    let text = "a replication slot cannot give the prepared transactions before they are committed";
    SqlError::unsupported(text)
}

/// From where a new slot reads: the place given, or the end of what is committed now. The tables are read as they were at
/// a mark, so there is no transaction in course to wait for.
pub(super) fn start(s: &mut Session, slot: &Slot, from: Lsn) -> SqlResult<(Lsn, Lsn)> {
    check_plugin(s, &slot.plugin)?;
    if slot.two_phase {
        return Err(no_two_phase());
    }
    let from = if from == 0 { end_of_log(s)? } else { from };
    Ok((from, from))
}
