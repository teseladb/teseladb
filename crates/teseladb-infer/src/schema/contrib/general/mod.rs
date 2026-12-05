// Origin: 85441fbd74ca613b9b22c7d0915663a3436c2a13b9200e5c8ceb1c68bd0ffcf1
// Origin: 08b03b86c5429759ad7c6453423f41fe206b9cfad88c07e5fa0cc148cc9a0e72
// Origin: 20050ce0bf1f8bdfa06b99cc24dd32856d4d2af9f6d7aad3cf5ddbd68d40974c
// Origin: 1d6fa39cfbd6e518e81ddc9ae275aacad3b77fb36f4b7f9deb8fe7a22345710b
// Origin: 98afcdcbd5460ad9ddac62cbecc1eeff35d6d7bd3b70c72a4c707ca35d23af3c
// Origin: 0cef75106ec554256face03082fcba6229918bca732fadc0da0f91be74872e38
//! The family `general`: its schemas and the inference functions of its operators.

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
