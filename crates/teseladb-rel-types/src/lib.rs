//! The scalar types and their functions (029), translated from the reference file by file. Each function is registered by
//! the name its row of `pg_proc` has in `prosrc`.
#![forbid(unsafe_code)]

pub mod bit;
pub mod bytea;
pub mod case;
pub mod collation;
pub mod date;
pub mod datetime;
pub mod encode;
pub mod encoding;
pub mod float;
pub mod format;
pub mod generated;
pub mod geo;
pub mod hash;
pub mod ids;
pub mod inet;
pub mod input;
pub mod int;
pub mod interval;
pub mod like;
pub mod macaddr;
mod misc;
pub mod money;
pub mod name;
pub mod numeric;
pub mod numutils;
mod pseudo;
pub mod random;
pub mod regex;
pub mod regexp_fns;
pub mod sampling;
pub mod search;
mod size;
pub mod support;
pub mod text;
pub mod time;
pub mod timestamp;
pub mod to_char;
pub mod unicode;
pub mod uuid;
mod value_size;
pub mod varchar;
pub mod vector;
pub mod wire;

use teseladb_rel_core::collate::SortKeys;
use teseladb_rel_core::{FnTable, Session};

/// Leaves in a new session what other crates ask this one for: the keys of the texts in the indexes.
pub fn prepare(session: &mut Session) {
    *session.slot::<SortKeys>() = SortKeys(collation::index_key);
}

/// Registers every function of this crate.
pub fn register(table: &mut FnTable) {
    hash::register(table);
    ids::register(table);
    int::register(table);
    numeric::register(table);
    float::register(table);
    random::register(table);
    text::register(table);
    value_size::register(table);
    search::register(table);
    format::register(table);
    varchar::register(table);
    name::register(table);
    bytea::register(table);
    encode::register(table);
    like::register(table);
    regexp_fns::register(table);
    geo::register(table);
    case::register(table);
    unicode::functions::register(table);
    encoding::register(table);
    uuid::register(table);
    pseudo::register(table);
    input::register(table);
    misc::register(table);
    size::register(table);
    inet::register(table);
    macaddr::register(table);
    bit::register(table);
    money::register(table);
    datetime::register(table);
    date::register(table);
    time::register(table);
    timestamp::register(table);
    interval::register(table);
    to_char::register(table);
}
