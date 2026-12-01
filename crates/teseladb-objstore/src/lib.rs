//! The client of the object store of the cold tier (025 FR-063): the archive URL, the
//! operations of the store's API as signed requests and readers of their replies, calls that
//! retry, and uploads in parts. A state machine like the node's other outgoing clients (013):
//! the connection, its TLS and the clock are the caller's (`teseladb-io` through the server),
//! so nothing here opens a socket or a file or reads the time (025 FR-006).
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod client;
pub mod local;
pub mod multipart;
pub mod retry;
pub mod url;
mod xml;
