//! Translated from utils/adt/varbit.c of the reference (see NOTICE): `bit` and `bit varying` (029 FR-008, FR-012).

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnTable, SqlError, SqlResult, states};

use crate::support::{Arg, bad_parameter, compare, f, out_of_range, soft};
use crate::text::negative_length;
use crate::varchar::integer_modifiers;
use crate::wire::{Message, bad_binary};

/// The most bits of a value.
const MAX_LENGTH: i32 = i32::MAX - 7;
/// The most bits that a type can say.
const MAX_MODIFIER: i32 = 10 * 1024 * 1024 * 8;

/// Some bits, from the highest of each byte. Those of the last byte past the length are 0. A value is its length, in four
/// bytes, and its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bits {
    /// How many there are.
    pub length: i32,
    /// The bytes.
    pub bytes: Vec<u8>,
}

/// The bits of a value, without copying them.
#[derive(Clone, Copy, Debug)]
pub struct View<'a> {
    /// How many there are.
    pub length: i32,
    /// The bytes.
    pub bytes: &'a [u8],
}

impl<'a> Arg<'a> for View<'a> {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        let read = |value: &'a [u8]| {
            let (length, bytes) = value.split_first_chunk()?;
            let length = i32::from_le_bytes(*length);
            (length >= 0 && size(length) == bytes.len()).then_some(View { length, bytes })
        };
        read(value.as_bytes()?)
            .ok_or_else(|| SqlError::new(states::DATA_CORRUPTED, "a bit string is not well made"))
    }
}

impl From<Bits> for Datum {
    fn from(value: Bits) -> Datum {
        Datum::bytes([value.length.to_le_bytes().as_slice(), &value.bytes].concat())
    }
}

/// The bytes of some bits.
fn size(length: i32) -> usize {
    (length as usize).div_ceil(8)
}

impl Bits {
    /// The first bits of some bytes.
    pub fn new(length: i32, mut bytes: Vec<u8>) -> Bits {
        bytes.resize(size(length), 0);
        if let Some(last) = bytes.last_mut() {
            *last &= 0xff << ((8 - length % 8) % 8);
        }
        Bits { length, bytes }
    }
}

impl View<'_> {
    fn to_bits(self) -> Bits {
        Bits { length: self.length, bytes: self.bytes.to_vec() }
    }

    fn get(self, at: i32) -> bool {
        self.bytes[at as usize / 8] & (0x80 >> (at % 8)) != 0
    }

    /// The bytes from a bit that is in the value.
    fn bytes_from(self, start: i32) -> impl Iterator<Item = u8> {
        let (first, shift) = (start as usize / 8, start % 8);
        let bytes = &self.bytes[first..];
        (0..bytes.len()).map(move |at| {
            let next = bytes.get(at + 1).copied().unwrap_or(0);
            (u16::from_be_bytes([bytes[at], next]) << shift >> 8) as u8
        })
    }

    /// Some bits from one of the value.
    fn part(self, start: i32, length: i32) -> Bits {
        if length <= 0 || start >= self.length {
            return Bits::new(0, vec![]);
        }
        let length = length.min(self.length - start);
        Bits::new(length, self.bytes_from(start).take(size(length)).collect())
    }

    /// The text of the value.
    pub fn to_text(self) -> String {
        (0..self.length).map(|at| if self.get(at) { '1' } else { '0' }).collect()
    }
}

impl Bits {
    /// The bits, without copying them.
    pub fn view(&self) -> View<'_> {
        View { length: self.length, bytes: &self.bytes }
    }
}

#[cold]
fn too_long() -> SqlError {
    let message = format!("bit string length exceeds the maximum allowed ({MAX_LENGTH})");
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message)
}

#[cold]
fn other_length(length: i32, wanted: i32) -> SqlError {
    let message = format!("bit string length {length} does not match type bit({wanted})");
    SqlError::new(states::STRING_DATA_LENGTH_MISMATCH, message)
}

#[cold]
fn longer_than_type(limit: i32) -> SqlError {
    let message = format!("bit string too long for type bit varying({limit})");
    SqlError::new(states::STRING_DATA_RIGHT_TRUNCATION, message)
}

/// Whether a length is one of the type, `bit` if it is not varying.
fn check_length(length: i32, typmod: i32, varying: bool) -> SqlResult<()> {
    match typmod {
        ..=0 => Ok(()),
        _ if varying && length > typmod => Err(longer_than_type(typmod)),
        _ if !varying && length != typmod => Err(other_length(length, typmod)),
        _ => Ok(()),
    }
}

