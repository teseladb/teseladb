//! The class of operators for GIN: the keys are the elements.

use teseladb_rel_core::index_support::{
    GinConsistent, GinQuery, GinSearchMode, PLACEHOLDER, Ternary, context,
};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};

use super::query::Query;
use super::{Strategy, ints};

fn unknown(function: &str, number: i16) -> SqlError {
    SqlError::internal(format!("{function}: unknown strategy number: {number}"))
}

pub(super) fn extract_query(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let number = c.arg_i16(2)?;
    let strategy = Strategy::of(number).ok_or_else(|| unknown("ginint4_queryextract", number))?;
    let (keys, search_mode) = if strategy == Strategy::Query {
        let query = Query::from_datum(c.arg(0)?)?;
        let mode = if query.needs_a_value()? { GinSearchMode::Default } else { GinSearchMode::All };
        (query.values().collect(), mode)
    } else {
        let keys = ints::read(s, c.arg(0)?)?;
        let mode = match strategy {
            // The empty array is contained in every one.
            Strategy::Contained => GinSearchMode::IncludeEmpty,
            Strategy::Same if keys.is_empty() => GinSearchMode::IncludeEmpty,
            Strategy::Contains if keys.is_empty() => GinSearchMode::All,
            _ => GinSearchMode::Default,
        };
        (keys, mode)
    };
    let support = context::<GinQuery>(c)?;
    let mut data = support.set();
    data.keys = keys.into_iter().map(|k| Some(k.into())).collect();
    data.search_mode = search_mode;
    Ok(Some(PLACEHOLDER))
}

pub(super) fn consistent(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let number = c.arg_i16(1)?;
    let strategy = Strategy::of(number).ok_or_else(|| unknown("ginint4_consistent", number))?;
    let support = context::<GinConsistent>(c)?;
    let mut data = support.set();
    data.recheck = matches!(strategy, Strategy::Contained | Strategy::Same);
    let mut has = data.check.iter().map(|t| *t != Ternary::False);
    let possible = match strategy {
        // The row has one of the keys, or it would not be asked for.
        Strategy::Overlap | Strategy::Contained => true,
        Strategy::Same | Strategy::Contains => has.all(|h| h),
        Strategy::Query => {
            Query::from_datum(c.arg(2)?)?.matches(|_| has.next().unwrap_or_default(), true)?
        }
    };
    Ok(Some(possible.into()))
}
