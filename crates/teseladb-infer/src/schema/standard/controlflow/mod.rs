// Origin: e9419be1f880243de6bd6563b1e39eb39980b7709a56b2d71d126063eed86d70
// Origin: 32aa006bb7ae0e4dbfcbf546c437f3631d14096f2ccf245e0973da03bd65550f
//! The family `controlflow`: its schemas and the inference functions of its operators.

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
