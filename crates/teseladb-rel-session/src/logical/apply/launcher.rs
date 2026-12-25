//! Translated from replication/logical/launcher.c of the reference (see NOTICE): who starts the workers of the subscriptions.

use teseladb_rel_core::{HashMap, Oid, Session, Severity, SqlError, SqlResult, states};

use crate::dispatch;
use crate::logical::slots::obsolete::invalidate;
use crate::logical::workers::{self, Job, Work};
use crate::logical::{not_now, subscription};
use crate::node::{activity, peers};

const MILLI: i64 = 1_000;
/// How long it waits when nothing wakes it.
const NAP: i64 = 180_000_000;
/// How long a node that does not start them waits to see whether it has to, when nothing wakes it.
const TURN: i64 = 5_000_000;

/// How long to wait before a worker that ended starts again, in microseconds.
pub(super) fn pause(s: &Session) -> i64 {
    s.guc.int("wal_retrieve_retry_interval", 5_000) * MILLI
}

/// Whether a subscription can have another worker that copies.
pub(super) fn has_place(s: &mut Session, id: Oid) -> SqlResult<bool> {
    let copying = |w: &workers::Applying| w.work != Work::Apply;
    let all = workers::find(s, id)?;
    let busy = all.iter().filter(|a| a.applying.as_ref().is_some_and(copying)).count();
    Ok((busy as i64) < s.guc.int("max_sync_workers_per_subscription", 2))
}

/// Starts a worker in this node, if there is a place for it: `logicalrep_worker_launch`.
pub(super) fn start(s: &mut Session, job: &Job) -> SqlResult<bool> {
    let limit = "max_active_replication_origins";
    if s.guc.int(limit, 10) == 0 {
        return Err(not_now(format!(
            "cannot start logical replication workers when \"{limit}\" is 0"
        )));
    }
    let peers = peers(s)?;
    let busy = activity::all(&peers)?.iter().filter(|a| a.applying.is_some()).count();
    let limit = "max_logical_replication_workers";
    if busy as i64 >= s.guc.int(limit, 4) {
        let text = "out of logical replication worker slots";
        let code = states::CONFIGURATION_LIMIT_EXCEEDED;
        s.notice(
            SqlError::message(Severity::Warning, code, text)
                .hint(format!("You might need to increase \"{limit}\".")),
        );
        return Ok(false);
    }
    Ok(peers.start(job))
}

/// What the one that starts the workers remembers, in the node where it is.
#[derive(Debug, Default)]
pub struct Launcher {
    /// When the worker of each subscription was last started.
    starts: HashMap<Oid, i64>,
    /// How many times it had been told to look.
    seen: u64,
    /// When it looks again though nobody tells it.
    next: i64,
}

impl Launcher {
    /// Whether there is something to look at.
    ///
    /// # Errors
    ///
    /// The session has no nodes.
    pub fn is_due(&self, s: &mut Session) -> SqlResult<bool> {
        Ok(s.env().now() >= self.next || peers(s)?.woken(self.seen).0 != self.seen)
    }

    /// Leaves the workers to another node, and forgets what this one knew of them.
    ///
    /// # Errors
    ///
    /// The session has no nodes.
    pub fn yields(&mut self, s: &mut Session) -> SqlResult<()> {
        let (seen, _) = peers(s)?.woken(self.seen);
        *self = Launcher { starts: HashMap::default(), seen, next: s.env().now() + TURN };
        Ok(())
    }

    /// Starts the workers of the subscriptions that have none: a turn of `ApplyLauncherMain`.
    ///
    /// # Errors
    ///
    /// The subscriptions cannot be read.
    pub fn look(&mut self, s: &mut Session) -> SqlResult<()> {
        let (seen, at_once) = peers(s)?.woken(self.seen);
        self.seen = seen;
        for id in at_once {
            self.starts.remove(&id);
        }
        let all = dispatch::in_transaction(s, subscription::all)?;
        self.starts.retain(|id, _| all.iter().any(|of| of.oid == *id));
        // Nobody else looks at the slots from time to time.
        invalidate(s)?;
        let (now, pause) = (s.env().now(), pause(s));
        self.next = now + NAP;
        for of in all.iter().filter(|of| of.subenabled) {
            let is_apply = |a: &crate::node::Activity| {
                a.applying.as_ref().is_some_and(|w| w.work == Work::Apply)
            };
            if workers::find(s, of.oid)?.iter().any(is_apply) {
                // It may end without telling.
                self.next = self.next.min(now + pause);
                continue;
            }
            let again = self.starts.get(&of.oid).map_or(now, |at| at + pause);
            if again > now {
                self.next = self.next.min(again);
                continue;
            }
            self.starts.insert(of.oid, now);
            self.next = self.next.min(now + pause);
            start(s, &Job::of(of, Work::Apply))?;
        }
        Ok(())
    }
}