/// Reads the text of a value: its bits, or its digits in base 16 after an `x`.
pub fn parse(text: &str, typmod: i32, varying: bool) -> SqlResult<Bits> {
    let (base, digits) = match text.as_bytes().first() {
        Some(b'x' | b'X') => (16, &text[1..]),
        Some(b'b' | b'B') => (2, &text[1..]),
        _ => (2, text),
    };
    let (per_digit, kind) = if base == 16 { (4, "hexadecimal") } else { (1, "binary") };
    let length = i32::try_from(digits.len() * per_digit).ok().filter(|l| *l <= MAX_LENGTH);
    let length = length.ok_or_else(too_long)?;
    check_length(length, typmod, varying)?;
    let mut bytes = vec![0; size(length)];
    for (at, c) in digits.char_indices() {
        let digit = c.to_digit(base).ok_or_else(|| {
            let message = format!("\"{c}\" is not a valid {kind} digit");
            SqlError::new(states::INVALID_TEXT_REPRESENTATION, message)
        })?;
        let end = (at + 1) * per_digit;
        bytes[at * per_digit / 8] |= (digit as u8) << (end.next_multiple_of(8) - end);
    }
    Ok(Bits { length, bytes })
}

fn receive(message: &[u8], typmod: i32, varying: bool) -> SqlResult<Bits> {
    Message::whole(message, |m| {
        let length = m.i32()?;
        if !(0..=MAX_LENGTH).contains(&length) {
            return Err(bad_binary("invalid length in external bit string"));
        }
        check_length(length, typmod, varying)?;
        Ok(Bits::new(length, m.take(size(length))?.to_vec()))
    })
}

fn send(value: View<'_>) -> Vec<u8> {
    [value.length.to_be_bytes().as_slice(), value.bytes].concat()
}

/// Makes a value of a length, which only a cast that is written can change.
fn to_length(value: View<'_>, length: i32, is_explicit: bool) -> SqlResult<Bits> {
    if !(1..=MAX_LENGTH).contains(&length) || length == value.length {
        return Ok(value.to_bits());
    }
    if !is_explicit {
        return Err(other_length(value.length, length));
    }
    let bytes = value.bytes.iter().copied().take(size(length)).collect();
    Ok(Bits::new(length, bytes))
}

fn to_limit(value: View<'_>, limit: i32, is_explicit: bool) -> SqlResult<Bits> {
    if limit <= 0 || limit >= value.length {
        return Ok(value.to_bits());
    }
    if !is_explicit {
        return Err(longer_than_type(limit));
    }
    Ok(value.part(0, limit))
}

fn typmod_in(array: &Datum, type_name: &str) -> SqlResult<i32> {
    let modifiers = integer_modifiers(array)?;
    let [length] = modifiers[..] else { return Err(bad_parameter("invalid type modifier")) };
    if length < 1 {
        return Err(bad_parameter(format!("length for type {type_name} must be at least 1")));
    }
    if length > MAX_MODIFIER {
        return Err(bad_parameter(format!(
            "length for type {type_name} cannot exceed {MAX_MODIFIER}"
        )));
    }
    Ok(length)
}

fn typmod_out(typmod: i32) -> String {
    if typmod >= 0 { format!("({typmod})") } else { String::new() }
}

/// The order: by bytes and then by length.
pub fn cmp(a: View<'_>, b: View<'_>) -> Ordering {
    let shared = a.bytes.len().min(b.bytes.len());
    a.bytes[..shared].cmp(&b.bytes[..shared]).then_with(|| a.length.cmp(&b.length))
}

fn concat(a: View<'_>, b: View<'_>) -> SqlResult<Bits> {
    let length = a.length.checked_add(b.length).filter(|l| *l <= MAX_LENGTH);
    let length = length.ok_or_else(too_long)?;
    let mut bytes = Vec::with_capacity(size(length) + 1);
    bytes.extend_from_slice(a.bytes);
    let used = a.length % 8;
    if used == 0 {
        bytes.extend_from_slice(b.bytes);
    } else {
        for byte in b.bytes {
            if let Some(last) = bytes.last_mut() {
                *last |= byte >> used;
            }
            bytes.push(byte << (8 - used));
        }
    }
    Ok(Bits::new(length, bytes))
}

