//! How well a text matches a query. Translated from utils/adt/tsrank.c of the reference (see NOTICE).

use std::collections::BTreeSet;

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::query::execute::{Check, Flags, Places, Ternary};
use super::query::{Item, Op, Operand, Query};
use super::vector::{Lexeme, MAX_PLACE, Place, Vector};
use crate::array::take_apart;

/// The weights of a place, from `D` to `A`.
type Weights = [f32; 4];
const DEFAULT: Weights = [0.1, 0.2, 0.4, 1.0];

const BY_LOG_LENGTH: i32 = 0x01;
const BY_LENGTH: i32 = 0x02;
const BY_DISTANCE: i32 = 0x04;
const BY_WORDS: i32 = 0x08;
const BY_LOG_WORDS: i32 = 0x10;
const BY_ITSELF: i32 = 0x20;

/// The limit of the sum of 1/i².
const SQUARES: f64 = 1.64493406685;

/// How much two words this far apart count.
fn closeness(distance: i32) -> f32 {
    if distance > 100 {
        return 1e-30;
    }
    (1.0 / (1.005 + 0.05 * (f64::from(distance as f32) / 1.5 - 2.0).exp())) as f32
}

/// How many words the text had.
fn words(vector: &Vector<'_>) -> usize {
    vector.iter().map(|l| l.places().len().max(1)).sum()
}

/// The words of a query, in order and once each. Of those that are the same, one is taken.
fn operands<'a>(query: &Query<'a>) -> Vec<Operand<&'a [u8]>> {
    let mut found: Vec<Operand<&[u8]>> = Vec::new();
    for item in query.items() {
        if let Item::Operand(operand) = item {
            found.push(operand);
        }
    }
    crate::support::qsort::qsort(&mut found, &|a, b| a.word.cmp(b.word));
    found.dedup_by(|a, b| a.word == b.word);
    found
}

fn places_or(lexeme: &Lexeme<'_>, without: Place) -> Vec<Place> {
    if lexeme.has_places() { lexeme.places().collect() } else { vec![without] }
}

fn rank_and(w: &Weights, vector: &Vector<'_>, query: &Query<'_>) -> f32 {
    let items = operands(query);
    if items.len() < 2 {
        return rank_or(w, vector, query);
    }
    let unknown = Place::new(MAX_PLACE - 1, 0);
    // Of each word, whether its places are known and which they are.
    let mut seen: Vec<Option<(bool, Vec<Place>)>> = Vec::new();
    let mut rank = -1.0_f32;
    for item in &items {
        let mut last = None;
        for n in vector.matches(item.word, item.prefix) {
            let lexeme = vector.get(n);
            let here = (lexeme.has_places(), places_or(&lexeme, unknown));
            for (known, others) in seen.iter().flatten() {
                for a in &here.1 {
                    for b in others {
                        let mut distance = i32::from(a.at()).abs_diff(i32::from(b.at())) as i32;
                        if distance == 0 && here.0 && *known {
                            continue;
                        }
                        if distance == 0 {
                            distance = i32::from(MAX_PLACE);
                        }
                        let weights = w[usize::from(a.weight())] * w[usize::from(b.weight())];
                        let pair = f64::from(weights * closeness(distance)).sqrt() as f32;
                        rank = if rank < 0.0 {
                            pair
                        } else {
                            (1.0 - (1.0 - f64::from(rank)) * (1.0 - f64::from(pair))) as f32
                        };
                    }
                }
            }
            last = Some(here);
        }
        seen.push(last);
    }
    rank
}

fn rank_or(w: &Weights, vector: &Vector<'_>, query: &Query<'_>) -> f32 {
    let items = operands(query);
    let mut rank = 0.0_f32;
    for item in &items {
        for n in vector.matches(item.word, item.prefix) {
            // Each time the word is there counts less than the one before, but the one with the highest weight goes first.
            let (mut sum, mut highest, mut highest_at) = (0.0_f32, -1.0_f32, 0);
            for (at, place) in places_or(&vector.get(n), Place(0)).into_iter().enumerate() {
                let weight = w[usize::from(place.weight())];
                sum += weight / ((at + 1) * (at + 1)) as f32;
                if weight > highest {
                    (highest, highest_at) = (weight, at);
                }
            }
            let part = sum - highest / ((highest_at + 1) * (highest_at + 1)) as f32 + highest;
            rank = (f64::from(rank) + f64::from(part) / SQUARES) as f32;
        }
    }
    if items.is_empty() { rank } else { rank / items.len() as f32 }
}

