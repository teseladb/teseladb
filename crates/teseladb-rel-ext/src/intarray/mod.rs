//! `intarray`: arrays of integers used as sets, conditions on their elements, and the classes of operators that find them.

mod big;
pub mod estimate;
mod gin;
mod gist;
mod ints;
pub mod query;

use teseladb_rel_core::ids::pg_operator;
use teseladb_rel_core::index_support::PLACEHOLDER;
use teseladb_rel_core::{
    Datum, Extension, FnCall, PgFn, Session, SqlError, SqlResult, functions, states,
};

use query::Query;

use crate::signature;
use crate::support::built_in;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "intarray",
    control: include_str!("../../sql/intarray/intarray.control"),
    scripts: &[
        ("1.2", include_str!("../../sql/intarray/intarray--1.2.sql")),
        ("1.0--1.1", include_str!("../../sql/intarray/intarray--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../../sql/intarray/intarray--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../../sql/intarray/intarray--1.2--1.3.sql")),
        ("1.3--1.4", include_str!("../../sql/intarray/intarray--1.3--1.4.sql")),
        ("1.4--1.5", include_str!("../../sql/intarray/intarray--1.4--1.5.sql")),
    ],
    library: "_int",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("bqarr_in", |_, c| match Query::parse(c.arg_str(0)?) {
        Ok(query) => Ok(Some(query.to_datum())),
        Err(error) => c.soft_fail(error),
    }),
    ("bqarr_out", |_, c| Ok(Some(Datum::text(Query::from_datum(c.arg(0)?)?.to_string())))),
    ("querytree", |_, _| Err(SqlError::internal("querytree is no longer implemented"))),
    ("boolop", |s, c| meets(s, c.arg(0)?, c.arg(1)?)),
    ("rboolop", |s, c| meets(s, c.arg(1)?, c.arg(0)?)),
    ("_int_matchsel", estimate::matches),
    ("_int_contains", |s, c| sets(s, c, ints::contains)),
    ("_int_contained", |s, c| sets(s, c, |a, b| ints::contains(b, a))),
    ("_int_overlap", |s, c| sets(s, c, ints::overlap)),
    ("_int_same", |s, c| same(s, c).map(|r| Some(r.into()))),
    ("_int_different", |s, c| same(s, c).map(|r| Some((!r).into()))),
    ("_int_union", |s, c| {
        let (a, b) = two(s, c)?;
        ints::write(s, ints::union(&a, &b)).map(Some)
    }),
    ("_int_inter", |s, c| {
        let (a, b) = two(s, c)?;
        let shared = ints::shared(&ints::set(a), &ints::set(b)).collect();
        ints::write(s, shared).map(Some)
    }),
    ("_int_overlap_sel", |s, c| {
        built_in(s, c, functions::F_ARRAYCONTSEL, Some(pg_operator::OID_ARRAY_OVERLAP_OP))
    }),
    ("_int_contains_sel", |s, c| {
        built_in(s, c, functions::F_ARRAYCONTSEL, Some(pg_operator::OID_ARRAY_CONTAINS_OP))
    }),
    ("_int_contained_sel", |s, c| {
        built_in(s, c, functions::F_ARRAYCONTSEL, Some(pg_operator::OID_ARRAY_CONTAINED_OP))
    }),
    ("_int_overlap_joinsel", |s, c| {
        built_in(s, c, functions::F_ARRAYCONTJOINSEL, Some(pg_operator::OID_ARRAY_OVERLAP_OP))
    }),
    ("_int_contains_joinsel", |s, c| {
        built_in(s, c, functions::F_ARRAYCONTJOINSEL, Some(pg_operator::OID_ARRAY_CONTAINS_OP))
    }),
    ("_int_contained_joinsel", |s, c| {
        built_in(s, c, functions::F_ARRAYCONTJOINSEL, Some(pg_operator::OID_ARRAY_CONTAINED_OP))
    }),
    ("intset", |s, c| ints::write(s, vec![c.arg_i32(0)?]).map(Some)),
    ("icount", |s, c| Ok(Some((ints::array(s, c.arg(0)?)?.values.len() as i32).into()))),
    ("sort", sort),
    ("sort_asc", |s, c| sorted(s, c, true)),
    ("sort_desc", |s, c| sorted(s, c, false)),
    ("uniq", |s, c| change(s, c, |ints| ints.dedup())),
    ("idx", |s, c| {
        let wanted = c.arg_i32(1)?;
        let place = ints::read(s, c.arg(0)?)?.iter().position(|i| *i == wanted);
        Ok(Some(place.map_or(0, |p| p as i32 + 1).into()))
    }),
    ("subarray", part),
    ("intarray_push_elem", |s, c| {
        let mut ints = ints::read(s, c.arg(0)?)?;
        ints.push(c.arg_i32(1)?);
        ints::write(s, ints).map(Some)
    }),
    ("intarray_push_array", |s, c| {
        let (a, b) = two(s, c)?;
        ints::write(s, [a, b].concat()).map(Some)
    }),
    ("intarray_del_elem", |s, c| {
        let gone = c.arg_i32(1)?;
        change(s, c, |ints| ints.retain(|i| *i != gone))
    }),
    ("intset_union_elem", |s, c| {
        let mut ints = ints::read(s, c.arg(0)?)?;
        ints.push(c.arg_i32(1)?);
        ints::write(s, ints::set(ints)).map(Some)
    }),
    ("intset_subtract", |s, c| {
        let (a, b) = two(s, c)?;
        let (mut a, b) = (ints::set(a), ints::set(b));
        a.retain(|i| b.binary_search(i).is_err());
        ints::write(s, a).map(Some)
    }),
    ("g_int_consistent", gist::consistent),
    ("g_int_compress", gist::compress),
    ("g_int_decompress", gist::decompress),
    ("g_int_penalty", gist::penalty),
    ("g_int_picksplit", gist::pick_split),
    ("g_int_union", gist::union),
    ("g_int_same", gist::same),
    ("g_int_options", gist::options),
    ("_intbig_in", |_, _| Err(SqlError::unsupported("cannot accept a value of type intbig_gkey"))),
    ("_intbig_out", |_, _| {
        Err(SqlError::unsupported("cannot display a value of type intbig_gkey"))
    }),
    ("g_intbig_consistent", big::consistent),
    ("g_intbig_compress", big::compress),
    ("g_intbig_decompress", |_, _| Ok(Some(PLACEHOLDER))),
    ("g_intbig_penalty", |_, c| big::CLASS.penalty(c)),
    ("g_intbig_picksplit", |_, c| big::CLASS.pick_split(c)),
    ("g_intbig_union", |_, c| big::CLASS.union(c)),
    ("g_intbig_same", |_, c| signature::same(c)),
    ("g_intbig_options", |_, c| big::CLASS.options(c)),
    ("ginint4_queryextract", gin::extract_query),
    ("ginint4_consistent", gin::consistent),
];

