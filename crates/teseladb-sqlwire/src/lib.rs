//! The BI protocol of the native SQL (025 FR-069 to FR-072, `contracts/bi-wire.md`): the version 3 of the protocol
//! that the BI tools speak, as a state machine without I/O. The node's server gives a [`connection::Connection`] the
//! bytes it receives and sends the bytes it writes; the TLS, the socket, the clock and the random bits stay in the
//! server, and the statements run in its [`engine::Engine`].
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]
#![deny(missing_docs)]

pub mod auth;
pub mod cancel;
pub mod connection;
pub mod engine;
pub mod errors;
mod extended;
pub mod flight;
pub mod messages;
pub mod rel;
pub mod simple;
pub mod startup;
pub mod types;
