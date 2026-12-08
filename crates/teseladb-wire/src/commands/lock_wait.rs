//! Waits for the lock of the node's sessions ([`super::lock`]) that a node notes (F012): an engine thread waits for it
//! on its shard's own OS thread, so a wait blocks the whole shard, and in the kernel, where the engine's stall detector,
//! which counts the time a task runs, sees nothing. A node whose links went silent for 500 ms with no stall over 75 ms
//! left no trace of why. A wait of [`NOTE_FROM_MS`] or more goes to the hook the process set ([`set`]), with where the
//! waiter asked for the lock and where the lock was last taken before it waited.

use std::panic::Location;
use std::sync::{Mutex, OnceLock};

/// The shortest wait for the lock that is noted, in milliseconds.
pub const NOTE_FROM_MS: u64 = 50;

/// A wait for the lock of the node's sessions of [`NOTE_FROM_MS`] or more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockWait {
    /// How long the caller waited, in milliseconds.
    pub waited_ms: u64,
    /// Where the caller asked for the lock.
    pub waiter: &'static Location<'static>,
    /// Where the lock was last taken before the caller asked for it: the holder it waited for, unless another caller
    /// took the lock in between. `None` before anyone took it.
    pub holder: Option<&'static Location<'static>>,
}

/// What a noted wait runs and the monotonic clock, in milliseconds, that times the wait, set once for the process: this
/// crate reads no clock of its own (constitution, principle II).
static HOOK: OnceLock<(Note, Clock)> = OnceLock::new();

/// What a noted wait runs.
type Note = fn(LockWait);
/// A monotonic clock in milliseconds.
type Clock = fn() -> u64;

/// Where the lock was last taken. Whoever takes the lock writes it only when nobody else is writing or reading it, so
/// that nobody waits for it: a missed write leaves an older holder.
static LAST_TAKEN: Mutex<Option<&'static Location<'static>>> = Mutex::new(None);

/// Sets what a noted wait runs and the monotonic clock in milliseconds that times it, once for the process; `false`
/// when they were already set. Until then no wait is timed.
pub fn set(hook: Note, now_ms: Clock) -> bool {
    HOOK.set((hook, now_ms)).is_ok()
}

/// The time of the clock [`set`] gave, in milliseconds; `None` before it was set.
pub(super) fn now_ms() -> Option<u64> {
    HOOK.get().map(|(_, now)| now())
}

/// Notes that the lock was taken at `at`.
pub(super) fn taken(at: &'static Location<'static>) {
    if let Ok(mut last) = LAST_TAKEN.try_lock() {
        *last = Some(at);
    }
}

/// Where the lock was last taken, if anyone took it.
pub(super) fn last_taken() -> Option<&'static Location<'static>> {
    *LAST_TAKEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs the hook for a wait of `waited_ms` at `waiter` for the lock `holder` took, when it is long enough to note.
pub(super) fn waited(
    waited_ms: u64,
    waiter: &'static Location<'static>,
    holder: Option<&'static Location<'static>>,
) {
    if waited_ms < NOTE_FROM_MS {
        return;
    }
    if let Some((hook, _)) = HOOK.get() {
        hook(LockWait { waited_ms, waiter, holder });
    }
}
