//! A node on the engine (023): the engine of a node with one shard per core and the task that
//! drives each core's logic ([`NodeEngine`], [`CoreLogic`], FR-008, FR-009), the way other threads
//! reach a core ([`CoreSender`], FR-011), each shard's disk operations ([`disk`], FR-010, FR-012),
//! the connections between nodes (FR-015), and the pieces
//! every network service of a node builds on: TLS over the engine's connected sockets
//! ([`tls_stream`]), the work that would block a shard done off it ([`blocking`]: name
//! resolution, configuration and certificate files), and outbound connections with a deadline,
//! optionally with TLS ([`connect`]), and a conversation of requests and answers over one
//! ([`link`]). The clients' port runs on it too: its connections are tasks of the shards
//! ([`client_port`]), their commands run in engine threads ([`stacks`]) and wait for the cores'
//! answers ([`answer`], [`wait`]). Every port of the node takes its connections the same way
//! ([`accept`]).
//!
//! A deadline that passes fails the operation with an [`std::io::Error`] of kind
//! [`TimedOut`](std::io::ErrorKind::TimedOut), as the blocking clients' socket timeouts did.

#[cfg(target_os = "linux")]
use std::io;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use teseladb::engine::core::future::{ExceptionPtr, Future, make_exception_future};
#[cfg(target_os = "linux")]
use teseladb::engine::core::timed_out_error::TimedOutError;
#[cfg(target_os = "linux")]
use teseladb::engine::core::timer::{Clock, SteadyClockType, SteadyTimePoint};
#[cfg(target_os = "linux")]
use teseladb::engine::core::with_timeout::with_timeout;

#[cfg(target_os = "linux")]
pub mod accept;
pub mod answer;
#[cfg(target_os = "linux")]
pub mod block_files;
#[cfg(target_os = "linux")]
pub mod blocking;
#[cfg(target_os = "linux")]
pub mod client_port;
#[cfg(target_os = "linux")]
pub mod connect;
mod core_loop;
#[cfg(target_os = "linux")]
pub mod disk;
#[cfg(target_os = "linux")]
mod disk_port;
#[cfg(target_os = "linux")]
mod driver;
#[cfg(target_os = "linux")]
pub mod link;
#[cfg(target_os = "linux")]
mod node_engine;
pub mod options;
#[cfg(target_os = "linux")]
mod peers;
mod place;
#[cfg(target_os = "linux")]
pub(crate) mod post;
#[cfg(target_os = "linux")]
pub mod resources;
#[cfg(target_os = "linux")]
pub mod signals;
#[cfg(target_os = "linux")]
pub mod stacks;
#[cfg(target_os = "linux")]
pub mod stats;
#[cfg(target_os = "linux")]
mod stood_still;
#[cfg(target_os = "linux")]
pub mod tls_stream;
pub mod wait;
#[cfg(target_os = "linux")]
pub mod xdp_clients;

pub use core_loop::{
    BACKOFF_MAX_MS, BACKOFF_MIN_MS, CoreInput, CoreLogic, CoreReceiver, CoreSender, CoreSenders,
    LinkDown, MAX_PENDING, REST_AFTER, REST_TICK, STOOD_STILL, STOP_SETTLE_LIMIT, SendError,
    StoodStill, core_channel, core_channel_with,
};
#[cfg(target_os = "linux")]
pub use disk_port::{CoreDisk, DiskWaker};
#[cfg(target_os = "linux")]
pub use node_engine::{CoreConfig, CoreHandle, EngineLease, EnginePost, NodeEngine, lease_engine};
pub use options::{AioShare, DirectIo, EngineConfig, Placement};
#[cfg(target_os = "linux")]
pub use stats::EngineProbe;

/// The deadline `timeout` from now on the steady clock.
#[cfg(target_os = "linux")]
fn deadline(timeout: Duration) -> SteadyTimePoint {
    let nanos = i64::try_from(timeout.as_nanos()).unwrap_or(i64::MAX);
    SteadyTimePoint(SteadyClockType::now().0.saturating_add(nanos))
}

/// `f` within `timeout`. When the deadline passes first, `on_timeout` runs (to cancel what `f`
/// waits for) and the result fails with [`io::ErrorKind::TimedOut`] and the text `what`; `f`'s
/// late result is dropped.
#[cfg(target_os = "linux")]
fn within<T: 'static>(
    timeout: Duration,
    f: Future<T>,
    what: String,
    on_timeout: impl FnOnce() + 'static,
) -> Future<T> {
    with_timeout::<SteadyClockType, T>(deadline(timeout), f).handle_exception(
        move |e: ExceptionPtr| {
            if e.downcast_ref::<TimedOutError>().is_none() {
                return make_exception_future(e);
            }
            on_timeout();
            make_exception_future(ExceptionPtr::from(io::Error::new(io::ErrorKind::TimedOut, what)))
        },
    )
}
