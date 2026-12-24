//! Multirange types: a list of ranges in order that neither overlap nor touch. Translated from utils/adt/multirangetypes.c of
//! the reference (see NOTICE).
//!
//! A multirange as a value is `type(u32) · count(u32) · flags of each range · bounds of each range`.

mod agg;
mod fns;
mod io;
pub mod ops;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::{Datum, FnTable, Oid, Session, SqlError, SqlResult, states};

use crate::range::{Range, RangeInfo, multirange_info, ops as ranges, type_of};
use crate::support::MAX_VALUE;
use crate::support::sort::try_sort;

/// Adds the functions of the multiranges.
pub fn register(table: &mut FnTable) {
    io::register(table);
    fns::register(table);
    agg::register(table);
}

/// A multirange taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Multirange {
    /// Its type.
    pub type_oid: Oid,
    /// Its ranges: none is empty.
    pub ranges: Vec<Range>,
}

impl Multirange {
    /// A multirange of some ranges in any order.
    pub fn new(s: &mut Session, info: &RangeInfo, ranges: Vec<Range>) -> SqlResult<Multirange> {
        let sorted = try_sort(ranges, |a, b| self::ranges::compare(s, info, a, b))?;
        let mut out: Vec<Range> = Vec::with_capacity(sorted.len());
        for range in sorted.into_iter().filter(|r| !r.empty) {
            let Some(last) = out.last_mut() else {
                out.push(range);
                continue;
            };
            if ranges::adjacent(s, info, last, &range)? {
                *last = ranges::union(s, info, last, &range, false)?;
            } else if ranges::is_before(s, info, last, &range)? {
                out.push(range);
            } else {
                *last = ranges::union(s, info, last, &range, true)?;
            }
        }
        Ok(Multirange { type_oid: info.multirange, ranges: out })
    }

    /// The multirange as a value.
    pub fn to_datum(&self, info: &RangeInfo) -> SqlResult<Datum> {
        let mut out = Vec::with_capacity(8 + self.ranges.len() * 16);
        out.extend_from_slice(&self.type_oid.0.to_le_bytes());
        out.extend_from_slice(&(self.ranges.len() as u32).to_le_bytes());
        out.extend(self.ranges.iter().map(Range::flags));
        for range in &self.ranges {
            range.write_bounds(info.layout, &mut out)?;
            if out.len() > MAX_VALUE {
                return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "multirange is too big"));
            }
        }
        Ok(Datum::from(out))
    }

    /// Takes a multirange apart.
    pub fn from_datum(value: &Datum, info: &RangeInfo) -> SqlResult<Multirange> {
        let mut r = ByteReader::new(value.as_bytes()?);
        let (type_oid, count) = (Oid(r.u32()?), r.u32()? as usize);
        let flags = r.take(count)?;
        let read = |f: &u8| Range::read_bounds(info.type_oid, *f, info.layout, &mut r);
        let ranges = flags.iter().map(read).collect::<SqlResult<_>>()?;
        Ok(Multirange { type_oid, ranges })
    }

    /// The range from its start to its end.
    pub fn span(&self, s: &mut Session, info: &RangeInfo) -> SqlResult<Range> {
        match self.ranges.as_slice() {
            [] => Ok(Range::empty(info.type_oid)),
            [one] => Ok(one.clone()),
            [first, .., last] => Ok(info.make(s, first.lower.clone(), last.upper.clone())?),
        }
    }
}

/// A multirange value taken apart, with the type of its ranges.
pub fn take_apart(s: &mut Session, value: &Datum) -> SqlResult<(Rc<RangeInfo>, Multirange)> {
    let info = multirange_info(s, type_of(value)?)?;
    let multirange = Multirange::from_datum(value, &info)?;
    Ok((info, multirange))
}
