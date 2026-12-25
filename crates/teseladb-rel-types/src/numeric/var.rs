//! Translated from utils/adt/numeric.c of the reference (see NOTICE): the value of a `numeric`, its bytes and how it is
//! rounded and compared.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, SqlError, SqlResult, states};

use crate::support::Arg;

/// The base of a digit.
pub const NBASE: i32 = 10_000;
/// Decimal digits in a digit.
pub const DEC_DIGITS: i32 = 4;
/// The largest scale of a value.
pub const DSCALE_MAX: i32 = 0x3fff;
/// The largest weight of a value.
pub const WEIGHT_MAX: i32 = i16::MAX as i32;
const ROUND_POWERS: [i32; 4] = [0, 1000, 100, 10];

/// What a number below zero has in its header.
pub(crate) const NEGATIVE: u16 = 0x4000;
const SHORT: u16 = 0x8000;
/// What a value that is not a number has in its header.
pub(crate) const NAN: u16 = 0xc000;
/// What infinity has in its header.
pub(crate) const POSITIVE_INFINITY: u16 = 0xd000;
/// What minus infinity has in its header.
pub(crate) const NEGATIVE_INFINITY: u16 = 0xf000;

/// Whether a value is a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// It is.
    Finite,
    /// `NaN`.
    NaN,
    /// `Infinity`, or `-Infinity` when it is negative.
    Infinity,
}

/// A `numeric`: digits in base 10000, the first one worth `10000 ^ weight`, and the decimals it is written with. It has
/// no zeros before its first digit nor after its last one, and zero has no digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numeric {
    /// Whether it is a number.
    pub kind: Kind,
    /// Whether it is below zero.
    pub negative: bool,
    /// The weight of its first digit.
    pub weight: i32,
    /// Decimals it is written with.
    pub dscale: i32,
    /// Its digits.
    pub digits: Vec<i16>,
}

/// The error of a value too large for the type.
#[cold]
pub(crate) fn overflow() -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "value overflows numeric format")
}

const fn special(kind: Kind, negative: bool) -> Numeric {
    Numeric { kind, negative, weight: 0, dscale: 0, digits: Vec::new() }
}

impl Numeric {
    /// Zero.
    pub const ZERO: Numeric = special(Kind::Finite, false);
    /// Not a number.
    pub const NAN: Numeric = special(Kind::NaN, false);
    /// Infinity.
    pub const INFINITY: Numeric = special(Kind::Infinity, false);
    /// Minus infinity.
    pub const NEG_INFINITY: Numeric = special(Kind::Infinity, true);

    /// A number from its digits, without the zeros at its ends.
    pub(crate) fn finite(negative: bool, weight: i32, dscale: i32, digits: Vec<i16>) -> Numeric {
        let mut value = Numeric { kind: Kind::Finite, negative, weight, dscale, digits };
        value.strip();
        value
    }

    /// One.
    pub fn one() -> Numeric {
        Numeric::from(1i64)
    }

    /// Whether it is not a number.
    pub fn is_nan(&self) -> bool {
        self.kind == Kind::NaN
    }

    /// Whether it is one of the infinities.
    pub fn is_infinite(&self) -> bool {
        self.kind == Kind::Infinity
    }

    /// Whether it is `NaN` or an infinity.
    pub fn is_special(&self) -> bool {
        self.kind != Kind::Finite
    }

    /// Whether it is zero.
    pub fn is_zero(&self) -> bool {
        self.kind == Kind::Finite && self.digits.is_empty()
    }

    /// Minus one, zero or one. `NaN` has no sign and gives one.
    pub fn signum(&self) -> i32 {
        match (self.is_zero(), self.negative) {
            (true, _) => 0,
            (_, true) => -1,
            _ => 1,
        }
    }

    /// Whether it has no decimals other than zero.
    pub fn is_integral(&self) -> bool {
        match self.kind {
            Kind::NaN => false,
            Kind::Infinity => true,
            Kind::Finite => self.len() == 0 || self.len() <= self.weight + 1,
        }
    }

    /// Whether it is an odd integer.
    pub(crate) fn is_odd(&self) -> bool {
        self.len() > 0
            && self.len() == self.weight + 1
            && self.digits.last().is_some_and(|d| d & 1 == 1)
    }

    /// How many digits it has.
    pub(crate) fn len(&self) -> i32 {
        self.digits.len() as i32
    }