/// What the classes of operators are asked, by the number of the operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strategy {
    /// `&&`.
    Overlap,
    /// `=`.
    Same,
    /// `@>`.
    Contains,
    /// `<@`.
    Contained,
    /// `@@`.
    Query,
}

impl Strategy {
    fn of(number: i16) -> Option<Strategy> {
        Some(match number {
            3 => Strategy::Overlap,
            6 => Strategy::Same,
            7 | 13 => Strategy::Contains,
            8 | 14 => Strategy::Contained,
            20 => Strategy::Query,
            _ => return None,
        })
    }
}

fn two(s: &mut Session, c: &FnCall<'_>) -> SqlResult<(Vec<i32>, Vec<i32>)> {
    Ok((ints::read(s, c.arg(0)?)?, ints::read(s, c.arg(1)?)?))
}

/// Compares the two arguments as sets.
fn sets(
    s: &mut Session,
    c: &FnCall<'_>,
    compare: fn(&[i32], &[i32]) -> bool,
) -> SqlResult<Option<Datum>> {
    let (a, b) = two(s, c)?;
    Ok(Some(compare(&ints::set(a), &ints::set(b)).into()))
}

/// Whether both have the same elements as many times, in any order.
fn same(s: &mut Session, c: &FnCall<'_>) -> SqlResult<bool> {
    let (mut a, mut b) = two(s, c)?;
    a.sort_unstable();
    b.sort_unstable();
    Ok(a == b)
}

fn meets(s: &mut Session, array: &Datum, query: &Datum) -> SqlResult<Option<Datum>> {
    let set = ints::read_set(s, array)?;
    let has = |v| set.binary_search(&v).is_ok();
    Ok(Some(Query::from_datum(query)?.matches(has, true)?.into()))
}

/// Changes the elements of the first argument, which keeps its bounds.
fn change(
    s: &mut Session,
    c: &FnCall<'_>,
    change: impl FnOnce(&mut Vec<i32>),
) -> SqlResult<Option<Datum>> {
    let array = ints::array(s, c.arg(0)?)?;
    let mut elements = ints::elements(&array)?;
    change(&mut elements);
    ints::replace(s, array, elements).map(Some)
}

fn sorted(s: &mut Session, c: &FnCall<'_>, ascending: bool) -> SqlResult<Option<Datum>> {
    change(s, c, |ints| {
        ints.sort_unstable();
        if !ascending {
            ints.reverse();
        }
    })
}

fn sort(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(direction) = c.arg_opt(1) else { return sorted(s, c, true) };
    if ints::read(s, c.arg(0)?)?.len() < 2 {
        return Ok(Some(c.arg(0)?.clone()));
    }
    match direction.as_str()? {
        d if d.eq_ignore_ascii_case("asc") => sorted(s, c, true),
        d if d.eq_ignore_ascii_case("desc") => sorted(s, c, false),
        _ => Err(SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            "second parameter must be \"ASC\" or \"DESC\"",
        )),
    }
}

/// Some elements from a place, which counts from the end when it is negative, as the length does.
fn part(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let ints = ints::read(s, c.arg(0)?)?;
    let count = ints.len() as i32;
    let start = c.arg_i32(1)?;
    let length = if c.args.len() == 3 { c.arg_i32(2)? } else { 0 };
    let start = match start {
        1.. => start - 1,
        0 => 0,
        _ => count.wrapping_add(start),
    };
    let end = match length {
        1.. => start.wrapping_add(length),
        0 => count,
        _ => count.wrapping_add(length),
    };
    let (start, end) = (start.max(0), end.min(count));
    let part = if start < end { ints[start as usize..end as usize].to_vec() } else { Vec::new() };
    ints::write(s, part).map(Some)
}
