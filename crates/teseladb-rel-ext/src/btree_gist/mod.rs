//! `btree_gist`: the classes of operators that put the types with an order in GiST indexes, so that they can be in one with
//! others that only GiST has, and in the constraints that exclude rows. Translated from contrib/btree_gist of the reference
//! (see NOTICE).

mod distance;
mod fixed;
mod variable;

use teseladb_rel_core::{Datum, Extension, FnCall, PgFn, Session, SqlError, SqlResult, states};

use crate::support::type_name;
use fixed::*;

/// The operators of the classes.
mod strategy {
    use std::cmp::Ordering;

    pub const LESS: i16 = 1;
    pub const LESS_EQUAL: i16 = 2;
    pub const EQUAL: i16 = 3;
    pub const GREATER_EQUAL: i16 = 4;
    pub const GREATER: i16 = 5;
    pub const NOT_EQUAL: i16 = 6;

    /// Whether two values with an order meet the operator.
    pub fn meets(strategy: i16, order: Ordering) -> bool {
        match strategy {
            LESS => order.is_lt(),
            LESS_EQUAL => order.is_le(),
            EQUAL => order.is_eq(),
            GREATER_EQUAL => order.is_ge(),
            GREATER => order.is_gt(),
            NOT_EQUAL => order.is_ne(),
            _ => false,
        }
    }
}

macro_rules! scripts {
    ($($version:literal)*) => {
        &[$(($version, include_str!(concat!("../../sql/btree_gist/btree_gist--", $version, ".sql")))),*]
    };
}

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "btree_gist",
    control: include_str!("../../sql/btree_gist/btree_gist.control"),
    scripts: scripts!("1.9" "1.0--1.1" "1.1--1.2" "1.2--1.3" "1.3--1.4" "1.4--1.5" "1.5--1.6" "1.6--1.7" "1.7--1.8" "1.8--1.9"),
    library: "btree_gist",
    functions: FUNCTIONS,
    settings: &[],
};

/// A function of the methods that leaves everything as it is.
fn nothing(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(teseladb_rel_core::index_support::PLACEHOLDER))
}

/// The functions that sort the rows before an index is built have nothing to say: the index is not made of pages that are
/// filled in order.
const SORTED: PgFn = nothing;

fn unsupported(message: String) -> SqlResult<Option<Datum>> {
    Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message))
}

macro_rules! fixed {
    ($name:literal, $type:ty) => {
        [
            (concat!("gbt_", $name, "_compress"), compress::<$type>),
            (concat!("gbt_", $name, "_fetch"), fetch::<$type>),
            (concat!("gbt_", $name, "_consistent"), consistent::<$type>),
            (concat!("gbt_", $name, "_distance"), distance::<$type>),
            (concat!("gbt_", $name, "_union"), union::<$type>),
            (concat!("gbt_", $name, "_same"), same::<$type>),
            (concat!("gbt_", $name, "_penalty"), penalty::<$type>),
            (concat!("gbt_", $name, "_picksplit"), picksplit::<$type>),
            (concat!("gbt_", $name, "_sortsupport"), SORTED),
        ]
    };
}

macro_rules! variable {
    ($name:literal, $kind:ident, $penalty:expr) => {
        [
            (concat!("gbt_", $name, "_compress"), variable::compress),
            (concat!("gbt_", $name, "_consistent"), |s, c| {
                variable::consistent(s, c, &variable::$kind)
            }),
            (concat!("gbt_", $name, "_union"), |s, c| variable::union(s, c, &variable::$kind)),
            (concat!("gbt_", $name, "_same"), |s, c| variable::same(s, c, &variable::$kind)),
            (concat!("gbt_", $name, "_penalty"), $penalty),
            (concat!("gbt_", $name, "_picksplit"), |s, c| {
                variable::picksplit(s, c, &variable::$kind)
            }),
            (concat!("gbt_", $name, "_sortsupport"), SORTED),
        ]
    };
}

type Function = (&'static str, PgFn);

const FIXED: [[Function; 9]; 17] = [
    fixed!("int2", Int2),
    fixed!("int4", Int4),
    fixed!("int8", Int8),
    fixed!("cash", Int8),
    fixed!("float4", Float4),
    fixed!("float8", Float8),
    fixed!("bool", Bool),
    fixed!("oid", Object),
    fixed!("enum", Enum),
    fixed!("date", Date),
    fixed!("time", Time),
    fixed!("ts", Stamp),
    fixed!("intv", Span),
    fixed!("macad", MacAddress),
    fixed!("macad8", MacAddress8),
    fixed!("uuid", Uuid),
    fixed!("inet", Address),
];

const VARIABLE: [[Function; 7]; 4] = [
    variable!("text", TEXT, |s, c| variable::penalty(s, c, &variable::TEXT)),
    variable!("bytea", BYTEA, |s, c| variable::penalty(s, c, &variable::BYTEA)),
    variable!("bit", BIT, |s, c| variable::penalty(s, c, &variable::BIT)),
    variable!("numeric", NUMERIC, variable::numeric_penalty),
];

const OTHERS: &[Function] = &[
    ("gbt_timetz_compress", compress::<ZonedTime>),
    ("gbt_timetz_consistent", consistent::<ZonedTime>),
    ("gbt_tstz_compress", compress::<Stamp>),
    ("gbt_tstz_consistent", consistent::<Stamp>),
    ("gbt_tstz_distance", distance::<Stamp>),
    ("gbt_bpchar_compress", variable::compress),
    ("gbt_bpchar_consistent", |s, c| variable::consistent(s, c, &variable::BPCHAR)),
    ("gbt_bpchar_sortsupport", SORTED),
    ("gbt_varbit_sortsupport", SORTED),
    ("gbt_macaddr_sortsupport", SORTED),
    ("gbt_var_decompress", nothing),
    ("gbt_var_fetch", variable::fetch),
    ("gbt_decompress", nothing),
    ("gbt_intv_decompress", nothing),
    ("gbtreekey_in", |s, c| {
        let name = type_name(s, c.arg_oid(1)?, -1)?;
        unsupported(format!("cannot accept a value of type {name}"))
    }),
    ("gbtreekey_out", |_, _| unsupported("cannot display a value of type gbtreekey?".to_owned())),
    // The comparisons have the numbers of the operators.
    ("gist_translate_cmptype_btree", |_, c| {
        let comparison = c.arg_i32(0)?;
        let known = (strategy::LESS.into()..=strategy::GREATER.into()).contains(&comparison);
        Ok(Some(if known { comparison as i16 } else { 0 }.into()))
    }),
];

const COUNT: usize = 17 * 9 + 4 * 7 + OTHERS.len() + distance::FUNCTIONS.len();

/// All of them in a list.
const ALL: [Function; COUNT] = {
    let mut all: [Function; COUNT] = [("", nothing); COUNT];
    let mut at = 0;
    while at < COUNT {
        all[at] = match at {
            0..153 => FIXED[at / 9][at % 9],
            153..181 => VARIABLE[(at - 153) / 7][(at - 153) % 7],
            _ if at - 181 < OTHERS.len() => OTHERS[at - 181],
            _ => distance::FUNCTIONS[at - 181 - OTHERS.len()],
        };
        at += 1;
    }
    all
};

static FUNCTIONS: &[Function] = &ALL;
