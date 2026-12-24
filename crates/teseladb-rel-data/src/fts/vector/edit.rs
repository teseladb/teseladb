//! What is done with the lexemes of a `tsvector`. Translated from utils/adt/tsvector_op.c of the reference (see NOTICE).

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};

use super::{MAX_PLACE, MAX_PLACES, MAX_WORD, Place, Vector, Writer, limited, word_too_long};
use crate::array::{elements, layout_of, text_array, to_value};
use crate::composite::row::anonymous;
use crate::support::next_of;

macro_rules! compare {
    ($($name:literal => $test:expr;)*) => {
        [$(($name, |_, call| {
            let order = Vector::new(call.arg(0)?)?.order(&Vector::new(call.arg(1)?)?);
            Ok(Some(Datum::from($test(order))))
        })),*]
    };
}

fn strip(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut out = Writer::default();
    for lexeme in Vector::new(call.arg(0)?)?.iter() {
        out.push(lexeme.word, None::<[Place; 0]>);
    }
    out.finish().map(Some)
}

fn length(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some((Vector::new(call.arg(0)?)?.len() as i32).into()))
}

/// The weight a letter names.
fn weight(letter: u8) -> SqlResult<u8> {
    Ok(match letter {
        b'A' | b'a' => 3,
        b'B' | b'b' => 2,
        b'C' | b'c' => 1,
        b'D' | b'd' => 0,
        _ => {
            let shown = match letter {
                b' '..0x7f => char::from(letter).to_string(),
                _ => format!("\\{letter:03o}"),
            };
            let message = format!("unrecognized weight: \"{shown}\"");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
        }
    })
}

/// A vector whose chosen lexemes have a weight in all their places.
fn weighted(vector: &Vector<'_>, weight: u8, chosen: impl Fn(usize) -> bool) -> SqlResult<Datum> {
    let mut out = Writer::default();
    for (n, lexeme) in vector.iter().enumerate() {
        if lexeme.has_places() && chosen(n) {
            out.push(lexeme.word, Some(lexeme.places().map(|p| p.weighted(weight))));
        } else {
            out.copy(&lexeme);
        }
    }
    out.finish()
}

fn setweight(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let weight = weight(call.arg_char(1)?)?;
    weighted(&Vector::new(call.arg(0)?)?, weight, |_| true).map(Some)
}

/// The places in a vector of the lexemes of an array, in order; the nulls and the ones that are not there do not count.
fn places_of(s: &mut Session, vector: &Vector<'_>, words: &Datum) -> SqlResult<Vec<usize>> {
    let mut found = Vec::new();
    for word in elements(s, words)?.iter().flatten() {
        found.extend(vector.search(word.as_bytes()?).ok());
    }
    found.sort_unstable();
    Ok(found)
}

fn setweight_by_filter(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let vector = Vector::new(call.arg(0)?)?;
    let weight = weight(call.arg_char(1)?)?;
    let chosen = places_of(s, &vector, call.arg(2)?)?;
    weighted(&vector, weight, |n| chosen.binary_search(&n).is_ok()).map(Some)
}

/// A vector without some of its lexemes.
fn without(vector: &Vector<'_>, places: &[usize]) -> SqlResult<Datum> {
    let mut out = Writer::default();
    for (n, lexeme) in vector.iter().enumerate() {
        if places.binary_search(&n).is_err() {
            out.copy(&lexeme);
        }
    }
    out.finish()
}

fn delete_str(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let vector = Vector::new(call.arg(0)?)?;
    match vector.search(call.arg_bytes(1)?) {
        Ok(place) => without(&vector, &[place]).map(Some),
        Err(_) => Ok(Some(call.arg(0)?.clone())),
    }
}

fn delete_arr(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let vector = Vector::new(call.arg(0)?)?;
    let places = places_of(s, &vector, call.arg(1)?)?;
    without(&vector, &places).map(Some)
}

/// The text of a lexeme.
fn text(word: &[u8]) -> Datum {
    Datum::bytes(word)
}

fn unnest(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let numbers = layout_of(s, pg_type::INT2OID)?;
        let desc = TupleDesc::new(vec![
            Attribute::new("lexeme", pg_type::TEXTOID, -1, DEFAULT_COLLATION_OID),
            Attribute::new("positions", pg_type::INT2ARRAYOID, -1, Oid::INVALID),
            Attribute::new("weights", pg_type::TEXTARRAYOID, -1, DEFAULT_COLLATION_OID),
        ]);
        let mut rows = Vec::new();
        for lexeme in Vector::new(call.arg(0)?)?.iter() {
            let (mut places, mut weights) = (None, None);
            if lexeme.has_places() {
                let at = lexeme.places().map(|p| Some((p.at() as i16).into())).collect();
                places = Some(to_value(&Array::vector(pg_type::INT2OID, at), numbers)?);
                let letter = |p: Place| Some(text(&[b'D' - p.weight()]));
                weights = Some(text_array(lexeme.places().map(letter).collect())?);
            }
            let row = Row(vec![Some(text(lexeme.word)), places, weights]);
            rows.push(anonymous(s, &desc, row).map(Some));
        }
        Ok(rows.into_iter())
    })
}

