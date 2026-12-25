//! How a session says what it waits for and looks at whether the others wait for it (033 FR-007), whatever it waits for:
//! the lock of another, or that the transactions of others end (031 FR-003).

use std::cell::Cell;

use teseladb_rel_core::services::{SchemaInUse, WaitPolicy};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use crate::client::Waits;
use crate::deadlock::{Blocker, Older, SessionView, Verdict, Wait, look, look_at_once};
use crate::locks::node::NodeAsk;
use crate::locks::{Object, SHARE};
use crate::port::Cluster;
use crate::service::{Timeouts, Txns};

/// How long it waits at a time: in between it says that it goes on and looks at whether those it waits for do.
pub(crate) const SLICE_MS: u64 = 1_000;
/// The longest between two looks at whether what it waits for came, if nobody says so before.
pub(crate) const LONGEST_PAUSE_MS: u64 = 50;

/// Puts a session before another one among those who wait for an object in its range.
pub(crate) type Reorder<'a> = &'a dyn Fn(Object, u64, u64) -> SqlResult<()>;

/// Which sessions are in the way of a wait that is not for a lock.
#[derive(Clone, Copy)]
pub enum Whom<'a> {
    /// Those that meet a condition, while their transactions go on.
    Those(&'a dyn Fn(&SessionView) -> bool),
    /// Those that work at older versions of the schema than the one there is here each time.
    Older(&'a Cell<Older>),
}

impl Whom<'_> {
    fn older(self) -> Option<Older> {
        match self {
            Whom::Those(_) => None,
            Whom::Older(older) => Some(older.get()),
        }
    }

    fn picks(self, view: &SessionView) -> bool {
        match self {
            Whom::Those(meet) => meet(view),
            Whom::Older(older) => view.works_at(older.get()),
        }
    }
}

/// The wait in course.
#[derive(Debug, Default)]
pub(crate) struct Stall {
    /// What it said last.
    said: Option<Wait>,
    /// When it looked for a circle last.
    looked_ms: Option<u64>,
}

fn lock_timeout() -> SqlError {
    SqlError::new(states::LOCK_NOT_AVAILABLE, "canceling statement due to lock timeout")
}

/// Until when a wait that began at a time may last.
fn limit(now: u64, began_ms: u64, waits: Waits) -> SqlResult<u64> {
    let limit = match waits.lock_timeout_ms {
        0 => u64::MAX,
        ms => began_ms.saturating_add(ms),
    };
    if now >= limit { Err(lock_timeout()) } else { Ok(limit) }
}

impl Stall {
    /// The wait is over, whatever came of it.
    pub fn end(&mut self, cluster: &dyn Cluster) {
        if std::mem::take(self).said.is_some() {
            cluster.waiting(None);
        }
    }

    /// One more turn of a wait, at a moment: until when it may last. `reorder` changes the order in the range of who waits.
    ///
    /// # Errors
    ///
    /// It waited longer than it may, or the others wait for it.
    pub fn turn(
        &mut self,
        cluster: &dyn Cluster,
        now: u64,
        wait: Wait,
        waits: Waits,
        reorder: Reorder<'_>,
    ) -> SqlResult<u64> {
        let began = wait.since_ms;
        let limit = limit(now, began, waits)?;
        let first = self.said.is_none();
        if self.said.as_ref() != Some(&wait) {
            cluster.waiting(Some(wait.clone()));
            self.said = Some(wait.clone());
        }
        if first && waits.more {
            obey(cluster, look_at_once(cluster, &wait)?, reorder)?;
        }
        let next = match self.looked_ms {
            None => began.saturating_add(waits.deadlock_timeout_ms),
            Some(at) => at.saturating_add(SLICE_MS),
        };
        if now < next {
            return Ok(limit.min(next).min(now.saturating_add(SLICE_MS)));
        }
        self.looked_ms = Some(now);
        obey(cluster, look(cluster, &wait)?, reorder)?;
        Ok(limit.min(now.saturating_add(SLICE_MS)))
    }
}

fn obey(cluster: &dyn Cluster, verdict: Verdict, reorder: Reorder<'_>) -> SqlResult<()> {
    match verdict {
        Verdict::Wait => {}
        Verdict::Reorder(moves) => {
            for (object, first, second) in moves {
                cluster.unlock(NodeAsk::Before { object, first, second }, true);
                reorder(object, first, second)?;
            }
        }
        Verdict::Die(e) => return Err(e),
    }
    Ok(())
}

impl Txns {
    /// Waits while something is so because of some sessions, which are in its way for the detector of deadlocks and for
    /// `pg_blocking_pids`. `lock_timeout` counts as in the wait for a lock.
    ///
    /// # Errors
    ///
    /// The statement was cancelled, it waited longer than it may, or the others wait for it.
    pub fn wait_while(
        &self,
        s: &mut Session,
        by: Whom<'_>,
        still: &mut dyn FnMut(&mut Session) -> SqlResult<bool>,
    ) -> SqlResult<()> {
        s.slot::<SchemaInUse>().let_go();
        let mut stall = Stall::default();
        let done = self.while_still(s, &mut stall, by, still);
        stall.end(&**self.cluster());
        done
    }

    fn while_still(
        &self,
        s: &mut Session,
        stall: &mut Stall,
        by: Whom<'_>,
        still: &mut dyn FnMut(&mut Session) -> SqlResult<bool>,
    ) -> SqlResult<()> {
        let cluster = self.cluster();
        let waits = Timeouts::of(s).waits(WaitPolicy::Block);
        let now = |s: &mut Session| (s.env().now() / 1_000).cast_unsigned();
        let began = now(s);
        let (mut looks, mut pause) = (began, 1);
        while still(s)? {
            s.check()?;
            let at = now(s);
            limit(at, began, waits)?;
            if at >= looks {
                looks = at + SLICE_MS;
                let there = cluster.sessions()?;
                let me = cluster.session();
                let those: Vec<_> =
                    there.iter().filter(|v| v.session != me && by.picks(v)).collect();
                if let Some(first) = those.first() {
                    let object = Object::Virtual { xid: first.virtual_xid };
                    let mut on: Vec<_> =
                        those.iter().map(|v| (Blocker::Session(v.session), false)).collect();
                    on.sort_unstable();
                    let older = by.older();
                    let wait =
                        Wait { object, mode: SHARE, on, since_ms: began, dying: false, older };
                    // Nobody waits in a range for the end of a transaction.
                    stall.turn(&**cluster, at, wait, waits, &|_, _, _| Ok(()))?;
                } else {
                    stall.end(&**cluster);
                }
            }
            s.env().sleep(pause * 1_000)?;
            pause = (pause * 2).min(LONGEST_PAUSE_MS);
        }
        Ok(())
    }
}
