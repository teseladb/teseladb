// Origin: 4cf409862292fb3ed7660e34067199ab5215b30d49b3e8f8ec8678711bc8d8bb
//! The family `bert`: its schemas and the inference functions of its operators.

pub(crate) mod inference;
mod schemas;

use crate::schema::Registered;

/// The family's schemas with their functions.
pub(crate) fn all() -> Vec<Registered> {
    schemas::SCHEMAS
        .iter()
        .map(|schema| Registered {
            schema,
            inference: inference::inference(schema.name, schema.since_version),
            data_propagation: inference::data_propagation(schema.name, schema.since_version),
        })
        .collect()
}
