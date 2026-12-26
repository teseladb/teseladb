//! What the thread of a shard did while its core stood still (012 FR-015). A core whose tick runs late sends no beats, and
//! its ranges get another leader. Whether it was computing, waiting for a processor or inside a system call, only the
//! scheduler knows, and afterwards it cannot be asked.

use teseladb_sys::host::{ThreadRun, ThreadRuns};
use teseladb_types::Nanos;

use super::core_loop::{STOOD_STILL, StoodStill};

/// The thread of a core, from tick to tick.
pub(crate) struct ThreadWatch {
    /// `None` where the kernel does not keep it: then nothing is told.
    runs: Option<ThreadRuns>,
    /// The last tick, and what the thread had run by then.
    at: Nanos,
    run: ThreadRun,
}

impl ThreadWatch {
    /// Of the calling thread, from `now` on.
    pub(crate) fn start(now: Nanos) -> ThreadWatch {
        let runs = ThreadRuns::of_this_thread().ok();
        let run = runs.as_ref().and_then(|r| r.read().ok()).unwrap_or_default();
        ThreadWatch { runs, at: now, run }
    }

    /// A tick comes at `now`, `late` after its time: what the thread did since the one before, when that is much.
    pub(crate) fn tick(&mut self, now: Nanos, late: Nanos) -> Option<StoodStill> {
        let run = self.runs.as_ref()?.read().ok()?;
        let (before, since) = (self.run, now.saturating_since(self.at));
        (self.run, self.at) = (run, now);
        let is_long = u128::from(late.0) >= STOOD_STILL.as_nanos();
        is_long.then(|| StoodStill {
            late,
            since,
            ran: Nanos(run.ran.saturating_sub(before.ran)),
            waited: Nanos(run.waited.saturating_sub(before.waited)),
        })
    }
}
