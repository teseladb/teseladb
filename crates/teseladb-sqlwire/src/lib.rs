//! The protocol of the SQL sessions without I/O (036): the messages, the start and the authentication of [`rel`], for the
//! server and for its client, and the SCRAM exchange they share.
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]
#![deny(missing_docs)]

pub mod auth;
pub mod errors;
pub mod messages;
pub mod rel;
pub mod types;
