//! The SQL layer of the node (025): the tables a statement names over the catalogue of the cluster, their schemas
//! and how they are found, and the types documents become.
#![forbid(unsafe_code)]

pub mod catalog;
pub mod infer;
pub mod planning;
pub mod schema;
pub mod source;
pub mod types;
