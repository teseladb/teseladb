//! Translated from test/regress/regress.c of the reference (see the NOTICE of teseladb-rel-core): the functions in the
//! language C that its regression tests make from the library `regress`.
//!
//! Only the node of the battery loads it. A function that looks at a piece of the reference that this server does not
//! have can be made, as the scripts do, and fails when it is called.
#![forbid(unsafe_code)]

mod checks;
mod encoding;
mod helpers;
mod rows;
mod types;

use teseladb_rel_core::{Datum, FnTable, SqlResult};

/// The name of the library.
pub const LIBRARY: &str = "regress";

/// What a function gives back.
type Given = SqlResult<Option<Datum>>;

/// Adds the library to the functions of a node.
pub fn register(table: &mut FnTable) {
    let all = [
        checks::FUNCTIONS,
        encoding::FUNCTIONS,
        helpers::FUNCTIONS,
        rows::FUNCTIONS,
        types::FUNCTIONS,
    ];
    for functions in all {
        table.add_library(LIBRARY, functions);
    }
}

fn void() -> Given {
    Ok(Some(Datum::text("")))
}
