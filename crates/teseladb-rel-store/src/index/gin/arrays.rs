//! Translated from access/gin/ginarrayproc.c of the reference (see NOTICE): the class of operators of any array.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::index_support::{
    GinConsistent, GinQuery, GinSearchMode, GinValue, Ternary, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use crate::key::corrupted;
use crate::scan::condition::element_layout;

type Result = SqlResult<Option<Datum>>;

const OVERLAP: i16 = 1;
const CONTAINS: i16 = 2;
const CONTAINED: i16 = 3;
const EQUAL: i16 = 4;

fn elements(s: &mut Session, value: &Datum) -> SqlResult<Vec<Option<Datum>>> {
    // The type of the elements is in the value, after the number of dimensions and the place of the data.
    let word = value.as_bytes()?.get(8..12).and_then(|b| b.try_into().ok());
    let element = word.map(u32::from_le_bytes).ok_or_else(|| corrupted("an array"))?;
    let layout = element_layout(s, teseladb_rel_core::Oid(element))?;
    Ok(Array::from_datum(value, layout)?.values)
}

fn extract(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let keys = elements(s, c.arg(0)?)?;
    context::<GinValue>(c)?.set().keys = keys;
    Ok(None)
}

fn extract_two(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    if c.args.len() < 3 {
        return Err(SqlError::internal("ginarrayextract requires three arguments"));
    }
    extract(s, c)
}

fn extract_query(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let keys = elements(s, c.arg(0)?)?;
    let strategy = c.arg(2)?.as_i16()?;
    let mode = match strategy {
        OVERLAP => GinSearchMode::Default,
        CONTAINS if keys.is_empty() => GinSearchMode::All,
        CONTAINS => GinSearchMode::Default,
        CONTAINED => GinSearchMode::IncludeEmpty,
        EQUAL if keys.is_empty() => GinSearchMode::IncludeEmpty,
        EQUAL => GinSearchMode::Default,
        _ => {
            return Err(SqlError::internal(format!(
                "ginqueryarrayextract: unknown strategy number: {strategy}"
            )));
        }
    };
    let query = context::<GinQuery>(c)?;
    let mut query = query.set();
    (query.keys, query.search_mode) = (keys, mode);
    Ok(None)
}

fn unknown(strategy: i16) -> SqlError {
    SqlError::internal(format!("ginarrayconsistent: unknown strategy number: {strategy}"))
}

fn consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let strategy = c.arg(1)?.as_i16()?;
    let call = context::<GinConsistent>(c)?;
    let mut call = call.set();
    let mut found = call.check.iter().map(|c| *c == Ternary::True).zip(&call.keys);
    let (answer, recheck) = match strategy {
        // A null in the array matches nothing.
        OVERLAP => (found.any(|(has, key)| has && key.is_some()), false),
        CONTAINS => (found.all(|(has, key)| has && key.is_some()), false),
        // The array may have more elements.
        CONTAINED => (true, true),
        EQUAL => (found.all(|(has, _)| has), true),
        _ => return Err(unknown(strategy)),
    };
    call.recheck = recheck;
    Ok(Some(answer.into()))
}

fn tri_consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let strategy = c.arg(1)?.as_i16()?;
    let call = context::<GinConsistent>(c)?;
    let mut call = call.set();
    let mut found = call.check.iter().copied().zip(&call.keys);
    let answer = match strategy {
        OVERLAP => {
            let mut answer = Ternary::False;
            for (has, _) in found.filter(|(_, key)| key.is_some()) {
                match has {
                    Ternary::True => {
                        answer = Ternary::True;
                        break;
                    }
                    Ternary::Maybe => answer = Ternary::Maybe,
                    Ternary::False => {}
                }
            }
            answer
        }
        CONTAINS => {
            let mut answer = Ternary::True;
            for (has, key) in found {
                if has == Ternary::False || key.is_none() {
                    answer = Ternary::False;
                    break;
                }
                if has == Ternary::Maybe {
                    answer = Ternary::Maybe;
                }
            }
            answer
        }
        CONTAINED => Ternary::Maybe,
        EQUAL if found.any(|(has, _)| has == Ternary::False) => Ternary::False,
        EQUAL => Ternary::Maybe,
        _ => return Err(unknown(strategy)),
    };
    call.answer = answer;
    Ok(None)
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("ginarrayextract", extract),
        ("ginarrayextract_2args", extract_two),
        ("ginqueryarrayextract", extract_query),
        ("ginarrayconsistent", consistent),
        ("ginarraytriconsistent", tri_consistent),
    ]);
}
