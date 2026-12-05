// Origin: 86383cc928eab59defbf9ab83418b8ce3aa404a984a661e7763c2794181b1a09
// Origin: 368b57cba3eb288812985186f6f074041cf2c3916c7baaec530bff96c84a171a
//! The family `logical`: its schemas and the inference functions of its operators.

mod schemas;

use crate::schema::Registered;
use crate::shape::{DataPropagationFn, InferenceFn};

/// The family's schemas with their functions.
pub(crate) fn all() -> Vec<Registered> {
    schemas::SCHEMAS
        .iter()
        .map(|schema| Registered {
            schema,
            inference: inference(schema.name, schema.since_version),
            data_propagation: data_propagation(schema.name, schema.since_version),
        })
        .collect()
}

fn inference(_name: &str, _since: i64) -> Option<InferenceFn> {
    None
}

fn data_propagation(_name: &str, _since: i64) -> Option<DataPropagationFn> {
    None
}
