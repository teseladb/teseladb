//! The slots that are of no use any more: what they need of the history of the tables is not kept, or nobody used them for
//! too long. Translated from `InvalidateObsoleteReplicationSlots` of replication/slot.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};

use super::{Invalidation, Slot, sweep};
use crate::channel::Stop;
use crate::logical::{node, shown};
use crate::node::{Ask, peers};

const TIMEOUT: &str = "idle_replication_slot_timeout";
const SECOND: i64 = 1_000_000;

/// The moment at which the slots are looked at.
#[derive(Clone, Copy)]
struct Moment {
    /// The end of the log.
    log: teseladb_hlc::Hlc,
    now: i64,
    /// How long a slot can be idle, in seconds; 0 for ever.
    timeout: i64,
}

impl Moment {
    /// Why a slot is of no use, if it is so: `DetermineSlotInvalidationCause`.
    fn cause(self, slot: &Slot) -> Option<Invalidation> {
        if slot.invalidated.is_some() || slot.restart == 0 {
            return None;
        }
        if !node::has_history(self.log, slot.restart) {
            return Some(Invalidation::WalRemoved);
        }
        let idle = self.timeout != 0
            && slot.inactive_since > 0
            && self.now - slot.inactive_since >= self.timeout * SECOND;
        idle.then_some(Invalidation::IdleTimeout)
    }

    /// `ReportSlotInvalidation`.
    fn report(self, s: &mut Session, slot: &Slot, why: Invalidation) {
        let text = match slot.active {
            0 => format!("invalidating obsolete replication slot \"{}\"", slot.name),
            by => format!("terminating process {by} to release replication slot \"{}\"", slot.name),
        };
        let e = SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text);
        s.notice(match why {
            Invalidation::WalRemoved => e.detail(format!(
                "The slot's restart_lsn {} is before the history of the tables that is kept.",
                shown(slot.restart)
            )),
            Invalidation::IdleTimeout => e
                .detail(format!(
                    "The slot's idle time of {}s exceeds the configured \"{TIMEOUT}\" duration of {}s.",
                    (self.now - slot.inactive_since) / SECOND,
                    self.timeout
                ))
                .hint(format!("You might need to increase \"{TIMEOUT}\".")),
        });
    }
}

/// Marks the slots that are of no use, and ends the sessions that have one of them: it is marked the next time.
///
/// # Errors
///
/// The slots cannot be read or written.
pub fn invalidate(s: &mut Session) -> SqlResult<()> {
    sweep::<Slot>(s)?;
    let log = node::shared(s)?.cluster.now();
    let moment = Moment { log, now: s.env().now(), timeout: s.guc.int(TIMEOUT, 0) };
    if node::all::<Slot>(s)?.iter().all(|slot| moment.cause(slot).is_none()) {
        return Ok(());
    }
    let mut found = Vec::new();
    node::slots(s, &mut |all| {
        found.clear();
        for slot in all.iter_mut() {
            let Some(why) = moment.cause(slot) else { continue };
            found.push((slot.clone(), why));
            if slot.active == 0 {
                slot.invalidated = Some(why);
                if why == Invalidation::WalRemoved {
                    slot.restart = 0;
                }
            }
        }
        Ok(())
    })?;
    for (slot, why) in found {
        moment.report(s, &slot, why);
        if slot.active != 0 {
            peers(s)?.ask(&Ask::Stop(slot.active, Stop::Terminate))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_hlc::Hlc;

    use super::*;
    use crate::logical::position;

    const DAY_MS: u64 = 86_400_000;

    #[test]
    fn a_slot_is_of_use_while_its_history_is_kept_and_it_is_used() {
        let log = Hlc { physical: 10 * DAY_MS, logical: 0 };
        let moment = Moment { log, now: 100 * SECOND, timeout: 60 };
        let at = |ms: u64| position(Hlc { physical: ms, logical: 0 });
        let slot = |restart, inactive_since| Slot { restart, inactive_since, ..Slot::default() };
        let fresh = at(10 * DAY_MS - 1_000);
        assert_eq!(moment.cause(&slot(fresh, 0)), None);
        assert_eq!(moment.cause(&slot(fresh, 41 * SECOND)), None);
        assert_eq!(moment.cause(&slot(fresh, 40 * SECOND)), Some(Invalidation::IdleTimeout));
        let forever = Moment { timeout: 0, ..moment };
        assert_eq!(forever.cause(&slot(fresh, 1)), None);
        assert_eq!(moment.cause(&slot(at(5 * DAY_MS), 0)), Some(Invalidation::WalRemoved));
        // One that needs nothing, and one that was marked before.
        assert_eq!(moment.cause(&slot(0, 1)), None);
        let marked = Slot { invalidated: Some(Invalidation::IdleTimeout), ..slot(at(1), 1) };
        assert_eq!(moment.cause(&marked), None);
    }
}
