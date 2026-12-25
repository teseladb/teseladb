//! The slots that are of no use any more: what they need of the history of the tables is not kept, or nobody used them for
//! too long. Translated from `InvalidateObsoleteReplicationSlots` of replication/slot.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};

use super::{Invalidation, Slot, sweep};
use crate::channel::Stop;
use crate::logical::{Lsn, history, node, shown};
use crate::node::{Ask, peers};

const TIMEOUT: &str = "idle_replication_slot_timeout";
const SECOND: i64 = 1_000_000;

/// The moment at which the slots are looked at.
struct Moment {
    /// The places whose changes are not kept.
    lost: Vec<Lsn>,
    now: i64,
    /// How long a slot can be idle, in seconds; 0 for ever.
    timeout: i64,
}

impl Moment {
    /// Why a slot is of no use, if it is so: `DetermineSlotInvalidationCause`.
    fn cause(&self, slot: &Slot) -> Option<Invalidation> {
        if slot.invalidated.is_some() || slot.restart == 0 {
            return None;
        }
        if self.lost.contains(&slot.restart) {
            return Some(Invalidation::WalRemoved);
        }
        let idle = self.timeout != 0
            && slot.inactive_since > 0
            && self.now - slot.inactive_since >= self.timeout * SECOND;
        idle.then_some(Invalidation::IdleTimeout)
    }

    /// `ReportSlotInvalidation`.
    fn report(&self, s: &mut Session, slot: &Slot, why: Invalidation) {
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
    let slots = node::all::<Slot>(s)?;
    let lost = history::lost(&*node::shared(s)?, &slots)?;
    let moment = Moment { lost, now: s.env().now(), timeout: s.guc.int(TIMEOUT, 0) };
    if slots.iter().all(|slot| moment.cause(slot).is_none()) {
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
    use super::*;

    #[test]
    fn a_slot_is_of_use_while_its_history_is_kept_and_it_is_used() {
        let (lost, fresh) = (5, 9);
        let moment = Moment { lost: vec![1, lost], now: 100 * SECOND, timeout: 60 };
        let slot = |restart, inactive_since| Slot { restart, inactive_since, ..Slot::default() };
        assert_eq!(moment.cause(&slot(fresh, 0)), None);
        assert_eq!(moment.cause(&slot(fresh, 41 * SECOND)), None);
        assert_eq!(moment.cause(&slot(fresh, 40 * SECOND)), Some(Invalidation::IdleTimeout));
        let forever = Moment { timeout: 0, lost: Vec::new(), ..moment };
        assert_eq!(forever.cause(&slot(fresh, 1)), None);
        assert_eq!(moment.cause(&slot(lost, 0)), Some(Invalidation::WalRemoved));
        // One that needs nothing, and one that was marked before.
        assert_eq!(moment.cause(&slot(0, 1)), None);
        let marked = Slot { invalidated: Some(Invalidation::IdleTimeout), ..slot(1, 1) };
        assert_eq!(moment.cause(&marked), None);
    }
}
