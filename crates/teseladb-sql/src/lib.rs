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
pub mod schema_gate;
pub mod session;
pub mod source;
pub mod statement;
pub mod table_chunks;
pub mod table_search;
pub mod types;
pub mod vars;

/// `embed(model, text [, mode])` and the models a node gives it (026 FR-056).
pub use teseladb_sqlfn::scalar::vector::embed;
/// `rerank(model, query, text)`, which scores with the models `embed` has (026 FR-087).
pub use teseladb_sqlfn::scalar::vector::rerank;