fn to_array(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let words = Vector::new(call.arg(0)?)?.iter().map(|l| Some(text(l.word))).collect();
    text_array(words).map(Some)
}

fn null(what: &str) -> SqlError {
    SqlError::new(states::NULL_VALUE_NOT_ALLOWED, format!("{what} array may not contain nulls"))
}

fn from_array(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let given = elements(s, call.arg(0)?)?;
    let mut words = Vec::with_capacity(given.len());
    for word in &given {
        let word = word.as_ref().ok_or_else(|| null("lexeme"))?.as_bytes()?;
        if word.is_empty() {
            let message = "lexeme array may not contain empty strings";
            return Err(SqlError::new(states::ZERO_LENGTH_CHARACTER_STRING, message));
        }
        if word.len() > MAX_WORD {
            return Err(word_too_long(word.len()));
        }
        words.push(word);
    }
    words.sort_unstable();
    words.dedup();
    let mut out = Writer::default();
    words.iter().for_each(|word| out.push(word, None::<[Place; 0]>));
    out.finish().map(Some)
}

fn filter(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut wanted = 0;
    for letter in elements(s, call.arg(1)?)? {
        wanted |= 1 << weight(letter.ok_or_else(|| null("weight"))?.as_char()?)?;
    }
    let mut out = Writer::default();
    for lexeme in Vector::new(call.arg(0)?)?.iter() {
        let places: Vec<Place> = lexeme.places().filter(|p| p.bit() & wanted != 0).collect();
        if !places.is_empty() {
            out.push(lexeme.word, Some(places));
        }
    }
    out.finish().map(Some)
}

/// Adds the places of a lexeme of the second vector after those it has already, moved past the first vector.
fn add_places(places: &mut Vec<Place>, more: impl Iterator<Item = Place>, last: u16) {
    for place in more {
        let full = places.len() >= MAX_PLACES;
        if full || places.last().is_some_and(|p| p.at() == MAX_PLACE - 1) {
            break;
        }
        let at = limited(i32::from(place.at()) + i32::from(last));
        places.push(Place::new(at, place.weight()));
    }
}

fn concat(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (first, second) = (Vector::new(call.arg(0)?)?, Vector::new(call.arg(1)?)?);
    let last = first.iter().flat_map(|l| l.places()).map(Place::at).max().unwrap_or(0);
    let mut out = Writer::default();
    let (mut a, mut b) = (first.iter().peekable(), second.iter().peekable());
    loop {
        let order = match (a.peek(), b.peek()) {
            (Some(a), Some(b)) => a.word.cmp(b.word),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => break,
        };
        let from_first = if order.is_le() { a.next() } else { None };
        let from_second = if order.is_ge() { b.next() } else { None };
        let Some(word) = from_first.or(from_second).map(|l| l.word) else { break };
        let kept = from_first.is_some_and(|l| l.has_places());
        let mut places: Vec<Place> = from_first.iter().flat_map(|l| l.places()).collect();
        if let Some(more) = &from_second {
            add_places(&mut places, more.places(), last);
        }
        out.push(word, (kept || !places.is_empty()).then_some(places));
    }
    out.finish().map(Some)
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&compare! {
        "tsvector_lt" => |o: std::cmp::Ordering| o.is_lt();
        "tsvector_le" => |o: std::cmp::Ordering| o.is_le();
        "tsvector_eq" => |o: std::cmp::Ordering| o.is_eq();
        "tsvector_ge" => |o: std::cmp::Ordering| o.is_ge();
        "tsvector_gt" => |o: std::cmp::Ordering| o.is_gt();
        "tsvector_ne" => |o: std::cmp::Ordering| o.is_ne();
        "tsvector_cmp" => |o: std::cmp::Ordering| o as i32;
    });
    table.add(&[
        ("tsvector_strip", strip),
        ("tsvector_length", length),
        ("tsvector_setweight", setweight),
        ("tsvector_setweight_by_filter", setweight_by_filter),
        ("tsvector_delete_str", delete_str),
        ("tsvector_delete_arr", delete_arr),
        ("tsvector_unnest", unnest),
        ("tsvector_to_array", to_array),
        ("array_to_tsvector", from_array),
        ("tsvector_filter", filter),
        ("tsvector_concat", concat),
    ]);
}
