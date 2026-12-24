//! The class of operators for GiST whose keys are signatures, for arrays with many different elements.

use teseladb_rel_core::index_support::{GistConsistent, context};
use teseladb_rel_core::{Datum, FnCall, Session, SqlResult};

use super::query::Query;
use super::{Strategy, ints};
use crate::signature::{self, Class, Signature};
use crate::support::IntOption;

pub(super) const CLASS: Class = Class {
    length: IntOption { name: "siglen", default: 252, min: 1, max: 2024 },
    balance: 0.00001,
};

/// The bit of an element.
fn bit(value: i32, length: usize) -> usize {
    value as u32 as usize % (length * 8)
}

fn sign(values: &[i32], length: usize) -> Vec<u8> {
    let mut bits = vec![0; length];
    values.iter().for_each(|v| signature::set(&mut bits, bit(*v, length)));
    bits
}

pub(super) fn compress(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    CLASS.compress(c, |array, length| Ok(sign(&ints::read(s, array)?, length)))
}

pub(super) fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<GistConsistent>(c)?;
    let mut data = support.set();
    data.recheck = true;
    let Signature::Bits(bits) = Signature::read(&data.key)? else { return Ok(Some(true.into())) };
    let has = |v: i32| signature::has(&bits, bit(v, bits.len()));
    let Some(strategy) = Strategy::of(c.arg_i16(2)?) else { return Ok(Some(false.into())) };
    if strategy == Strategy::Query {
        let matches = Query::from_datum(c.arg(1)?)?.matches(has, false)?;
        return Ok(Some(matches.into()));
    }
    let query = ints::read(s, c.arg(1)?)?;
    let possible = match strategy {
        Strategy::Overlap => query.into_iter().any(has),
        Strategy::Same if data.leaf => bits == sign(&query, bits.len()),
        // An empty array can be in any page.
        Strategy::Contained => {
            !data.leaf || bits.iter().zip(sign(&query, bits.len())).all(|(b, q)| b & !q == 0)
        }
        _ => query.into_iter().all(has),
    };
    Ok(Some(possible.into()))
}
