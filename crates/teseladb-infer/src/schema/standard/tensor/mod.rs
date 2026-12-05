// Origin: 416797c318ff768312171308af1b8b86888be2cd5f5826abd4e264e13e2f98cd
// Origin: 9eae0f2316fa0b82d39d889f77a32d7111e01e658d2d0d65ec8d31f09e9e3306
//! The family `tensor`: its schemas and the inference functions of its operators.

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