    /// The digit at a place, zero past its ends.
    pub(crate) fn digit(&self, at: i32) -> i32 {
        usize::try_from(at).ok().and_then(|at| self.digits.get(at)).map_or(0, |d| i32::from(*d))
    }

    /// The value without its sign.
    pub fn abs(mut self) -> Numeric {
        self.negative = false;
        self
    }

    /// The value with the other sign.
    pub fn negated(mut self) -> Numeric {
        self.negative = !self.negative && !self.is_zero() && !self.is_nan();
        self
    }

    /// The value written with other decimals, which does not change it.
    pub(crate) fn with_dscale(mut self, dscale: i32) -> Numeric {
        self.dscale = dscale;
        self
    }

    fn strip(&mut self) {
        let zeros = self.digits.iter().take_while(|d| **d == 0).count();
        if zeros > 0 {
            self.digits.drain(..zeros);
            self.weight -= zeros as i32;
        }
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
        if self.digits.is_empty() {
            (self.weight, self.negative) = (0, false);
        }
    }

    /// The value if its weight and its scale fit in the bytes of a `numeric`.
    pub fn fit(self) -> SqlResult<Numeric> {
        if i16::try_from(self.weight).is_err() || !(0..=DSCALE_MAX).contains(&self.dscale) {
            return Err(overflow());
        }
        Ok(self)
    }

    /// The value of the bytes of a datum.
    pub fn from_bytes(bytes: &[u8]) -> SqlResult<Numeric> {
        Numeric::read_into(bytes, Vec::new())
    }

    /// The same, with its digits in the place that others leave.
    pub(crate) fn read_into(bytes: &[u8], mut digits: Vec<i16>) -> SqlResult<Numeric> {
        let bad = || SqlError::internal("a numeric value has the wrong length");
        let (header, rest) = bytes.split_first_chunk::<2>().ok_or_else(bad)?;
        let header = u16::from_le_bytes(*header);
        match header {
            NAN => return Ok(Numeric::NAN),
            POSITIVE_INFINITY => return Ok(Numeric::INFINITY),
            NEGATIVE_INFINITY => return Ok(Numeric::NEG_INFINITY),
            _ => {}
        }
        let (negative, dscale, weight, rest) = if header & SHORT != 0 {
            let low = i32::from(header & 0x3f);
            let weight = if header & 0x40 != 0 { low - 64 } else { low };
            (header & 0x2000 != 0, i32::from(header & 0x1f80) >> 7, weight, rest)
        } else {
            let (weight, rest) = rest.split_first_chunk::<2>().ok_or_else(bad)?;
            let weight = i32::from(i16::from_le_bytes(*weight));
            (header & NEGATIVE != 0, i32::from(header & 0x3fff), weight, rest)
        };
        digits.clear();
        digits.extend(rest.as_chunks::<2>().0.iter().map(|d| i16::from_le_bytes(*d)));
        Ok(Numeric { kind: Kind::Finite, negative, weight, dscale, digits })
    }

    /// The bytes of its datum.
    pub fn to_bytes(&self) -> Vec<u8> {
        let header = match self.kind {
            Kind::NaN => return NAN.to_le_bytes().to_vec(),
            Kind::Infinity if self.negative => return NEGATIVE_INFINITY.to_le_bytes().to_vec(),
            Kind::Infinity => return POSITIVE_INFINITY.to_le_bytes().to_vec(),
            Kind::Finite => self.dscale as u16,
        };
        let mut out = Vec::with_capacity(4 + self.digits.len() * 2);
        if self.dscale <= 0x3f && (-64..64).contains(&self.weight) {
            let sign = if self.negative { 0x2000 } else { 0 };
            let weight = (self.weight & 0x7f) as u16;
            out.extend((SHORT | sign | (header << 7) | weight).to_le_bytes());
        } else {
            let sign = if self.negative { NEGATIVE } else { 0 };
            out.extend((sign | header).to_le_bytes());
            out.extend((self.weight as i16).to_le_bytes());
        }
        out.extend(self.digits.iter().flat_map(|d| d.to_le_bytes()));
        out
    }

    fn clear(&mut self) {
        (self.digits, self.weight, self.negative) = (Vec::new(), 0, false);
    }