/// The bits from a position, which counts from 1 and can be before the first.
fn substring(value: View<'_>, start: i32, length: Option<i32>) -> SqlResult<Bits> {
    let first = start.max(1);
    let all = value.length + 1;
    let end = match length {
        None => all,
        Some(..0) => return Err(negative_length()),
        Some(length) => start.checked_add(length).map_or(all, |end| end.min(all)),
    };
    Ok(value.part(first - 1, end.saturating_sub(first)))
}

fn overlay(value: View<'_>, new: View<'_>, start: i32, length: i32) -> SqlResult<Bits> {
    if start <= 0 {
        return Err(negative_length());
    }
    let after = start.checked_add(length).ok_or_else(|| out_of_range("integer"))?;
    let head = substring(value, 1, Some(start - 1))?;
    let tail = substring(value, after, None)?;
    concat(concat(head.view(), new)?.view(), tail.view())
}

fn combine(a: View<'_>, b: View<'_>, name: &str, join: fn(u8, u8) -> u8) -> SqlResult<Bits> {
    if a.length != b.length {
        let message = format!("cannot {name} bit strings of different sizes");
        return Err(SqlError::new(states::STRING_DATA_LENGTH_MISMATCH, message));
    }
    let bytes = a.bytes.iter().zip(b.bytes).map(|(a, b)| join(*a, *b)).collect();
    Ok(Bits { length: a.length, bytes })
}

/// Moves the bits towards the first one, or towards the last one if the distance is negative.
fn shift(value: View<'_>, distance: i64) -> Bits {
    let far = i64::from(value.length);
    let places = distance.unsigned_abs().min(value.length as u64) as i32;
    if distance.abs() >= far {
        return Bits::new(value.length, vec![]);
    }
    if distance >= 0 {
        return Bits::new(value.length, value.part(places, value.length - places).bytes);
    }
    let (first, used) = (places as usize / 8, places % 8);
    let mut bytes = vec![0; value.bytes.len()];
    for (at, byte) in value.bytes[..value.bytes.len() - first].iter().enumerate() {
        let [high, low] = (u16::from(*byte) << 8 >> used).to_be_bytes();
        bytes[first + at] |= high;
        if let Some(next) = bytes.get_mut(first + at + 1) {
            *next |= low;
        }
    }
    Bits::new(value.length, bytes)
}

/// The last bits of a number, with its sign before them.
fn from_integer(value: i64, typmod: i32) -> Bits {
    let length = if (1..=MAX_LENGTH).contains(&typmod) { typmod } else { 1 };
    let shifted = (i128::from(value) << ((8 - length % 8) % 8)).to_be_bytes();
    let count = size(length);
    let mut bytes = vec![if value < 0 { 0xff } else { 0 }; count.saturating_sub(shifted.len())];
    bytes.extend_from_slice(&shifted[shifted.len().saturating_sub(count)..]);
    Bits::new(length, bytes)
}

/// The number whose last bits these are.
fn to_integer(value: View<'_>, most: i32, type_name: &str) -> SqlResult<u64> {
    if value.length > most {
        return Err(out_of_range(type_name));
    }
    let all = value.bytes.iter().fold(0u64, |all, byte| all << 8 | u64::from(*byte));
    Ok(all >> ((8 - value.length % 8) % 8))
}

/// Where the second value is in the first one, from 1, or 0.
fn position(value: View<'_>, part: View<'_>) -> i32 {
    if value.length == 0 || part.length > value.length {
        return 0;
    }
    if part.length == 0 {
        return 1;
    }
    let (whole, left) = (part.length as usize / 8, part.length % 8);
    let last = part.bytes.get(whole).copied().unwrap_or(0);
    let is_here = |start: &i32| {
        let mut bytes = value.bytes_from(*start);
        part.bytes[..whole].iter().all(|byte| bytes.next() == Some(*byte))
            && (left == 0 || bytes.next().is_some_and(|byte| (byte ^ last) >> (8 - left) == 0))
    };
    (0..=value.length - part.length).find(is_here).map_or(0, |at| at + 1)
}

fn check_index(value: View<'_>, at: i32) -> SqlResult<()> {
    if (0..value.length).contains(&at) {
        return Ok(());
    }
    let message = format!("bit index {at} out of valid range (0..{})", value.length - 1);
    Err(SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message))
}

fn set_bit(value: View<'_>, at: i32, bit: i32) -> SqlResult<Bits> {
    check_index(value, at)?;
    let mask = 0x80 >> (at % 8);
    let mut out = value.to_bits();
    let byte = &mut out.bytes[at as usize / 8];
    *byte = match bit {
        0 => *byte & !mask,
        1 => *byte | mask,
        _ => return Err(bad_parameter("new bit must be 0 or 1")),
    };
    Ok(out)
}

