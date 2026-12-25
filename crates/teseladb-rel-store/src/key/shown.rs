//! A value of a column of a key as somebody can read it, also when the key does not keep how it was written.

use teseladb_keys::rel::order::{invert, take_bytes, take_float, take_int};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::{Datum, SqlResult};
use teseladb_rel_types::numeric::{Kind, Numeric};

use super::scalar::class;
use super::{Codec, KeyColumn, VALUE, corrupted};

const MICROS_PER_DAY: i128 = 86_400_000_000;
/// The digits that each digit of a `numeric` stands for.
const DIGITS: i32 = 4;

impl KeyColumn {
    /// The next value, or one equal to it: `1.5` for a `numeric` written `1.50`. The key of what it gives is the same. An
    /// error for a column whose values cannot be told from their keys.
    pub fn equal(&self, bytes: &mut &[u8]) -> SqlResult<Option<Datum>> {
        if self.reversible() || bytes.first().is_some_and(|b| *b != VALUE) {
            return self.decode(bytes);
        }
        let (_, rest) = bytes.split_first().ok_or_else(|| corrupted("a key"))?;
        *bytes = rest;
        if !self.descending {
            return self.codec.equal(bytes, self.storage).map(Some);
        }
        let mut turned = bytes.to_vec();
        invert(&mut turned, 0);
        let mut left = turned.as_slice();
        let value = self.codec.equal(&mut left, self.storage)?;
        *bytes = &bytes[bytes.len() - left.len()..];
        Ok(Some(value))
    }
}

impl Codec {
    fn equal(&self, bytes: &mut &[u8], storage: Storage) -> SqlResult<Datum> {
        let cut = || corrupted("a key");
        Ok(match self {
            Codec::Float => {
                let n = take_float(bytes).ok_or_else(cut)?;
                if storage == Storage::Float4 { Datum::Float4(n as f32) } else { Datum::Float8(n) }
            }
            Codec::Numeric => Datum::from(take_numeric(bytes)?.to_bytes()),
            Codec::Trimmed => Datum::from(take_bytes(bytes).ok_or_else(cut)?),
            // The texts that a collation tells apart have their bytes after their order.
            Codec::Text { deterministic: true, .. } => {
                return self.decode(bytes, storage)?.ok_or_else(cut);
            }
            Codec::Interval => {
                let (span, rest) = bytes.split_first_chunk::<16>().ok_or_else(cut)?;
                *bytes = rest;
                let span = (u128::from_be_bytes(*span) ^ 1 << 127).cast_signed();
                // What does not fit in the days goes in the months, and what does not in these, in the time.
                let (least, most) = (i128::from(i32::MIN), i128::from(i32::MAX));
                let whole = span / MICROS_PER_DAY;
                let fits = i32::try_from(whole).is_ok();
                let months = if fits { 0 } else { (whole / 30).clamp(least, most) };
                let days = (whole - months * 30).clamp(least, most);
                let time = span - (months * 30 + days) * MICROS_PER_DAY;
                let mut out = i64::try_from(time).map_err(|_| cut())?.to_le_bytes().to_vec();
                for part in [days, months] {
                    out.extend_from_slice(&(part as i32).to_le_bytes());
                }
                Datum::from(out)
            }
            Codec::Network => {
                let family = *bytes.first().ok_or_else(cut)?;
                let length = if family == IPV4 { 4 } else { 16 };
                let (value, rest) = bytes.split_at_checked(2 + 2 * length).ok_or_else(cut)?;
                *bytes = rest;
                Datum::from([&[family], &value[1 + length..]].concat())
            }
            Codec::Bits => {
                let bits = take_bytes(bytes).ok_or_else(cut)?;
                let length = take_int(bytes).ok_or_else(cut)? as i32;
                Datum::from([&length.to_le_bytes()[..], &bits].concat())
            }
            _ => return Err(cut()),
        })
    }
}

/// The family of an address of four bytes.
const IPV4: u8 = 2;

/// The number of a key, with no more decimals than it needs.
fn take_numeric(bytes: &mut &[u8]) -> SqlResult<Numeric> {
    let cut = || corrupted("a key");
    let (class, rest) = bytes.split_first().ok_or_else(cut)?;
    *bytes = rest;
    let negative = match *class {
        class::MINUS_INFINITY => return Ok(Numeric::NEG_INFINITY),
        class::ZERO => return Ok(Numeric::ZERO),
        class::INFINITY => return Ok(Numeric::INFINITY),
        class::NAN => return Ok(Numeric::NAN),
        class => class == class::NEGATIVE,
    };
    let mut turned = bytes.to_vec();
    if negative {
        invert(&mut turned, 0);
    }
    let mut left = turned.as_slice();
    let weight = take_int(&mut left).and_then(|w| i32::try_from(w).ok()).ok_or_else(cut)?;
    let mut digits = Vec::new();
    loop {
        let (digit, rest) = left.split_first_chunk::<2>().ok_or_else(cut)?;
        left = rest;
        match u16::from_be_bytes(*digit) {
            0 => break,
            digit => digits.push(i16::try_from(digit - 1).map_err(|_| cut())?),
        }
    }
    *bytes = &bytes[bytes.len() - left.len()..];
    let places = i32::try_from(digits.len()).map_err(|_| cut())?;
    let dscale = (DIGITS * (places - 1 - weight)).max(0);
    let mut number = Numeric { kind: Kind::Finite, negative, weight, dscale, digits };
    number.dscale = number.min_scale();
    Ok(number)
}
