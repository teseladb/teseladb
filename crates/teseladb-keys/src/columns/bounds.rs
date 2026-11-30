//! The bounds of a column, by the type of its values (025, the original's `AggregateStatistics`
//! for `min` and `max`): what a block keeps of each field with a column when the writer keeps
//! bounds ([`super::Pieces::bounds`]), so that a statement takes the least and the greatest value
//! of a SQL column in a block without reading its cells.
//!
//! A SQL column takes, from the values of a field, those of the types its type converts (an
//! `Int64` column the 32- and 64-bit integers, a `Float64` one those and the doubles, a
//! `Timestamp` one the dates...) and leaves the others NULL. The least value of the column in a
//! block is then the least, after conversion, of the least values of the types it takes, which
//! the block keeps type by type; a type the column turns into text, or one this record keeps no
//! bounds of, is only marked present, and the reader of the bounds declines.
//!
//! ```text
//! bounds  := kinds(u8) · [ints] · [doubles] · [dates] · [booleans] · [strings]
//! ints    := min(i64 LE) · max(i64 LE)              kind bit 0: 32- and 64-bit integers
//! doubles := min(f64 LE) · max(f64 LE)              kind bit 1: doubles other than NaN
//! dates   := min(i64 LE) · max(i64 LE)              kind bit 3: dates, milliseconds
//! booleans:= min(u8) · max(u8)                      kind bit 4
//! strings := min(bytes) · max(bytes)                kind bit 5: in the order of their bytes
//! ```
//!
//! Kind bit 2 marks a NaN, bit 6 a decimal, bit 7 a value of any other type; null and undefined
//! are no value (a SQL column takes them as NULL). The doubles are ordered as
//! [`f64::total_cmp`] orders them, the order SQL's `min` and `max` follow: `-0.0` before `0.0`,
//! so the doubles' bounds already say which zero is a least or a greatest value.
//!
//! A NaN has a place of its own in that order (one with its sign bit below every number, one
//! without it above every number, and among NaNs the order of their bits), so the block keeps
//! the least and the greatest NaN too, after the bounds, when it holds one:
//!
//! ```text
//! nans    := min(u64 LE) · max(u64 LE)              the bits of the least and greatest NaN
//! ```
//!
//! Bounds written with the NaNs are tagged apart in the block (`field_bounds := 2 · Bounds ·
//! nans`), so the bounds of a block without a NaN are written as before; bounds that mark a NaN
//! without them (an earlier writer) say there is one but not which, and a `Float64` column
//! declines them.

use teseladb_bson::{RawDoc, RawValue};

use super::{BadColumns, get_varint, put_varint, take};

const INTS: u8 = 1;
const DOUBLES: u8 = 2;
const NAN: u8 = 4;
const DATES: u8 = 8;
const BOOLEANS: u8 = 16;
const STRINGS: u8 = 32;
const DECIMALS: u8 = 64;
const OTHERS: u8 = 128;

/// The least and the greatest value of each type among the values of a column.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bounds {
    /// Of the 32- and 64-bit integers.
    pub ints: Option<(i64, i64)>,
    /// Of the doubles other than NaN, as [`f64::total_cmp`] orders them.
    pub doubles: Option<(f64, f64)>,
    /// A double is NaN.
    pub nan: bool,
    /// The bits of the least and the greatest NaN, as [`f64::total_cmp`] orders them, when every
    /// NaN of the values is known; `None` with `nan` when bounds of an earlier writer marked a
    /// NaN without them.
    pub nans: Option<(u64, u64)>,
    /// Of the dates, in milliseconds since 1970.
    pub dates: Option<(i64, i64)>,
    /// Of the booleans.
    pub booleans: Option<(bool, bool)>,
    /// Of the strings, in the order of their bytes.
    pub strings: Option<(String, String)>,
    /// A value is a decimal.
    pub decimals: bool,
    /// A value is of a type none of the above is (an `ObjectId`, binary data...).
    pub others: bool,
}

/// Whether the NaN of bits `a` comes before the one of bits `b` in the doubles' total order.
fn nan_less(a: u64, b: u64) -> bool {
    f64::from_bits(a).total_cmp(&f64::from_bits(b)).is_lt()
}

fn widen<T: Copy>(bounds: &mut Option<(T, T)>, v: T, less: impl Fn(T, T) -> bool) {
    *bounds = Some(match *bounds {
        None => (v, v),
        Some((lo, hi)) => (if less(v, lo) { v } else { lo }, if less(hi, v) { v } else { hi }),
    });
}

