// Origin: e8d20eefed4f713a10d98ffd55cd86f9d5f5b47d6a74ad901ded67da3fe1b4e5
// Origin: acf91bffeaf2231f6f0640e583abf137f5db9a36214393ac7be1e87f62b78896
//! The family `reduction`: its schemas and the inference functions of its operators.

mod inference;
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

fn inference(name: &str, since: i64) -> Option<InferenceFn> {
    inference::inference(name, since)
}

fn data_propagation(name: &str, since: i64) -> Option<DataPropagationFn> {
    inference::data_propagation(name, since)
}
