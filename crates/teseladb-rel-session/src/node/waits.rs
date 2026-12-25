//! The waits for what the other sessions do, not for a lock (031 FR-003, 033 FR-007): they end with a cancellation, with
//! `statement_timeout`, with `lock_timeout` or when the others wait for the one that waits.

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_txn::deadlock::SessionView;
use teseladb_rel_txn::service::Txns;

use crate::channel;
use crate::txn::Beats;

/// How long it sleeps before it looks again, in a session that is of no node.
const POLL: u64 = 10_000;

/// Waits while something is so because of the sessions that `by` picks. The time of a statement does not count while it
/// commits, so here it counts from when the wait begins.
///
/// # Errors
///
/// The statement was cancelled, its time is over, or the others wait for it.
pub(super) fn while_so(
    s: &mut Session,
    by: &dyn Fn(&SessionView) -> bool,
    still: &mut dyn FnMut(&mut Session) -> SqlResult<bool>,
) -> SqlResult<()> {
    let channel = channel::of(s).ok().filter(|c| !c.is_limited());
    if let Some(channel) = &channel {
        channel.limit_statement(s.guc.int("statement_timeout", 0) * 1_000);
    }
    let txns = match Txns::of(s) {
        Ok(txns) => Some(txns),
        Err(_) => s.slot::<Beats>().0.as_deref().cloned(),
    };
    let done = match txns {
        Some(txns) => txns.wait_while(s, by, still),
        None => alone(s, still),
    };
    if let Some(channel) = channel {
        channel.unlimit_statement();
    }
    done
}

fn alone(s: &mut Session, still: &mut dyn FnMut(&mut Session) -> SqlResult<bool>) -> SqlResult<()> {
    while still(s)? {
        s.check()?;
        s.env().sleep(POLL)?;
    }
    Ok(())
}
