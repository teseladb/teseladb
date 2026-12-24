//! Where the messages of a SQL session run (027 FR-013, FR-015). The code of the session is written as if every service
//! answered at once: each message runs in an engine thread of the shard of its connection, with a stack of its own, and
//! a call that waits for the disk, for another node or for the client parks the thread and gives the shard to others.
//! The connection holds no thread while it waits for a message.
//!
//! The threads are of a pool of their own ([`stacks::Kind::Sessions`]), which keeps the idle ones and has a bound on what
//! their stacks take of the memory of the shard: past it a message waits for one that ends.

use std::io;
use std::time::Duration;

use teseladb::engine::core::future::{ExceptionPtr, Future};
use teseladb::engine::core::scheduling::SchedulingGroup;
use teseladb_io::engine::stacks::{self, Kind};
use teseladb_io::engine::wait;
use teseladb_rel_core::{SqlError, SqlResult};

/// The stack of a message unless `--sql-stack-size` says another.
pub const DEFAULT_STACK: usize = stacks::DEFAULT_SESSION_STACK;
/// The least and the most of `--sql-stack-size`.
pub const STACK_SIZES: (usize, usize) = (128 << 10, 64 << 20);

/// Sets the stack of the threads made from now on.
pub fn set_stack_size(bytes: usize) {
    stacks::set_stack_size_of(Kind::Sessions, bytes);
}

/// Runs a message of a session in an engine thread of this shard, and resolves with what it gives. A panic fails the
/// future and nothing else: the session it was of has to end.
pub fn run<T: 'static>(
    group: Option<SchedulingGroup>,
    message: impl FnOnce() -> T + 'static,
) -> Future<T> {
    crate::engine_jobs::run_of(Kind::Sessions, group, message)
}

/// The bytes of stack the running message has left, for `Session::check_stack`. The stack of the thread may be larger
/// than what was asked for, and the message does not use the difference.
#[must_use]
pub fn stack_left() -> usize {
    let size = stacks::stack_size_of(Kind::Sessions);
    size.saturating_sub(teseladb_sys::deep_stack::used_here().unwrap_or(0))
}

/// The bytes of stack the running message has used, for `max_stack_depth`; `None` out of an engine thread.
#[must_use]
pub fn stack_used() -> Option<usize> {
    teseladb_sys::deep_stack::used_here()
}

/// Waits for something of the engine in a message.
///
/// # Errors
///
/// What it failed with, as an error of the system.
pub fn wait<T: 'static>(future: Future<T>) -> SqlResult<T> {
    wait::get(future).map_err(|e| failed(&e))
}

/// An error of the engine told to a client.
fn failed(e: &ExceptionPtr) -> SqlError {
    let text = e
        .downcast_ref::<io::Error>()
        .map_or_else(|| e.to_string(), std::string::ToString::to_string);
    SqlError::new(teseladb_rel_core::states::SYSTEM_ERROR, text)
}

/// Waits some time in a message.
pub fn sleep(micros: u64) {
    wait::sleep(Duration::from_micros(micros));
}

/// Gives the core to others if the turn of the message is over.
pub fn turn() {
    wait::yield_if_asked();
}