fn log2(n: usize) -> f64 {
    (n as f64).ln() / 2.0_f64.ln()
}

fn rank(w: &Weights, vector: &Vector<'_>, query: &Query<'_>, method: i32) -> f32 {
    if vector.is_empty() || query.is_empty() {
        return 0.0;
    }
    let together = matches!(query.item(0), Item::Operator { op: Op::And | Op::Phrase, .. });
    let mut rank = if together { rank_and(w, vector, query) } else { rank_or(w, vector, query) };
    if rank < 0.0 {
        rank = 1e-20;
    }
    if method & BY_LOG_LENGTH != 0 {
        rank = (f64::from(rank) / log2(words(vector) + 1)) as f32;
    }
    if method & BY_LENGTH != 0 {
        rank /= words(vector) as f32;
    }
    if method & BY_WORDS != 0 {
        rank /= vector.len() as f32;
    }
    if method & BY_LOG_WORDS != 0 {
        rank = (f64::from(rank) / log2(vector.len() + 1)) as f32;
    }
    if method & BY_ITSELF != 0 {
        rank /= rank + 1.0;
    }
    rank
}

/// A place of the text with words of the query, and which they are.
struct Spot {
    place: Place,
    items: Vec<usize>,
}

/// The words of the query seen in a part of the text.
struct Seen {
    places: Vec<Vec<u16>>,
    backward: bool,
}

impl Seen {
    fn new(items: usize, backward: bool) -> Seen {
        Seen { places: vec![Vec::new(); items], backward }
    }

    fn add(&mut self, spot: &Spot) {
        for n in &spot.items {
            let places = &mut self.places[*n];
            if places.last() != Some(&spot.place.at()) {
                places.push(spot.place.at());
            }
        }
    }
}

impl Check for Seen {
    fn check(
        &mut self,
        _: &mut Session,
        n: usize,
        _: &Operand<&[u8]>,
        out: Option<&mut Places>,
    ) -> SqlResult<Ternary> {
        let places = &self.places[n];
        if places.is_empty() {
            return Ok(Ternary::No);
        }
        if let Some(out) = out {
            out.at.clone_from(places);
            if self.backward {
                out.at.reverse();
            }
        }
        Ok(Ternary::Yes)
    }
}

/// A part of the text that matches the query: its first and its last spots.
struct Cover {
    first: usize,
    last: usize,
}

/// The next cover that starts at a spot or after it, and where to look for the one that follows.
fn next_cover(
    s: &mut Session,
    spots: &[Spot],
    query: &Query<'_>,
    mut from: usize,
) -> SqlResult<Option<(Cover, usize)>> {
    let holds = |s: &mut Session, seen: &mut Seen, spot: &Spot| -> SqlResult<bool> {
        seen.add(spot);
        Ok(query.execute(s, Flags::default(), seen)? != Ternary::No)
    };
    loop {
        // Forward to where it matches, and from there back to where it does again.
        let mut seen = Seen::new(query.len(), false);
        let mut last = None;
        for (n, spot) in spots.iter().enumerate().skip(from) {
            if holds(s, &mut seen, spot)? {
                last = Some(n);
                break;
            }
        }
        let Some(last) = last.filter(|n| spots[*n].place.at() > 0) else { return Ok(None) };
        let mut seen = Seen::new(query.len(), true);
        for first in (from..=last).rev() {
            if holds(s, &mut seen, &spots[first])? {
                return Ok(Some((Cover { first, last }, first + 1)));
            }
        }
        from += 1;
    }
}

/// The places of the text with words of the query.
fn spots(vector: &Vector<'_>, query: &Query<'_>) -> Vec<Spot> {
    let mut found = BTreeSet::new();
    for (n, item) in query.items().enumerate() {
        let Item::Operand(word) = item else { continue };
        for entry in vector.matches(word.word, word.prefix) {
            for place in vector.get(entry).places() {
                if word.weights == 0 || place.bit() & word.weights != 0 {
                    found.insert((place.at(), place.weight(), entry, n));
                }
            }
        }
    }
    let mut spots: Vec<Spot> = Vec::new();
    let mut before = None;
    for (at, weight, entry, n) in found {
        match spots.last_mut() {
            Some(spot) if before == Some((at, weight, entry)) => spot.items.push(n),
            _ => spots.push(Spot { place: Place::new(at, weight), items: vec![n] }),
        }
        before = Some((at, weight, entry));
    }
    spots
}

