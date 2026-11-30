//! Flight SQL (025 FR-076): the node's own codec of the messages of Flight and of Flight SQL ([`proto`],
//! [`messages`]) and its service as a state machine ([`service`]). gRPC and HTTP/2 are `teseladb-http`'s; the
//! port, TLS and the credentials of the HTTP port are the server's.

pub mod catalog;
pub mod messages;
pub mod placeholders;
pub mod proto;
pub mod service;
pub mod xdbc;
