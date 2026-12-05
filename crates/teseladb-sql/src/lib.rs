//! The SQL layer of the node (025): the tables a statement names over the catalogue of the cluster, their schemas
//! and how they are found, and the types documents become.
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod archive;
pub mod catalog;
pub mod cursor;
pub mod explain;
pub mod infer;
pub mod introspection;
pub mod planning;
pub mod schema;
pub mod session;
pub mod source;
pub mod statement;
pub mod table_chunks;
pub mod table_search;
pub mod types;
pub mod vars;
