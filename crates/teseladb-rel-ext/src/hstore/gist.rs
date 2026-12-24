//! The class of operators for GiST: the key is a signature of the keys and the values.

use teseladb_hash::crc32;
use teseladb_rel_core::index_support::{GistConsistent, context};
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult};

use super::value::Pairs;
use super::{Strategy, keys};
use crate::signature::{self, Class, Signature};
use crate::support::IntOption;

pub(super) const CLASS: Class =
    Class { length: IntOption { name: "siglen", default: 16, min: 1, max: 2024 }, balance: 0.0001 };

/// The operator `@`, which the class had for the same as `@>` until the version 1.8.
const OLD_CONTAINS: i16 = 13;

/// The bit of a key or of a value.
fn bit(text: &[u8], length: usize) -> usize {
    crc32(text) as usize % (length * 8)
}

pub(super) fn compress(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    CLASS.compress(c, |value, length| {
        let mut bits = vec![0; length];
        for (key, value) in Pairs::new(value)?.iter() {
            for text in [Some(key), value].into_iter().flatten() {
                signature::set(&mut bits, bit(text, length));
            }
        }
        Ok(bits)
    })
}

pub(super) fn consistent(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = true;
    let Signature::Bits(bits) = Signature::read(&data.key)? else { return Ok(Some(true.into())) };
    let has = |text: &[u8]| signature::has(&bits, bit(text, bits.len()));
    let number = c.arg_i16(2)?;
    let strategy =
        if number == OLD_CONTAINS { Some(Strategy::Contains) } else { Strategy::of(number) };
    let unknown = || SqlError::internal(format!("Unsupported strategy number: {number}"));
    let query = c.arg(1)?;
    let possible = match strategy.ok_or_else(unknown)? {
        Strategy::Contains => {
            Pairs::new(query)?.iter().all(|(key, value)| has(key) && value.is_none_or(has))
        }
        Strategy::Exists => has(query.as_bytes()?),
        Strategy::ExistsAny => {
            keys(query)?.values.iter().flatten().any(|k| k.as_bytes().is_ok_and(has))
        }
        Strategy::ExistsAll => {
            keys(query)?.values.iter().flatten().all(|k| k.as_bytes().is_ok_and(has))
        }
    };
    Ok(Some(possible.into()))
}
