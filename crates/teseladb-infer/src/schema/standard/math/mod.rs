// Origin: 3961403d1677947644259f534e9a4df21a88e5d60f55ae7aed7a047ba9eb1902
// Origin: a6398f44097df8e45a25ed18cae1c98cd4202a52fdf781118a96715bdc10c491
//! The family `math`: its schemas and the inference functions of its operators.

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
