//! Range types: a pair of bounds over the values of another type. Translated from utils/adt/rangetypes.c of the reference
//! (see NOTICE).
//!
//! A range as a value is `type(u32) · lower bound · upper bound · flags(u8)`. A bound without a value, because the range is
//! empty or has no end on that side, is not written.

mod canonical;
mod fns;
mod io;
pub mod ops;
#[cfg(test)]
mod tests;

pub(crate) use fns::{bound_hash, hash, hash_extended};
pub use io::{EMPTY_TEXT, read_text, write_text};
pub(crate) use io::{receive, send};

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::ids::{pg_opclass, pg_range, pg_type};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnInfo, FnState, FnTable, HashMap, Oid, Session, SqlError, SqlResult,
    functions, states,
};

use crate::support::typcache::family_function;
use crate::support::{Fail, Func, Read, soft};

/// Adds the functions of the ranges.
pub fn register(table: &mut FnTable) {
    io::register(table);
    fns::register(table);
    canonical::register(table);
}

/// The range has no values.
pub const EMPTY: u8 = 0x01;
/// It has its lower bound.
pub const LOWER_INCLUSIVE: u8 = 0x02;
/// It has its upper bound.
pub const UPPER_INCLUSIVE: u8 = 0x04;
/// It has no lower bound.
pub const LOWER_INFINITE: u8 = 0x08;
/// It has no upper bound.
pub const UPPER_INFINITE: u8 = 0x10;
/// Some range below this entry of an index is empty.
pub const CONTAINS_EMPTY: u8 = 0x80;

/// One end of a range.
#[derive(Clone, Debug, PartialEq)]
pub struct Bound {
    /// Its value, or `None` when the range has no end there.
    pub value: Option<Datum>,
    /// Whether the value is in the range.
    pub inclusive: bool,
    /// Whether it is the lower one.
    pub lower: bool,
}

impl Bound {
    /// No end on that side.
    pub fn infinite(lower: bool) -> Bound {
        Bound { value: None, inclusive: false, lower }
    }

    /// The bound a range that ends where this one starts has, or the other way round.
    pub fn flipped(&self) -> Bound {
        Bound { value: self.value.clone(), inclusive: !self.inclusive, lower: !self.lower }
    }
}

/// A range taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Range {
    /// Its type.
    pub type_oid: Oid,
    /// Whether it has no values. The bounds say nothing then.
    pub empty: bool,
    /// Where it starts.
    pub lower: Bound,
    /// Where it ends.
    pub upper: Bound,
    /// The mark of an entry of an index over empty ranges.
    pub contains_empty: bool,
}

impl Range {
    /// The range without values.
    pub fn empty(type_oid: Oid) -> Range {
        Range {
            type_oid,
            empty: true,
            lower: Bound::infinite(true),
            upper: Bound::infinite(false),
            contains_empty: false,
        }
    }

    /// Its flags as they are stored and sent.
    pub fn flags(&self) -> u8 {
        let mut flags = if self.contains_empty { CONTAINS_EMPTY } else { 0 };
        if self.empty {
            return flags | EMPTY;
        }
        if self.lower.value.is_none() {
            flags |= LOWER_INFINITE;
        } else if self.lower.inclusive {
            flags |= LOWER_INCLUSIVE;
        }
        if self.upper.value.is_none() {
            flags |= UPPER_INFINITE;
        } else if self.upper.inclusive {
            flags |= UPPER_INCLUSIVE;
        }
        flags
    }