impl Bounds {
    /// Takes `value` into the bounds.
    pub fn add(&mut self, value: &RawValue<'_>) {
        match value {
            RawValue::Null | RawValue::Undefined => {}
            RawValue::Int32(v) => widen(&mut self.ints, i64::from(*v), |a, b| a < b),
            RawValue::Int64(v) => widen(&mut self.ints, *v, |a, b| a < b),
            RawValue::Double(v) if v.is_nan() => self.add_nan(v.to_bits()),
            RawValue::Double(v) => widen(&mut self.doubles, *v, |a, b| a.total_cmp(&b).is_lt()),
            RawValue::DateTime(v) => widen(&mut self.dates, *v, |a, b| a < b),
            RawValue::Boolean(v) => widen(&mut self.booleans, *v, |a, b| !a & b),
            RawValue::String(s) => match &mut self.strings {
                None => self.strings = Some(((*s).to_owned(), (*s).to_owned())),
                Some((lo, hi)) => {
                    if *s < lo.as_str() {
                        *lo = (*s).to_owned();
                    }
                    if *s > hi.as_str() {
                        *hi = (*s).to_owned();
                    }
                }
            },
            RawValue::Decimal128(_) => self.decimals = true,
            _ => self.others = true,
        }
    }

    /// Whether every NaN of the values is in [`Bounds::nans`]: none is NaN, or the least and the
    /// greatest NaN are kept.
    #[must_use]
    pub fn nans_known(&self) -> bool {
        !self.nan || self.nans.is_some()
    }

    /// Takes a NaN of bits `bits` into the bounds.
    fn add_nan(&mut self, bits: u64) {
        if self.nans_known() {
            widen(&mut self.nans, bits, nan_less);
        }
        self.nan = true;
    }

    /// The bounds of the values of `doc`, a document of values each with an empty name.
    #[must_use]
    pub fn of(doc: RawDoc<'_>) -> Bounds {
        let mut bounds = Bounds::default();
        for (_, value) in doc.iter() {
            bounds.add(&value);
        }
        bounds
    }

    /// The bounds of the values of this column and of `other`'s together.
    pub fn merge(&mut self, other: &Bounds) {
        if let Some((lo, hi)) = other.ints {
            widen(&mut self.ints, lo, |a, b| a < b);
            widen(&mut self.ints, hi, |a, b| a < b);
        }
        if let Some((lo, hi)) = other.doubles {
            widen(&mut self.doubles, lo, |a, b| a.total_cmp(&b).is_lt());
            widen(&mut self.doubles, hi, |a, b| a.total_cmp(&b).is_lt());
        }
        if let Some((lo, hi)) = other.dates {
            widen(&mut self.dates, lo, |a, b| a < b);
            widen(&mut self.dates, hi, |a, b| a < b);
        }
        if let Some((lo, hi)) = other.booleans {
            widen(&mut self.booleans, lo, |a, b| !a & b);
            widen(&mut self.booleans, hi, |a, b| !a & b);
        }
        if let Some((lo, hi)) = &other.strings {
            match &mut self.strings {
                None => self.strings = Some((lo.clone(), hi.clone())),
                Some((l, h)) => {
                    if lo < l {
                        l.clone_from(lo);
                    }
                    if hi > h {
                        h.clone_from(hi);
                    }
                }
            }
        }
        match (self.nans_known(), other.nans_known(), other.nans) {
            (true, true, Some((lo, hi))) => {
                widen(&mut self.nans, lo, nan_less);
                widen(&mut self.nans, hi, nan_less);
            }
            (true, true, None) => {}
            // A NaN of either side not known: which NaN is least or greatest is not either.
            _ => self.nans = None,
        }
        self.nan |= other.nan;
        self.decimals |= other.decimals;
        self.others |= other.others;
    }

    /// Whether the bounds are written with the least and the greatest NaN after them (tag 2 of
    /// the block's bounds section).
    pub(crate) fn with_nans(&self) -> bool {
        self.nan && self.nans.is_some()
    }