    /// Rounds to these decimals, away from zero when it is half way.
    pub fn round(&mut self, rscale: i32) {
        self.dscale = rscale;
        let decimals = (self.weight + 1) * DEC_DIGITS + rscale;
        if decimals < 0 {
            self.clear();
            return;
        }
        let (mut keep, rest) = ((decimals + DEC_DIGITS - 1) / DEC_DIGITS, decimals % DEC_DIGITS);
        if keep > self.len() || (keep == self.len() && rest == 0) {
            return;
        }
        let mut carry = self.digit(keep) >= NBASE / 2;
        if rest > 0 {
            let power = ROUND_POWERS[rest as usize];
            let digit = self.digit(keep - 1);
            let extra = digit % power;
            let rounded = digit - extra + if extra >= power / 2 { power } else { 0 };
            carry = rounded >= NBASE;
            if carry {
                keep -= 1;
            } else {
                self.digits[keep as usize - 1] = rounded as i16;
            }
        }
        self.digits.truncate(keep as usize);
        while carry {
            match self.digits.last_mut() {
                None => {
                    self.digits.push(1);
                    self.weight += 1;
                    carry = false;
                }
                Some(last) if i32::from(*last) == NBASE - 1 => {
                    self.digits.pop();
                }
                Some(last) => {
                    *last += 1;
                    carry = false;
                }
            }
        }
        self.strip();
    }

    /// Cuts to these decimals.
    pub fn truncate(&mut self, rscale: i32) {
        self.dscale = rscale;
        let decimals = (self.weight + 1) * DEC_DIGITS + rscale;
        if decimals <= 0 {
            self.clear();
            return;
        }
        let (keep, rest) = ((decimals + DEC_DIGITS - 1) / DEC_DIGITS, decimals % DEC_DIGITS);
        if keep > self.len() {
            return;
        }
        self.digits.truncate(keep as usize);
        if rest > 0
            && let Some(last) = self.digits.last_mut()
        {
            *last -= *last % ROUND_POWERS[rest as usize] as i16;
        }
        self.strip();
    }

    /// The fewest decimals that write it whole.
    pub fn min_scale(&self) -> i32 {
        let Some(last) = self.digits.last() else { return 0 };
        let mut scale = (self.len() - 1 - self.weight) * DEC_DIGITS;
        if scale <= 0 {
            return 0;
        }
        let mut last = *last;
        while last != 0 && last % 10 == 0 {
            (scale, last) = (scale - 1, last / 10);
        }
        scale
    }

    /// The integer it rounds to, if it is a number that fits.
    pub fn to_i128(&self) -> Option<i128> {
        let mut value = self.clone();
        value.round(0);
        // Nine digits are below 10^36, and none of the integers of the server is as large.
        if self.is_special() || value.weight > 8 {
            return None;
        }
        let all = (0..=value.weight)
            .fold(0i128, |all, at| all * i128::from(NBASE) + i128::from(value.digit(at)));
        Some(if value.negative { -all } else { all })
    }
}

impl From<i128> for Numeric {
    fn from(value: i128) -> Self {
        let mut rest = value.unsigned_abs();
        let mut digits = Vec::new();
        while rest > 0 {
            digits.push((rest % NBASE as u128) as i16);
            rest /= NBASE as u128;
        }
        digits.reverse();
        Numeric::finite(value < 0, digits.len() as i32 - 1, 0, digits)
    }
}

impl From<i64> for Numeric {
    fn from(value: i64) -> Self {
        Numeric::from(i128::from(value))
    }
}

impl From<u64> for Numeric {
    fn from(value: u64) -> Self {
        Numeric::from(i128::from(value))
    }
}

impl From<Numeric> for Datum {
    fn from(value: Numeric) -> Self {
        Datum::from(value.to_bytes())
    }
}

impl<'a> Arg<'a> for Numeric {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        Numeric::from_bytes(value.as_bytes()?)
    }
}

/// The order of two values: `NaN` is equal to itself and after everything else.
pub fn compare(a: &Numeric, b: &Numeric) -> Ordering {
    let rank = |v: &Numeric| match (v.kind, v.negative) {
        (Kind::NaN, _) => 2,
        (Kind::Infinity, false) => 1,
        (Kind::Finite, _) => 0,
        (Kind::Infinity, true) => -1,
    };
    if a.is_special() || b.is_special() {
        return rank(a).cmp(&rank(b));
    }
    match (a.signum(), b.signum()) {
        (1, 1) => compare_abs(a, b),
        (-1, -1) => compare_abs(b, a),
        (x, y) => x.cmp(&y),
    }
}

/// The order of two numbers without their signs.
pub(crate) fn compare_abs(a: &Numeric, b: &Numeric) -> Ordering {
    match (a.digits.is_empty(), b.digits.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => a.weight.cmp(&b.weight).then_with(|| a.digits.cmp(&b.digits)),
    }
}