    /// The range as a value: its type, the bounds that have a value and its flags.
    pub fn to_datum(&self, info: &RangeInfo) -> SqlResult<Datum> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&self.type_oid.0.to_le_bytes());
        self.write_bounds(info.layout, &mut out)?;
        out.push(self.flags());
        Ok(Datum::from(out))
    }

    /// Appends the bounds that have a value.
    pub(crate) fn write_bounds(&self, layout: ElementLayout, out: &mut Vec<u8>) -> SqlResult<()> {
        if self.empty {
            return Ok(());
        }
        for value in [&self.lower.value, &self.upper.value].into_iter().flatten() {
            layout.write(value, out)?;
        }
        Ok(())
    }

    /// Reads the bounds the flags say there are.
    pub(crate) fn read_bounds(
        type_oid: Oid,
        flags: u8,
        layout: ElementLayout,
        r: &mut ByteReader<'_>,
    ) -> SqlResult<Range> {
        let mut out = Range::empty(type_oid);
        out.contains_empty = flags & CONTAINS_EMPTY != 0;
        out.empty = flags & EMPTY != 0;
        if out.empty {
            return Ok(out);
        }
        if flags & LOWER_INFINITE == 0 {
            out.lower.value = Some(layout.read(r)?);
            out.lower.inclusive = flags & LOWER_INCLUSIVE != 0;
        }
        if flags & UPPER_INFINITE == 0 {
            out.upper.value = Some(layout.read(r)?);
            out.upper.inclusive = flags & UPPER_INCLUSIVE != 0;
        }
        Ok(out)
    }

    /// Takes a range apart.
    pub fn from_datum(value: &Datum, info: &RangeInfo) -> SqlResult<Range> {
        let (flags, bytes) = value.as_bytes()?.split_last().ok_or_else(|| {
            SqlError::new(states::DATA_CORRUPTED, "a range does not have its flags")
        })?;
        let mut r = ByteReader::new(bytes);
        let type_oid = Oid(r.u32()?);
        Range::read_bounds(type_oid, *flags, info.layout, &mut r)
    }
}

/// The type a range or a multirange says it has.
pub fn type_of(value: &Datum) -> SqlResult<Oid> {
    ByteReader::new(value.as_bytes()?).u32().map(Oid)
}

/// What the operators need to know of a range type.
pub struct RangeInfo {
    /// The range type.
    pub type_oid: Oid,
    /// The type of its multiranges.
    pub multirange: Oid,
    /// The type of its bounds.
    pub subtype: Oid,
    /// The layout of the bounds.
    pub layout: ElementLayout,
    /// The collation that orders them.
    pub collation: Oid,
    /// The function that gives equal ranges one form, or 0.
    pub canonical: Oid,
    /// The function that measures the distance between two bounds, or 0.
    pub subdiff: Oid,
    compare: Rc<FnInfo>,
}

#[derive(Default)]
struct Cache {
    version: u64,
    types: HashMap<Oid, Rc<RangeInfo>>,
}

fn cached(s: &mut Session, type_oid: Oid, key: CacheId, what: &str) -> SqlResult<Rc<RangeInfo>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<Cache>();
    if cache.version != version {
        *cache = Cache { version, types: HashMap::default() };
    }
    if let Some(info) = cache.types.get(&type_oid) {
        return Ok(info.clone());
    }
    let Some(row) = s.lookup(key, &[type_oid.into()])? else {
        return Err(SqlError::internal(format!("type {type_oid} is not a {what} type")));
    };
    let subtype = row.oid(pg_range::RNGSUBTYPE)?;
    let class = s.need(CacheId::Claoid, &[row.oid(pg_range::RNGSUBOPC)?.into()])?;
    let (family, input) = (class.oid(pg_opclass::OPCFAMILY)?, class.oid(pg_opclass::OPCINTYPE)?);
    let compare = family_function(s, family, input, input, 1)?;
    if !compare.is_valid() {
        return Err(SqlError::internal(format!(
            "missing support function 1({input},{input}) in opfamily {family}"
        )));
    }
    let info = Rc::new(RangeInfo {
        type_oid: row.oid(pg_range::RNGTYPID)?,
        multirange: row.oid(pg_range::RNGMULTITYPID)?,
        subtype,
        layout: s.type_info(subtype)?.layout,
        collation: row.oid(pg_range::RNGCOLLATION)?,
        canonical: row.oid(pg_range::RNGCANONICAL)?,
        subdiff: row.oid(pg_range::RNGSUBDIFF)?,
        compare: s.function(compare)?,
    });
    s.slot::<Cache>().types.insert(type_oid, info.clone());
    Ok(info)
}

/// What is known of a range type.
pub fn range_info(s: &mut Session, type_oid: Oid) -> SqlResult<Rc<RangeInfo>> {
    cached(s, type_oid, CacheId::Rangetype, "range")
}

/// What is known of the ranges of a multirange type.
pub fn multirange_info(s: &mut Session, type_oid: Oid) -> SqlResult<Rc<RangeInfo>> {
    cached(s, type_oid, CacheId::Rangemultirange, "multirange")
}

