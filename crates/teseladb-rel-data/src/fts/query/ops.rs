//! Puts queries together and compares them. Translated from utils/adt/tsquery_op.c of the reference (see NOTICE).

use std::collections::BTreeSet;

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{Item, Node, Op, Query};
use crate::fts::vector::MAX_PLACE;

fn numnode(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some((Query::new(call.arg(0)?)?.len() as i32).into()))
}

fn join(s: &mut Session, call: &FnCall<'_>, op: Op, distance: i16) -> SqlResult<Option<Datum>> {
    let (a, b) = (call.arg(0)?, call.arg(1)?);
    let Some(left) = Query::new(a)?.tree(s)? else { return Ok(Some(b.clone())) };
    let Some(right) = Query::new(b)?.tree(s)? else { return Ok(Some(a.clone())) };
    Node::Operator { op, distance, children: vec![right, left] }.value().map(Some)
}

fn and(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    join(s, call, Op::And, 0)
}

fn or(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    join(s, call, Op::Or, 0)
}

fn phrase(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    join(s, call, Op::Phrase, 1)
}

fn phrase_distance(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let distance = call.arg_i32(2)?;
    if !(0..=i32::from(MAX_PLACE)).contains(&distance) {
        let message = format!(
            "distance in phrase operator must be an integer value between zero and {MAX_PLACE} inclusive"
        );
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    join(s, call, Op::Phrase, distance as i16)
}

fn not(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(tree) = Query::new(call.arg(0)?)?.tree(s)? else {
        return Ok(Some(call.arg(0)?.clone()));
    };
    Node::Operator { op: Op::Not, distance: 0, children: vec![tree] }.value().map(Some)
}

macro_rules! compare {
    ($($name:literal => $test:expr;)*) => {
        [$(($name, |s, call| {
            let order = Query::new(call.arg(0)?)?.order(s, &Query::new(call.arg(1)?)?)?;
            Ok(Some(Datum::from($test(order))))
        })),*]
    };
}

fn words(value: &Datum) -> SqlResult<BTreeSet<&[u8]>> {
    let word = |item| match item {
        Item::Operand(o) => Some(o.word),
        Item::Operator { .. } => None,
    };
    Ok(Query::new(value)?.items().filter_map(word).collect())
}

fn contains(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(words(call.arg(0)?)?.is_superset(&words(call.arg(1)?)?).into()))
}

fn contained(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(words(call.arg(1)?)?.is_superset(&words(call.arg(0)?)?).into()))
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&compare! {
        "tsquery_lt" => |o: std::cmp::Ordering| o.is_lt();
        "tsquery_le" => |o: std::cmp::Ordering| o.is_le();
        "tsquery_eq" => |o: std::cmp::Ordering| o.is_eq();
        "tsquery_ge" => |o: std::cmp::Ordering| o.is_ge();
        "tsquery_gt" => |o: std::cmp::Ordering| o.is_gt();
        "tsquery_ne" => |o: std::cmp::Ordering| o.is_ne();
        "tsquery_cmp" => |o: std::cmp::Ordering| o as i32;
    });
    table.add(&[
        ("tsquery_numnode", numnode),
        ("tsquery_and", and),
        ("tsquery_or", or),
        ("tsquery_phrase", phrase),
        ("tsquery_phrase_distance", phrase_distance),
        ("tsquery_not", not),
        ("tsq_mcontains", contains),
        ("tsq_mcontained", contained),
    ]);
}
