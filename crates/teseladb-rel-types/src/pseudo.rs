//! Translated from utils/adt/pseudotypes.c of the reference (see NOTICE): the types that no value is of, which only say what
//! a function takes or gives (029 FR-001). Those that show an array, a range or an enumeration are with those types.

use teseladb_rel_core::{Datum, FnTable, SqlError};

use crate::support::ok;

/// The error of a value of a type that has none.
#[cold]
fn refused(verb: &str, what: &str) -> SqlError {
    SqlError::unsupported(format!("cannot {verb} a value of {what}"))
}

macro_rules! no_values {
    ($table:ident, $($type:literal: $($name:literal $verb:ident),+;)+) => {
        $table.add(&[$($(
            ($name, |_, _| Err(refused(stringify!($verb), concat!("type ", $type)))),
        )+)+]);
    };
}

pub(crate) fn register(table: &mut FnTable) {
    no_values! { table,
        "pg_ddl_command": "pg_ddl_command_in" accept, "pg_ddl_command_out" display, "pg_ddl_command_recv" accept, "pg_ddl_command_send" display;
        "any": "any_in" accept, "any_out" display;
        "trigger": "trigger_in" accept, "trigger_out" display;
        "event_trigger": "event_trigger_in" accept, "event_trigger_out" display;
        "language_handler": "language_handler_in" accept, "language_handler_out" display;
        "fdw_handler": "fdw_handler_in" accept, "fdw_handler_out" display;
        "table_am_handler": "table_am_handler_in" accept, "table_am_handler_out" display;
        "index_am_handler": "index_am_handler_in" accept, "index_am_handler_out" display;
        "tsm_handler": "tsm_handler_in" accept, "tsm_handler_out" display;
        "internal": "internal_in" accept, "internal_out" display;
        "anyelement": "anyelement_in" accept, "anyelement_out" display;
        "anynonarray": "anynonarray_in" accept, "anynonarray_out" display;
        "anycompatible": "anycompatible_in" accept, "anycompatible_out" display;
        "anycompatiblenonarray": "anycompatiblenonarray_in" accept, "anycompatiblenonarray_out" display;
        "anyarray": "anyarray_in" accept, "anyarray_recv" accept;
        "anycompatiblearray": "anycompatiblearray_in" accept, "anycompatiblearray_recv" accept;
        "anyenum": "anyenum_in" accept;
        "anyrange": "anyrange_in" accept;
        "anycompatiblerange": "anycompatiblerange_in" accept;
        "anymultirange": "anymultirange_in" accept;
        "anycompatiblemultirange": "anycompatiblemultirange_in" accept;
        "pg_node_tree": "pg_node_tree_in" accept, "pg_node_tree_recv" accept;
    }
    table.add(&[
        ("shell_in", |_, _| Err(refused("accept", "a shell type"))),
        ("shell_out", |_, _| Err(refused("display", "a shell type"))),
        ("void_in", |_, _| ok(Datum::bytes([]))),
        ("void_out", |_, _| ok("")),
        ("void_recv", |_, _| ok(Datum::bytes([]))),
        ("void_send", |_, _| ok(Datum::bytes([]))),
    ]);
}