/// A range value taken apart, with its type.
pub fn take_apart(s: &mut Session, value: &Datum) -> SqlResult<(Rc<RangeInfo>, Range)> {
    let info = range_info(s, type_of(value)?)?;
    let range = Range::from_datum(value, &info)?;
    Ok((info, range))
}

impl RangeInfo {
    /// Compares two values of the type of the bounds.
    pub fn compare_values(&self, s: &mut Session, a: &Datum, b: &Datum) -> SqlResult<Ordering> {
        let value = s.invoke(&mut FnCall {
            args: &[Some(a.clone()), Some(b.clone())],
            collation: self.collation,
            info: &self.compare,
            state: &mut FnState::default(),
        })?;
        let value = value.ok_or_else(|| {
            SqlError::internal(format!("function {} returned NULL", self.compare.oid))
        })?;
        Ok(value.as_i32()?.cmp(&0))
    }

    /// Compares the values of two bounds. No end is before or after everything.
    pub fn compare_bound_values(
        &self,
        s: &mut Session,
        a: &Bound,
        b: &Bound,
    ) -> SqlResult<Ordering> {
        Ok(match (&a.value, &b.value) {
            (None, None) if a.lower == b.lower => Ordering::Equal,
            (None, _) => before(a.lower),
            (_, None) => before(!b.lower),
            (Some(x), Some(y)) => self.compare_values(s, x, y)?,
        })
    }

    /// Compares two bounds: a lower one without its value goes after the value, and an upper one before.
    pub fn compare_bounds(&self, s: &mut Session, a: &Bound, b: &Bound) -> SqlResult<Ordering> {
        let order = self.compare_bound_values(s, a, b)?;
        if order.is_ne() || a.value.is_none() || b.value.is_none() {
            return Ok(order);
        }
        Ok(match (a.inclusive, b.inclusive) {
            (true, true) => Ordering::Equal,
            (false, false) if a.lower == b.lower => Ordering::Equal,
            (false, _) => before(!a.lower),
            (true, false) => before(b.lower),
        })
    }

    /// A range between two bounds as they are.
    pub(crate) fn plain(&self, s: &mut Session, lower: Bound, upper: Bound) -> Read<Range> {
        let order = self.compare_bound_values(s, &lower, &upper)?;
        if order.is_gt() {
            return soft(SqlError::new(
                states::DATA_EXCEPTION,
                "range lower bound must be less than or equal to range upper bound",
            ));
        }
        if order.is_eq() && !(lower.inclusive && upper.inclusive) {
            return Ok(Range::empty(self.type_oid));
        }
        let end = |b: Bound| Bound { inclusive: b.inclusive && b.value.is_some(), ..b };
        Ok(Range {
            empty: false,
            lower: end(lower),
            upper: end(upper),
            ..Range::empty(self.type_oid)
        })
    }

    /// A range between two bounds, in the form its type gives to equal ranges.
    pub fn make(&self, s: &mut Session, lower: Bound, upper: Bound) -> Read<Range> {
        let range = self.plain(s, lower, upper)?;
        if !self.canonical.is_valid() || range.empty {
            return Ok(range);
        }
        match self.canonical {
            functions::F_INT4RANGE_CANONICAL => return canonical::int4(s, self, range),
            functions::F_INT8RANGE_CANONICAL => return canonical::int8(s, self, range),
            functions::F_DATERANGE_CANONICAL => return canonical::date(s, self, range),
            _ => {}
        }
        let value = range.to_datum(self)?;
        let value = Func::new(s, self.canonical)?.read(s, &[Some(value)])?;
        let value = value.ok_or_else(|| {
            SqlError::internal(format!("function {} returned NULL", self.canonical))
        })?;
        Range::from_datum(&value, self).map_err(Fail::Hard)
    }
}

fn before(yes: bool) -> Ordering {
    if yes { Ordering::Less } else { Ordering::Greater }
}

/// Whether a type is a range type.
pub fn is_range(s: &mut Session, type_oid: Oid) -> SqlResult<bool> {
    Ok(s.type_info(type_oid)?.kind == pg_type::TYPTYPE_RANGE)
}
