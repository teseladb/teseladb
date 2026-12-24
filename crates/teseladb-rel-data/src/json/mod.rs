//! The types `json` and `jsonb`. Translated from common/jsonapi.c, utils/adt/json.c, jsonfuncs.c, jsonb.c, jsonb_util.c,
//! jsonb_op.c, jsonbsubs.c, jsonpath.c and jsonpath_exec.c of the reference (see NOTICE).

pub mod agg;
pub mod category;
pub mod get;
mod gin;
pub mod jsonb;
pub mod lexer;
pub mod parse;
pub mod path;
pub mod populate;
pub mod record;
mod sqljson;
#[cfg(test)]
mod tests;
pub mod text;
pub mod unique;
pub mod values;
pub mod write;

use teseladb_rel_core::FnTable;

/// Adds the functions of `json` and `jsonb`.
pub fn register(table: &mut FnTable) {
    text::register(table);
    get::register(table);
    agg::register(table);
    record::register(table);
    jsonb::register(table);
    path::register(table);
    sqljson::register(table);
    gin::register(table);
}
