//! The class of `tsvector` for GIN: a key for each lexeme. Translated from utils/adt/tsginidx.c of the reference (see
//! NOTICE).

use std::rc::Rc;

use teseladb_rel_core::index_support::{
    GinConsistent, GinQuery, GinSearchMode, GinValue, PLACEHOLDER, Ternary, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use crate::fts::query::execute::{Check, Flags, Places, Ternary as Found};
use crate::fts::query::{Item, Operand, Query};
use crate::fts::vector::Vector;

fn compare(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some((call.arg_bytes(0)?.cmp(call.arg_bytes(1)?) as i32).into()))
}

/// Says 0 while the key of the index starts with the one looked for. The keys before are not asked for, so any other ends
/// the search.
fn compare_prefix(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (wanted, key) = (call.arg_bytes(0)?, call.arg_bytes(1)?);
    Ok(Some(i32::from(!key.starts_with(wanted)).into()))
}

fn extract(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let vector = Vector::new(call.arg(0)?)?;
    let keys = vector.iter().map(|lexeme| Some(Datum::bytes(lexeme.word))).collect();
    context::<GinValue>(call)?.set().keys = keys;
    Ok(Some(PLACEHOLDER))
}

/// The key of each item of a query that is a word.
type KeyOfItem = Vec<usize>;

fn extract_query(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let query = Query::new(call.arg(0)?)?;
    let support = context::<GinQuery>(call)?;
    let mut data = support.set();
    if query.is_empty() {
        return Ok(Some(PLACEHOLDER));
    }
    if !query.requires_match(s, 0)? {
        data.search_mode = GinSearchMode::All;
    }
    let mut places: KeyOfItem = vec![0; query.len()];
    for (n, item) in query.items().enumerate() {
        if let Item::Operand(word) = item {
            places[n] = data.keys.len();
            data.keys.push(Some(Datum::bytes(word.word)));
            data.partial.push(word.prefix);
        }
    }
    data.extra = vec![Some(Rc::new(places)); data.keys.len()];
    Ok(Some(PLACEHOLDER))
}

/// What the index says of a row.
struct Row<'a> {
    check: &'a [Ternary],
    places: &'a [usize],
}

impl Check for Row<'_> {
    fn check(
        &mut self,
        _: &mut Session,
        n: usize,
        word: &Operand<&[u8]>,
        places: Option<&mut Places>,
    ) -> SqlResult<Found> {
        let key = self.places.get(n).and_then(|key| self.check.get(*key));
        Ok(match key.copied().unwrap_or_default() {
            Ternary::False => Found::No,
            // The index has neither the weights nor the places.
            Ternary::True if word.weights == 0 && places.is_none() => Found::Yes,
            _ => Found::Maybe,
        })
    }
}

fn answer(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Ternary> {
    let query = Query::new(call.arg(2)?)?;
    if query.is_empty() {
        return Ok(Ternary::False);
    }
    let support = context::<GinConsistent>(call)?;
    let data = support.get();
    let places = data.extra.first().cloned().flatten();
    let places = places
        .and_then(|p| p.downcast::<KeyOfItem>().ok())
        .ok_or_else(|| SqlError::internal("a query of a text has no places"))?;
    let mut row = Row { check: &data.check, places: &places };
    let flags = Flags { phrase_without_places: true, ..Flags::default() };
    Ok(match query.execute(s, flags, &mut row)? {
        Found::No => Ternary::False,
        Found::Yes => Ternary::True,
        Found::Maybe => Ternary::Maybe,
    })
}

fn consistent(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let answer = answer(s, call)?;
    context::<GinConsistent>(call)?.set().recheck = answer == Ternary::Maybe;
    Ok(Some((answer != Ternary::False).into()))
}

fn ternary(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let answer = answer(s, call)?;
    context::<GinConsistent>(call)?.set().answer = answer;
    Ok(Some(PLACEHOLDER))
}

/// The old functions with fewer arguments are only there to load old classes; nobody can call them with those.
fn needs(call: &FnCall<'_>, count: usize, message: &str) -> SqlResult<()> {
    if call.args.len() < count { Err(SqlError::internal(message)) } else { Ok(()) }
}

fn extract_two(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    needs(call, 3, "gin_extract_tsvector requires three arguments")?;
    extract(s, call)
}

fn extract_query_five(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    needs(call, 7, "gin_extract_tsquery requires seven arguments")?;
    extract_query(s, call)
}

fn consistent_six(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    needs(call, 8, "gin_tsquery_consistent requires eight arguments")?;
    consistent(s, call)
}

/// Adds the functions of the class.
pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("gin_cmp_tslexeme", compare),
        ("gin_cmp_prefix", compare_prefix),
        ("gin_extract_tsvector", extract),
        ("gin_extract_tsquery", extract_query),
        ("gin_tsquery_consistent", consistent),
        ("gin_tsquery_triconsistent", ternary),
        ("gin_extract_tsvector_2args", extract_two),
        ("gin_extract_tsquery_5args", extract_query_five),
        ("gin_tsquery_consistent_6args", consistent_six),
        ("gin_extract_tsquery_oldsig", extract_query),
        ("gin_tsquery_consistent_oldsig", consistent),
    ]);
}
