// Origin: 41a78737fd6a8387e0386773859c2d290a6ccd048926f4954d592f92d112d03d
// Origin: 2dc04a892f3a4013299904f52a8b61c16d341aa922a4949c960a79771d89cbb8
//! The family `nn`: its schemas and the inference functions of its operators.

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
