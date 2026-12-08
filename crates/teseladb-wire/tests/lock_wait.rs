//! F012: a wait for the lock of the node's sessions of 50 ms or more is noted, with where the waiter asked for it and
//! where the lock was taken before: such a wait blocks a shard in the kernel, where the stall detector sees nothing.

use std::sync::Mutex;
use std::time::Duration;

use teseladb_wire::commands::lock_wait::{self, LockWait, NOTE_FROM_MS};
use teseladb_wire::commands::{Shared, lock};

static NOTED: Mutex<Vec<LockWait>> = Mutex::new(Vec::new());

fn note(wait: LockWait) {
    NOTED.lock().unwrap().push(wait);
}

/// The process's monotonic clock in milliseconds, which the node gives the crate as the test does.
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(std::time::Instant::now).elapsed().as_millis())
        .unwrap_or(u64::MAX)
}

#[test]
fn a_long_wait_for_the_lock_of_the_sessions_is_noted_with_its_waiter_and_holder() {
    assert!(lock_wait::set(note, now_ms));
    let shared = Shared::default();
    // A short hold is not noted.
    drop(lock(&shared));
    drop(lock(&shared));
    assert!(NOTED.lock().unwrap().is_empty());
    let hold = Duration::from_millis(3 * NOTE_FROM_MS);
    let shared = &shared;
    std::thread::scope(|s| {
        let (taken_tx, taken_rx) = std::sync::mpsc::channel();
        let holder = s.spawn(move || {
            let guard = lock(shared);
            taken_tx.send(()).unwrap();
            std::thread::sleep(hold);
            drop(guard);
        });
        taken_rx.recv().unwrap();
        drop(lock(shared));
        holder.join().unwrap();
    });
    let noted = NOTED.lock().unwrap().clone();
    assert_eq!(noted.len(), 1, "{noted:?}");
    let wait = noted[0];
    assert!(wait.waited_ms >= NOTE_FROM_MS, "{wait:?}");
    assert_eq!(wait.waiter.file(), file!());
    assert_eq!(wait.holder.map(|h| h.file()), Some(file!()), "the holder's call site");
    assert!(wait.holder.unwrap().line() < wait.waiter.line(), "{wait:?}");
}
