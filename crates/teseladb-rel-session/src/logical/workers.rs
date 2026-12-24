//! What the workers of the subscriptions tell of themselves, and how the others find, stop and wake them.

use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_txn::prepared;

use super::{Lsn, node};
use crate::channel::Stop;
use crate::node::{Activity, Ask, activity, peers};

/// How long to sleep between two looks at a worker that ends, in microseconds.
const PAUSE: u64 = 10_000;

/// What a worker does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Work {
    /// It applies the changes that come.
    #[default]
    Apply,
    /// It copies a table.
    Table(Oid),
    /// It copies the sequences.
    Sequences,
}

/// What a worker says of itself: `LogicalRepWorker`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applying {
    /// Its subscription.
    pub subscription: Oid,
    /// What it does.
    pub work: Work,
    /// The last position that came.
    pub last: Lsn,
    /// When the last message was sent, by the clock of the publisher, and when it came.
    pub sent: i64,
    /// When it came.
    pub received: i64,
    /// The last position the publisher was told of.
    pub reply: Lsn,
    /// When.
    pub replied: i64,
}

/// The workers of a subscription: `logicalrep_workers_find`.
pub(crate) fn find(s: &mut Session, id: Oid) -> SqlResult<Vec<Activity>> {
    let mut all = activity::all(&peers(s)?)?;
    all.retain(|a| a.applying.as_ref().is_some_and(|w| w.subscription == id));
    Ok(all)
}

/// Has some workers of a subscription end, and waits for it: `logicalrep_worker_stop`.
pub(crate) fn stop(s: &mut Session, id: Oid, which: impl Fn(Work) -> bool) -> SqlResult<()> {
    let peers = peers(s)?;
    let mut told = Vec::new();
    loop {
        let mut left = find(s, id)?;
        left.retain(|a| a.applying.as_ref().is_some_and(|w| which(w.work)));
        if left.is_empty() {
            return Ok(());
        }
        for worker in left.iter().map(|a| a.backend) {
            if !told.contains(&worker) {
                peers.ask(&Ask::Stop(worker, Stop::Terminate))?;
                told.push(worker);
            }
        }
        s.env().sleep(PAUSE)?;
    }
}

/// Has the workers, and who starts them, look at the subscriptions once the transaction commits. The worker of `at_once`
/// starts then even if one has just ended.
pub(crate) fn wake_at_commit(s: &mut Session, at_once: Oid) {
    let txn = s.txn();
    let wake = move |s: &mut Session, committed: bool| {
        if committed {
            peers(s)?.tell(&Ask::Subscriptions(at_once));
        }
        Ok(())
    };
    txn.after_end(s, Box::new(wake));
}

/// Forgets when the worker of a subscription started: `ApplyLauncherForgetWorkerStartTime`.
pub(crate) fn forget(s: &mut Session, id: Oid) -> SqlResult<()> {
    peers(s)?.tell(&Ask::Subscriptions(id));
    Ok(())
}

/// Whether a worker of a subscription left prepared transactions: `LookupGXactBySubid`.
pub(crate) fn has_prepared(s: &mut Session, id: Oid) -> SqlResult<bool> {
    let start = format!("pg_gid_{id}_");
    let is_its = |gid: &str| gid.strip_prefix(&start).is_some_and(|xid| xid.parse::<u32>().is_ok());
    let all = prepared::list(&node::shared(s)?.cluster)?;
    Ok(all.iter().any(|(_, p)| is_its(&p.gid)))
}