fn get_bit(value: View<'_>, at: i32) -> SqlResult<i32> {
    check_index(value, at)?;
    Ok(i32::from(value.get(at)))
}

fn count(value: View<'_>) -> i64 {
    value.bytes.iter().map(|byte| i64::from(byte.count_ones())).sum()
}

pub(crate) fn register(table: &mut FnTable) {
    type V<'a> = View<'a>;
    table.add(&compare!(View<'_>, cmp, ["biteq", "bitne", "bitlt", "bitle", "bitgt", "bitge"]));
    table.add(&[
        ("bit_in", soft!(|t: &str, _o: &Datum, m: i32| parse(t, m, false))),
        ("varbit_in", soft!(|t: &str, _o: &Datum, m: i32| parse(t, m, true))),
        ("bit_out", f!(|v: V<'_>| v.to_text())),
        ("varbit_out", f!(|v: V<'_>| v.to_text())),
        ("bit_recv", f!(|b: &[u8], _o: &Datum, m: i32| receive(b, m, false)?)),
        ("varbit_recv", f!(|b: &[u8], _o: &Datum, m: i32| receive(b, m, true)?)),
        ("bit_send", f!(|v: V<'_>| send(v))),
        ("varbit_send", f!(|v: V<'_>| send(v))),
        ("bit", soft!(|v: V<'_>, n: i32, e: bool| to_length(v, n, e))),
        ("varbit", soft!(|v: V<'_>, n: i32, e: bool| to_limit(v, n, e))),
        ("bittypmodin", f!(|a: &Datum| typmod_in(a, "bit")?)),
        ("varbittypmodin", f!(|a: &Datum| typmod_in(a, "varbit")?)),
        ("bittypmodout", f!(|m: i32| typmod_out(m))),
        ("varbittypmodout", f!(|m: i32| typmod_out(m))),
        ("bitcmp", f!(|a: V<'_>, b: V<'_>| cmp(a, b) as i32)),
        ("bitcat", f!(|a: V<'_>, b: V<'_>| concat(a, b)?)),
        ("bitsubstr", f!(|v: V<'_>, s: i32, l: i32| substring(v, s, Some(l))?)),
        ("bitsubstr_no_len", f!(|v: V<'_>, s: i32| substring(v, s, None)?)),
        ("bitoverlay", f!(|v: V<'_>, n: V<'_>, s: i32, l: i32| overlay(v, n, s, l)?)),
        ("bitoverlay_no_len", f!(|v: V<'_>, n: V<'_>, s: i32| overlay(v, n, s, n.length)?)),
        ("bit_bit_count", f!(|v: V<'_>| count(v))),
        ("bitlength", f!(|v: V<'_>| v.length)),
        ("bitoctetlength", f!(|v: V<'_>| v.bytes.len() as i32)),
        ("bit_and", f!(|a: V<'_>, b: V<'_>| combine(a, b, "AND", |a, b| a & b)?)),
        ("bit_or", f!(|a: V<'_>, b: V<'_>| combine(a, b, "OR", |a, b| a | b)?)),
        ("bitxor", f!(|a: V<'_>, b: V<'_>| combine(a, b, "XOR", |a, b| a ^ b)?)),
        ("bitnot", f!(|v: V<'_>| Bits::new(v.length, v.bytes.iter().map(|b| !b).collect()))),
        ("bitshiftleft", f!(|v: V<'_>, n: i32| shift(v, n.into()))),
        ("bitshiftright", f!(|v: V<'_>, n: i32| shift(v, -i64::from(n)))),
        ("bitfromint4", f!(|v: i32, m: i32| from_integer(v.into(), m))),
        ("bitfromint8", f!(|v: i64, m: i32| from_integer(v, m))),
        ("bittoint4", soft!(|v: V<'_>| to_integer(v, 32, "integer").map(|v| v as i32))),
        ("bittoint8", soft!(|v: V<'_>| to_integer(v, 64, "bigint").map(|v| v as i64))),
        ("bitposition", f!(|v: V<'_>, p: V<'_>| position(v, p))),
        ("bitsetbit", f!(|v: V<'_>, n: i32, b: i32| set_bit(v, n, b)?)),
        ("bitgetbit", f!(|v: V<'_>, n: i32| get_bit(v, n)?)),
    ]);
}
