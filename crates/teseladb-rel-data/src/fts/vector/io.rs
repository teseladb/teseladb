//! The text and the binary form of a `tsvector`. Translated from utils/adt/tsvector.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use super::words::{Source, Words};
use super::{
    MAX_BYTES, MAX_PLACE, MAX_PLACES, MAX_WORD, Place, Vector, Writer, too_long, word_too_long,
};
use crate::support::wire::Message;
use crate::support::{Fail, Read, finish, soft};

/// The places in their order and once each, with the highest weight each one has.
fn in_order(mut places: Vec<Place>) -> Vec<Place> {
    if places.len() < 2 {
        return places;
    }
    places.sort_by_key(|p| p.at());
    let mut out: Vec<Place> = Vec::with_capacity(places.len());
    out.push(places[0]);
    for place in &places[1..] {
        let last = out.len() - 1;
        if place.at() != out[last].at() {
            out.push(*place);
            if out.len() >= MAX_PLACES || place.at() == MAX_PLACE - 1 {
                break;
            }
        } else if place.weight() > out[last].weight() {
            out[last] = *place;
        }
    }
    out
}

/// The vector of a text.
fn read(text: &str) -> Read<Datum> {
    let mut words = Words::new(text, Source::Vector);
    let mut found: Vec<(Vec<u8>, Vec<Place>)> = Vec::new();
    let mut bytes = 0;
    while let Some((word, places)) = words.read()? {
        if word.len() > MAX_WORD {
            return soft(word_too_long(word.len()));
        }
        if bytes > MAX_BYTES {
            return soft(too_long(bytes));
        }
        bytes += word.len();
        found.push((word, places));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.dedup_by(|next, kept| {
        let same = next.0 == kept.0;
        if same {
            kept.1.append(&mut next.1);
        }
        same
    });
    let mut out = Writer::default();
    for (word, places) in found {
        out.push(&word, (!places.is_empty()).then(|| in_order(places)));
    }
    out.finish().map_err(Fail::Soft)
}

fn tsvectorin(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let value = read(call.arg_str(0)?).map(Some);
    finish(call, value)
}

fn tsvectorout(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut out = Vec::new();
    for (n, lexeme) in Vector::new(call.arg(0)?)?.iter().enumerate() {
        if n > 0 {
            out.push(b' ');
        }
        quoted(lexeme.word, &mut out);
        for (n, place) in lexeme.places().enumerate() {
            out.push(if n == 0 { b':' } else { b',' });
            out.extend_from_slice(place.at().to_string().as_bytes());
            out.extend_from_slice([&b""[..], b"C", b"B", b"A"][usize::from(place.weight())]);
        }
    }
    Ok(Some(Datum::bytes(out)))
}

/// Writes a lexeme between quotes.
pub fn quoted(word: &[u8], out: &mut Vec<u8>) {
    out.push(b'\'');
    for b in word {
        if matches!(b, b'\'' | b'\\') {
            out.push(*b);
        }
        out.push(*b);
    }
    out.push(b'\'');
}

fn tsvectorsend(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let vector = Vector::new(call.arg(0)?)?;
    let mut out = (vector.len() as u32).to_be_bytes().to_vec();
    for lexeme in vector.iter() {
        out.extend_from_slice(lexeme.word);
        out.push(0);
        out.extend_from_slice(&(lexeme.places().len() as u16).to_be_bytes());
        for place in lexeme.places() {
            out.extend_from_slice(&place.0.to_be_bytes());
        }
    }
    Ok(Some(Datum::bytes(out)))
}

fn tsvectorrecv(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut message = Message::new(call.arg_bytes(0)?);
    let len = message.i32()?;
    if usize::try_from(len).is_ok_and(|len| len <= MAX_BYTES) {
        receive(&mut message, len).map(Some)
    } else {
        Err(SqlError::internal("invalid size of tsvector"))
    }
}

fn receive(message: &mut Message<'_>, len: i32) -> SqlResult<Datum> {
    let wrong = |what: &str| Err(SqlError::internal(format!("invalid tsvector: {what}")));
    let too_many = "maximum total lexeme length exceeded";
    let mut found: Vec<(&[u8], Vec<Place>)> = Vec::new();
    let mut bytes = 0_usize;
    for _ in 0..len {
        let word = message.string()?;
        let count = usize::from(message.u16()?);
        if word.is_empty() {
            return wrong("empty lexeme");
        }
        if word.len() > MAX_WORD {
            return wrong("lexeme too long");
        }
        if bytes > MAX_BYTES {
            return wrong(too_many);
        }
        if count > MAX_PLACES {
            return Err(SqlError::internal("unexpected number of tsvector positions"));
        }
        bytes += word.len();
        let mut places: Vec<Place> = Vec::with_capacity(count);
        for _ in 0..count {
            let place = Place(message.u16()?);
            if places.last().is_some_and(|last| place.at() <= last.at()) {
                return Err(SqlError::internal("position information is misordered"));
            }
            places.push(place);
        }
        if count > 0 {
            bytes = bytes.next_multiple_of(2) + 2 + 2 * count;
        }
        found.push((word, places));
    }
    if bytes > MAX_BYTES {
        return wrong(too_many);
    }
    let mut out = Writer::default();
    for (word, places) in found {
        out.push(word, (!places.is_empty()).then_some(places));
    }
    out.sort();
    out.finish()
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("tsvectorin", tsvectorin),
        ("tsvectorout", tsvectorout),
        ("tsvectorsend", tsvectorsend),
        ("tsvectorrecv", tsvectorrecv),
    ]);
}