    /// Writes the bounds, and the NaNs after them when [`Bounds::with_nans`].
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        let kinds = (u8::from(self.ints.is_some()) * INTS)
            | (u8::from(self.doubles.is_some()) * DOUBLES)
            | (u8::from(self.nan) * NAN)
            | (u8::from(self.dates.is_some()) * DATES)
            | (u8::from(self.booleans.is_some()) * BOOLEANS)
            | (u8::from(self.strings.is_some()) * STRINGS)
            | (u8::from(self.decimals) * DECIMALS)
            | (u8::from(self.others) * OTHERS);
        out.push(kinds);
        if let Some((lo, hi)) = self.ints {
            out.extend_from_slice(&lo.to_le_bytes());
            out.extend_from_slice(&hi.to_le_bytes());
        }
        if let Some((lo, hi)) = self.doubles {
            out.extend_from_slice(&lo.to_le_bytes());
            out.extend_from_slice(&hi.to_le_bytes());
        }
        if let Some((lo, hi)) = self.dates {
            out.extend_from_slice(&lo.to_le_bytes());
            out.extend_from_slice(&hi.to_le_bytes());
        }
        if let Some((lo, hi)) = self.booleans {
            out.push(u8::from(lo));
            out.push(u8::from(hi));
        }
        if let Some((lo, hi)) = &self.strings {
            for s in [lo, hi] {
                put_varint(out, s.len() as u64);
                out.extend_from_slice(s.as_bytes());
            }
        }
        if let (true, Some((lo, hi))) = (self.with_nans(), self.nans) {
            out.extend_from_slice(&lo.to_le_bytes());
            out.extend_from_slice(&hi.to_le_bytes());
        }
    }

    /// Reads what [`Bounds::put`] wrote, with the NaNs after the bounds when `with_nans`,
    /// checked: each least value at most its greatest one, and the NaNs NaNs of a block that marks
    /// one.
    pub(crate) fn get(b: &[u8], at: &mut usize, with_nans: bool) -> Result<Bounds, BadColumns> {
        let kinds = *take(b, at, 1)?.first().ok_or(BadColumns)?;
        let word = |at: &mut usize| -> Result<[u8; 8], BadColumns> {
            take(b, at, 8)?.try_into().map_err(|_| BadColumns)
        };
        let mut out = Bounds {
            nan: kinds & NAN != 0,
            decimals: kinds & DECIMALS != 0,
            others: kinds & OTHERS != 0,
            ..Bounds::default()
        };
        if kinds & INTS != 0 {
            out.ints = Some((i64::from_le_bytes(word(at)?), i64::from_le_bytes(word(at)?)));
        }
        if kinds & DOUBLES != 0 {
            let (lo, hi) = (f64::from_le_bytes(word(at)?), f64::from_le_bytes(word(at)?));
            if lo.is_nan() || hi.is_nan() {
                return Err(BadColumns);
            }
            out.doubles = Some((lo, hi));
        }
        if kinds & DATES != 0 {
            out.dates = Some((i64::from_le_bytes(word(at)?), i64::from_le_bytes(word(at)?)));
        }
        if kinds & BOOLEANS != 0 {
            let pair = take(b, at, 2)?;
            if pair.iter().any(|v| *v > 1) {
                return Err(BadColumns);
            }
            out.booleans = Some((pair[0] == 1, pair[1] == 1));
        }
        if kinds & STRINGS != 0 {
            let mut text = || -> Result<String, BadColumns> {
                let len = usize::try_from(get_varint(b, at)?).map_err(|_| BadColumns)?;
                let s = std::str::from_utf8(take(b, at, len)?).map_err(|_| BadColumns)?;
                Ok(s.to_owned())
            };
            let lo = text()?;
            let hi = text()?;
            out.strings = Some((lo, hi));
        }
        if with_nans {
            let (lo, hi) = (u64::from_le_bytes(word(at)?), u64::from_le_bytes(word(at)?));
            let both_nan = f64::from_bits(lo).is_nan() && f64::from_bits(hi).is_nan();
            if !out.nan || !both_nan || nan_less(hi, lo) {
                return Err(BadColumns);
            }
            out.nans = Some((lo, hi));
        }
        let ordered = out.ints.is_none_or(|(lo, hi)| lo <= hi)
            && out.doubles.is_none_or(|(lo, hi)| lo.total_cmp(&hi).is_le())
            && out.dates.is_none_or(|(lo, hi)| lo <= hi)
            && out.booleans.is_none_or(|(lo, hi)| lo <= hi)
            && out.strings.as_ref().is_none_or(|(lo, hi)| lo <= hi);
        match ordered {
            true => Ok(out),
            false => Err(BadColumns),
        }
    }
}
