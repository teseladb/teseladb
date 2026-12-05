// Origin: 38c8760f3bc263ef02675fd7109c9c1fd6ab20151b37d60a176d92ef7349eab3
// Origin: 0a77431f7ebc545011efeb342c0fe48f2f3080f49e70e4e111f9a46b2426b8ea
//! The family `quantization`: its schemas and the inference functions of its operators.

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
