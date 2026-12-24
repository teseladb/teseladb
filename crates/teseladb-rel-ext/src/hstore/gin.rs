//! The class of operators for GIN: a key for each key of the row and another for each value, that do not say which goes with
//! which.

use teseladb_rel_core::index_support::{
    GinConsistent, GinQuery, GinSearchMode, GinValue, PLACEHOLDER, Ternary, context,
};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};

use super::value::Pairs;
use super::{Strategy, keys};

const KEY: u8 = b'K';
const VALUE: u8 = b'V';
const NULL: u8 = b'N';

fn entry(kind: u8, text: &[u8]) -> Option<Datum> {
    Some([&[kind], text].concat().into())
}

fn entries(pairs: Pairs<'_>) -> Vec<Option<Datum>> {
    let of_value = |value: Option<&[u8]>| match value {
        Some(value) => entry(VALUE, value),
        None => entry(NULL, b""),
    };
    pairs.iter().flat_map(|(key, value)| [entry(KEY, key), of_value(value)]).collect()
}

fn strategy(number: i16) -> SqlResult<Strategy> {
    let unknown = || SqlError::internal(format!("unrecognized strategy number: {number}"));
    Strategy::of(number).ok_or_else(unknown)
}

pub(super) fn extract_value(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    context::<GinValue>(c)?.set().keys = entries(Pairs::new(c.arg(0)?)?);
    Ok(Some(PLACEHOLDER))
}

pub(super) fn extract_query(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let strategy = strategy(c.arg_i16(2)?)?;
    let entries = match strategy {
        Strategy::Contains => entries(Pairs::new(c.arg(0)?)?),
        Strategy::Exists => vec![entry(KEY, c.arg_bytes(0)?)],
        Strategy::ExistsAny | Strategy::ExistsAll => {
            let keys = keys(c.arg(0)?)?;
            keys.values
                .iter()
                .flatten()
                .map(|k| Ok(entry(KEY, k.as_bytes()?)))
                .collect::<SqlResult<_>>()?
        }
    };
    let support = context::<GinQuery>(c)?;
    let mut query = support.set();
    // Every row has all the parts of nothing.
    if entries.is_empty() && strategy != Strategy::ExistsAny {
        query.search_mode = GinSearchMode::All;
    }
    query.keys = entries;
    Ok(Some(PLACEHOLDER))
}

pub(super) fn consistent(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let strategy = strategy(c.arg_i16(1)?)?;
    let support = context::<GinConsistent>(c)?;
    let mut data = support.set();
    data.recheck = strategy == Strategy::Contains;
    let possible = match strategy {
        // The row has one of the keys, or it would not be asked for.
        Strategy::Exists | Strategy::ExistsAny => true,
        Strategy::Contains | Strategy::ExistsAll => data.check.iter().all(|t| *t != Ternary::False),
    };
    Ok(Some(possible.into()))
}
