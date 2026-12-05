// Origin: 073fd296dd53d69f462bad7a2564c5909473ee23baced79a4862ae860002baa3
// Origin: 8127a0abd4f9f909dde2a74bafefe6752380a98a4ec7573e1a8ceab12d544d6e
//! The family `rnn`: its schemas and the inference functions of its operators.

pub(crate) mod inference;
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