fn out_of_range() -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, "weight out of range")
}

fn rank_cover(
    s: &mut Session,
    w: &Weights,
    vector: &Vector<'_>,
    query: &Query<'_>,
    method: i32,
) -> SqlResult<f32> {
    let inverse = w.map(|w| 1.0 / f64::from(w));
    let spots = spots(vector, query);
    let (mut rank, mut distances, mut before) = (0.0_f64, 0.0, 0.0);
    let (mut from, mut covers) = (0, 0);
    while let Some((cover, next)) = next_cover(s, &spots, query, from)? {
        from = next;
        let inside = &spots[cover.first..=cover.last];
        let sum: f64 =
            inside.iter().fold(0.0, |sum, s| sum + inverse[usize::from(s.place.weight())]);
        let [first, last] = [cover.first, cover.last].map(|n| i32::from(spots[n].place.at()));
        let extent = (cover.last - cover.first) as i32;
        // The places stop at a limit, so a cover can have more words than places: half of them are taken as noise.
        let noise = Some(last - first - extent).filter(|n| *n >= 0).unwrap_or(extent / 2);
        rank += (inside.len() as f64 / sum) / f64::from(1 + noise);
        let middle = f64::from(first + last) / 2.0;
        if covers > 0 && middle > before {
            distances += 1.0 / (middle - before);
        }
        before = middle;
        covers += 1;
    }
    if spots.is_empty() {
        return Ok(0.0);
    }
    if method & BY_LOG_LENGTH != 0 {
        rank /= ((words(vector) + 1) as f64).ln();
    }
    if method & BY_LENGTH != 0 {
        rank /= words(vector) as f64;
    }
    if method & BY_DISTANCE != 0 && covers > 0 && distances > 0.0 {
        rank /= f64::from(covers) / distances;
    }
    if method & BY_WORDS != 0 {
        rank /= vector.len() as f64;
    }
    if method & BY_LOG_WORDS != 0 {
        rank /= log2(vector.len() + 1);
    }
    if method & BY_ITSELF != 0 {
        rank /= rank + 1.0;
    }
    Ok(rank as f32)
}

/// The weights of an array; a negative one is the default.
fn weights(s: &mut Session, value: &Datum) -> SqlResult<Weights> {
    let (array, _) = take_apart(s, value)?;
    let wrong = |what: &str| SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, what.to_owned());
    if array.lengths.len() != 1 {
        return Err(wrong("array of weight must be one-dimensional"));
    }
    if array.values.len() < DEFAULT.len() {
        return Err(wrong("array of weight is too short"));
    }
    if array.values.contains(&None) {
        let message = "array of weight must not contain nulls";
        return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
    }
    let mut weights = DEFAULT;
    for (weight, given) in weights.iter_mut().zip(array.values.iter().flatten()) {
        let given = given.as_f32()?;
        if given >= 0.0 {
            *weight = given;
        }
        if *weight > 1.0 {
            return Err(out_of_range());
        }
    }
    Ok(weights)
}

/// The function with or without the weights before the vector and the method after the query.
fn ranked(
    s: &mut Session,
    call: &FnCall<'_>,
    (weighted, with_method, by_cover): (bool, bool, bool),
) -> SqlResult<Option<Datum>> {
    let first = usize::from(weighted);
    let w = if weighted { weights(s, call.arg(0)?)? } else { DEFAULT };
    let (vector, query) = (Vector::new(call.arg(first)?)?, Query::new(call.arg(first + 1)?)?);
    let method = if with_method { call.arg_i32(first + 2)? } else { 0 };
    let rank = if by_cover {
        rank_cover(s, &w, &vector, &query, method)?
    } else {
        rank(&w, &vector, &query, method)
    };
    Ok(Some(rank.into()))
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("ts_rank_wttf", |s, c| ranked(s, c, (true, true, false))),
        ("ts_rank_wtt", |s, c| ranked(s, c, (true, false, false))),
        ("ts_rank_ttf", |s, c| ranked(s, c, (false, true, false))),
        ("ts_rank_tt", |s, c| ranked(s, c, (false, false, false))),
        ("ts_rankcd_wttf", |s, c| ranked(s, c, (true, true, true))),
        ("ts_rankcd_wtt", |s, c| ranked(s, c, (true, false, true))),
        ("ts_rankcd_ttf", |s, c| ranked(s, c, (false, true, true))),
        ("ts_rankcd_tt", |s, c| ranked(s, c, (false, false, true))),
    ]);
}
