// Origin: de215366d115e5b49fbc7ac0bbd09af19738cb05b9278469dd8a0a2537d28d6c
// Origin: aeef8ccac464c8c57112952cdd42e3cea27f69a1a36633051c74f771fa3e8b50
//! The family `quantization`: its schemas and the inference functions of its operators.

mod inference;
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
