//! The statements of SQL over HTTP (036 FR-013), without I/O.
//!
//! - [`routes`]: the route table.
//! - [`api`]: a request from its route to its answer, and what runs its statements.
//! - [`statement`]: what a session of SQL is asked and answers.
//! - [`sql`]: `POST /v1/sql` and its rows as an Arrow stream.
//! - [`cursors`]: the ids of the cursors.
//! - [`media`]: Extended JSON, BSON and Arrow by `Content-Type` and `Accept`.
//! - [`error`] and [`problem`]: the errors, and their RFC 9457 problems with their HTTP status.
//! - [`openapi`]: the OpenAPI 3.1 document of the route table.
#![cfg_attr(coverage, feature(coverage_attribute))]
#![forbid(unsafe_code)]

pub mod api;
pub mod cursors;
pub mod error;
pub mod media;
pub mod openapi;
pub mod problem;
pub mod routes;
pub mod sql;
pub mod statement;
