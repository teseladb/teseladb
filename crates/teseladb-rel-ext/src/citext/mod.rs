//! `citext`: a text whose comparisons do not tell upper from lower case. They compare the texts in lower case by the default
//! collation, whatever the one of the call is, so that equality and hashing do not depend on it.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, Extension, FnCall, PgFn, Session, SqlResult, functions};

use crate::support::{call, lower};

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "citext",
    control: include_str!("../../sql/citext/citext.control"),
    scripts: &[
        ("1.4", include_str!("../../sql/citext/citext--1.4.sql")),
        ("1.0--1.1", include_str!("../../sql/citext/citext--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../../sql/citext/citext--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../../sql/citext/citext--1.2--1.3.sql")),
        ("1.3--1.4", include_str!("../../sql/citext/citext--1.3--1.4.sql")),
        ("1.4--1.5", include_str!("../../sql/citext/citext--1.4--1.5.sql")),
        ("1.5--1.6", include_str!("../../sql/citext/citext--1.5--1.6.sql")),
        ("1.6--1.7", include_str!("../../sql/citext/citext--1.6--1.7.sql")),
        ("1.7--1.8", include_str!("../../sql/citext/citext--1.7--1.8.sql")),
    ],
    library: "citext",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("citext_cmp", |s, c| Ok(Some((compare(s, c)? as i32).into()))),
    ("citext_pattern_cmp", |s, c| Ok(Some((compare_bytes(s, c)? as i32).into()))),
    ("citext_hash", |s, c| {
        let text = lower(s, c.arg_str(0)?)?;
        call(s, functions::F_HASHTEXT, &[text]).map(Some)
    }),
    ("citext_hash_extended", |s, c| {
        let text = lower(s, c.arg_str(0)?)?;
        call(s, functions::F_HASHTEXTEXTENDED, &[text, c.arg(1)?.clone()]).map(Some)
    }),
    ("citext_eq", |s, c| Ok(Some(compare_bytes(s, c)?.is_eq().into()))),
    ("citext_ne", |s, c| Ok(Some(compare_bytes(s, c)?.is_ne().into()))),
    ("citext_lt", |s, c| Ok(Some(compare(s, c)?.is_lt().into()))),
    ("citext_le", |s, c| Ok(Some(compare(s, c)?.is_le().into()))),
    ("citext_gt", |s, c| Ok(Some(compare(s, c)?.is_gt().into()))),
    ("citext_ge", |s, c| Ok(Some(compare(s, c)?.is_ge().into()))),
    ("citext_pattern_lt", |s, c| Ok(Some(compare_bytes(s, c)?.is_lt().into()))),
    ("citext_pattern_le", |s, c| Ok(Some(compare_bytes(s, c)?.is_le().into()))),
    ("citext_pattern_gt", |s, c| Ok(Some(compare_bytes(s, c)?.is_gt().into()))),
    ("citext_pattern_ge", |s, c| Ok(Some(compare_bytes(s, c)?.is_ge().into()))),
    ("citext_smaller", |s, c| {
        let first = compare(s, c)?.is_lt();
        Ok(Some(c.arg(usize::from(!first))?.clone()))
    }),
    ("citext_larger", |s, c| {
        let first = compare(s, c)?.is_gt();
        Ok(Some(c.arg(usize::from(!first))?.clone()))
    }),
];

/// Compares both arguments by the collation of the call.
fn compare(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Ordering> {
    let (left, right) = (lower(s, c.arg_str(0)?)?, lower(s, c.arg_str(1)?)?);
    let order = s.call(functions::F_BTTEXTCMP, c.collation, &[Some(left), Some(right)])?;
    order.map_or(Ok(0), |o: Datum| o.as_i32()).map(|o| o.cmp(&0))
}

/// Compares both arguments byte by byte.
fn compare_bytes(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Ordering> {
    let (left, right) = (lower(s, c.arg_str(0)?)?, lower(s, c.arg_str(1)?)?);
    Ok(left.as_bytes()?.cmp(right.as_bytes()?))
}
