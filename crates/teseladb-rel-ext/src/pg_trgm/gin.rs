//! The class of operators of trigrams for GIN: the keys are the trigrams.

use teseladb_rel_core::index_support::{
    Extra, GinConsistent, GinQuery, GinSearchMode, GinValue, PLACEHOLDER, Ternary, context,
};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};

use super::regexp::{self, Graph};
use super::trigram::{Trigram, generate, of_pattern};
use super::{Strategy, unrecognized};

fn keys(trigrams: &[Trigram]) -> Vec<Option<Datum>> {
    trigrams.iter().map(|t| Some(t.key().into())).collect()
}

pub(super) fn extract_value(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let trigrams = generate(s, c.arg_str(0)?)?;
    context::<GinValue>(c)?.set().keys = keys(&trigrams);
    Ok(Some(PLACEHOLDER))
}

pub(super) fn extract_query(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (text, number) = (c.arg_str(0)?, c.arg_i16(2)?);
    let (trigrams, extra): (_, Extra) = match Strategy::of(number)? {
        Strategy::Alike(_) | Strategy::Equal => (generate(s, text)?, None),
        Strategy::Like => (of_pattern(s, text)?, None),
        Strategy::RegExp => match regexp::analyse(s, text, c.collation)? {
            Some((trigrams, graph)) => (trigrams, Some(graph)),
            None => (Vec::new(), None),
        },
        Strategy::Distance { .. } => return Err(unrecognized(number)),
    };
    let query = context::<GinQuery>(c)?;
    let mut query = query.set();
    if trigrams.is_empty() {
        // Nothing to look for: every row of the index has to be looked at.
        query.search_mode = GinSearchMode::All;
    }
    query.extra = extra.map_or_else(Vec::new, |graph| vec![Some(graph); trigrams.len()]);
    query.keys = keys(&trigrams);
    Ok(Some(PLACEHOLDER))
}

/// Whether a row that has the keys of `check` can meet the condition. It is never sure that it does.
fn possible(s: &Session, c: &FnCall<'_>, data: &GinConsistent) -> SqlResult<bool> {
    let number = c.arg_i16(1)?;
    let has: Vec<bool> = data.check.iter().map(|t| *t != Ternary::False).collect();
    Ok(match Strategy::of(number)? {
        // The row has at least the trigrams it shares, so the similarity is at most the part they are of the query's.
        Strategy::Alike(threshold) => {
            let shared = has.iter().filter(|h| **h).count();
            !has.is_empty() && f64::from(shared as f32 / has.len() as f32) >= threshold.get(s)
        }
        Strategy::Like | Strategy::Equal => has.iter().all(|h| *h),
        Strategy::RegExp => match data.extra.first() {
            None => true,
            Some(extra) => extra
                .as_ref()
                .and_then(|e| e.downcast_ref::<Graph>())
                .ok_or_else(|| SqlError::internal("a regular expression without its graph"))?
                .matches(&has),
        },
        Strategy::Distance { .. } => return Err(unrecognized(number)),
    })
}

pub(super) fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GinConsistent>(c)?;
    let mut data = support.set();
    data.recheck = true;
    possible(s, c, &data).map(|p| Some(p.into()))
}

pub(super) fn tri_consistent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GinConsistent>(c)?;
    let mut data = support.set();
    data.answer = if possible(s, c, &data)? { Ternary::Maybe } else { Ternary::False };
    Ok(Some(PLACEHOLDER))
}
