//! The version of the binary's set of operators (026 FR-118, `contracts/graph-runtime.md`, «Operadores»).
//!
//! The set of operators the binary runs has a version, which goes up when a version of TeselaDB adds an operator, a
//! version of one or a type. Each node announces it with the executor (007 FR-027), and the descriptor of a model
//! carries the lowest version that runs it whole: [`min_operator_set`].

use super::SchemaError;
use super::registry::resolve;
use crate::model::{Graph, Model};

/// The version of the binary's set of operators.
pub const OPERATOR_SET_VERSION: u32 = 1;

/// The schemas added after the first set, by domain, name and version, with the set that added each one. A schema
/// that is not here came with the first set.
const ADDED: &[(&str, &str, i64, u32)] = &[];

fn added_in(domain: &str, name: &str, since: i64) -> u32 {
    ADDED
        .iter()
        .find(|(d, n, v, _)| *d == domain && *n == name && *v == since)
        .map_or(1, |&(_, _, _, set)| set)
}

/// The lowest version of the set of operators that runs every node of a model, subgraphs included.
///
/// # Errors
///
/// [`SchemaError::NotFound`] for a node whose operator is out of scope.
pub fn min_operator_set(model: &Model) -> Result<u32, SchemaError> {
    graph_set(&model.graph)
}

fn graph_set(graph: &Graph) -> Result<u32, SchemaError> {
    let mut set = 1;
    for node in &graph.nodes {
        let r = resolve(node)?;
        set = set.max(added_in(r.schema.domain, r.schema.name, r.schema.since_version));
        for g in node.subgraphs() {
            set = set.max(graph_set(g)?);
        }
    }
    Ok(set)
}
