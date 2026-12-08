//! The points where a long step of the indexes gives its core back (F012): linking the nodes of an HNSW graph and
//! compacting it over the nodes it keeps take seconds for a large `vectorSearch` index, and a command or the index
//! builder that runs them on a shard held its reactor that long, past the links' silence limit in a cluster. Between two
//! parts of such a step the indexes call [`point`], which runs what the process set with [`set`]: the server's engine
//! hands the shard to its other tasks there once its task quota is used up. Without it a point does nothing.

use std::sync::OnceLock;

/// What a point runs, set once for the process.
static HOOK: OnceLock<fn()> = OnceLock::new();

/// Sets what [`point`] runs, once for the process; `false` when it was already set.
pub fn set(hook: fn()) -> bool {
    HOOK.set(hook).is_ok()
}

/// A point between two parts of a long step of the indexes: runs the process's hook, if it set one.
pub fn point() {
    if let Some(hook) = HOOK.get() {
        hook();
    }
}

/// A hook that counts the points each thread passes, for the tests of the steps that call them.
#[cfg(test)]
pub(crate) mod counted {
    use std::cell::Cell;

    thread_local! {
        static POINTS: Cell<u64> = const { Cell::new(0) };
    }

    fn count() {
        POINTS.set(POINTS.get() + 1);
    }

    /// Sets the counting hook (the only one the crate's tests set) and gives this thread's points so far.
    pub(crate) fn points() -> u64 {
        let _ = super::set(count);
        POINTS.get()
    }
}
