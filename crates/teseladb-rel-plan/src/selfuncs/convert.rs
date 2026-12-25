//! Translated from `convert_to_scalar` and what it calls, of utils/adt/selfuncs.c and network.c of the reference (see
//! NOTICE): where a value is between two others, as numbers.

use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult, functions};

const USECS_PER_DAY: f64 = 86_400_000_000.0;
const DAYS_PER_MONTH: f64 = 365.25 / 12.0;
/// The most bytes of a string that count.
const STRING_BYTES: usize = 12;
/// The most bytes of a `bytea` that count.
const BYTEA_BYTES: usize = 10;

/// The value and the two bounds as numbers in the same scale; `None` when their types have none.
pub fn to_scalars(
    s: &mut Session,
    value: (&Datum, Oid),
    collation: Oid,
    bounds: (&Datum, &Datum, Oid),
) -> SqlResult<Option<[f64; 3]>> {
    let (value, of) = value;
    let (low, high, bound_type) = bounds;
    let all = [(value, of), (low, bound_type), (high, bound_type)];
    match of {
        t::CHAROID | t::BPCHAROID | t::VARCHAROID | t::TEXTOID | t::NAMEOID => {
            let mut strings = Vec::with_capacity(all.len());
            for (value, of) in all {
                let Some(string) = string_bytes(s, value, of, collation)? else { return Ok(None) };
                strings.push(string);
            }
            Ok(Some(strings_to_scalars([&strings[0], &strings[1], &strings[2]])))
        }
        t::BYTEAOID if bound_type == t::BYTEAOID => {
            let bytes = [value.as_bytes()?, low.as_bytes()?, high.as_bytes()?];
            Ok(Some(without_prefix(bytes).map(|b| fraction(b, BYTEA_BYTES, 0, 255))))
        }
        _ => {
            let mut scaled = [0.0; 3];
            for (place, (value, of)) in scaled.iter_mut().zip(all) {
                let Some(number) = number_of(s, value, of)? else { return Ok(None) };
                *place = number;
            }
            Ok(Some(scaled))
        }
    }
}

/// A number, a moment or an address as a number.
fn number_of(s: &mut Session, value: &Datum, of: Oid) -> SqlResult<Option<f64>> {
    Ok(Some(match (of, value) {
        (_, Datum::Bool(v)) => f64::from(u8::from(*v)),
        (t::DATEOID, Datum::Int4(v)) => match *v {
            i32::MIN => f64::MIN,
            i32::MAX => f64::MAX,
            days => f64::from(days) * USECS_PER_DAY,
        },
        (t::INT2OID, Datum::Int2(v)) => f64::from(*v),
        (t::INT4OID, Datum::Int4(v)) => f64::from(*v),
        (t::INT8OID | t::TIMESTAMPOID | t::TIMESTAMPTZOID | t::TIMEOID, Datum::Int8(v)) => {
            *v as f64
        }
        (t::FLOAT4OID, Datum::Float4(v)) => f64::from(*v),
        (t::FLOAT8OID, Datum::Float8(v)) => *v,
        (t::OIDOID, Datum::Oid(v)) => f64::from(v.0),
        (of, Datum::Oid(v)) if is_registered(of) => f64::from(v.0),
        (t::NUMERICOID, value) => {
            let text = s.call(functions::F_NUMERIC_OUT, Oid::INVALID, &[Some(value.clone())])?;
            let Some(text) = text else { return Ok(None) };
            // One too large is infinite.
            text.as_str()?.parse().unwrap_or(f64::NAN)
        }
        (t::INTERVALOID, value) => {
            let bytes = value.as_bytes()?;
            let (Some(time), Some(day), Some(month)) =
                (long(bytes, 0), int(bytes, 8), int(bytes, 12))
            else {
                return Ok(None);
            };
            time as f64
                + f64::from(day) * USECS_PER_DAY
                + f64::from(month) * (DAYS_PER_MONTH * USECS_PER_DAY)
        }
        (t::TIMETZOID, value) => {
            let bytes = value.as_bytes()?;
            let (Some(time), Some(zone)) = (long(bytes, 0), int(bytes, 8)) else { return Ok(None) };
            time as f64 + f64::from(zone) * 1_000_000.0
        }
        (t::MACADDROID | t::MACADDR8OID, value) => {
            // Its two halves are numbers with sign in the reference, which for a `macaddr` of six bytes never shows.
            let bytes = value.as_bytes()?;
            let half = |b: &[u8]| f64::from(b.iter().fold(0i32, |n, b| (n << 8) | i32::from(*b)));
            let (high, low) = bytes.split_at(bytes.len() / 2);
            half(high) * 256f64.powi(low.len() as i32) + half(low)
        }
        // The family, the bits, and the address, of which four or five bytes count.
        (t::INETOID | t::CIDROID, value) => {
            let [family, _, address @ ..] = value.as_bytes()? else { return Ok(None) };
            let count = if address.len() == 4 { 4 } else { 5 };
            let address = address.iter().take(count);
            address.fold(f64::from(*family), |n, b| n * 256.0 + f64::from(*b))
        }
        _ => return Ok(None),
    }))
}

fn is_registered(of: Oid) -> bool {
    matches!(
        of,
        t::REGPROCOID
            | t::REGPROCEDUREOID
            | t::REGOPEROID
            | t::REGOPERATOROID
            | t::REGCLASSOID
            | t::REGTYPEOID
            | t::REGCOLLATIONOID
            | t::REGCONFIGOID
            | t::REGDICTIONARYOID
            | t::REGROLEOID
            | t::REGNAMESPACEOID
            | t::REGDATABASEOID
    )
}

fn long(bytes: &[u8], at: usize) -> Option<i64> {
    bytes.get(at..at + 8).and_then(|b| b.try_into().ok()).map(i64::from_le_bytes)
}

fn int(bytes: &[u8], at: usize) -> Option<i32> {
    bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map(i32::from_le_bytes)
}

/// The bytes a string is ordered by.
fn string_bytes(
    s: &mut Session,
    value: &Datum,
    of: Oid,
    collation: Oid,
) -> SqlResult<Option<Vec<u8>>> {
    let text = match (of, value) {
        // It is a string of C, which the byte 0 leaves empty.
        (t::CHAROID, Datum::Char(0)) => return Ok(Some(Vec::new())),
        (t::CHAROID, Datum::Char(c)) => return Ok(Some(vec![*c])),
        (t::BPCHAROID | t::VARCHAROID | t::TEXTOID | t::NAMEOID, value) => value.as_str()?,
        _ => return Ok(None),
    };
    if collation.is_valid() {
        let SortKeys(sort_key) = *s.slot::<SortKeys>();
        if let SortKey::Key(key) = sort_key(s, collation, text)? {
            return Ok(Some(key.to_vec()));
        }
    }
    Ok(Some(text.as_bytes().to_vec()))
}

/// What is left of each when what all of them start with is taken out.
fn without_prefix(all: [&[u8]; 3]) -> [&[u8]; 3] {
    let [value, low, high] = all;
    let same = value.iter().zip(low).zip(high).take_while(|((v, l), h)| v == l && l == h).count();
    all.map(|b| &b[same..])
}

/// `convert_string_to_scalar`: the digits are the characters that are likely, by those of the bounds.
fn strings_to_scalars(all: [&[u8]; 3]) -> [f64; 3] {
    let [_, low, high] = all;
    let first = i32::from(high.first().copied().unwrap_or(0));
    let bytes = || low.iter().chain(high).map(|b| i32::from(*b));
    let mut least = bytes().fold(first, i32::min);
    let mut most = bytes().fold(first, i32::max);
    for (from, to) in [(b'A', b'Z'), (b'a', b'z'), (b'0', b'9')] {
        let (from, to) = (i32::from(from), i32::from(to));
        if least <= to && most >= from {
            (least, most) = (least.min(from), most.max(to));
        }
    }
    if most - least < 9 {
        (least, most) = (i32::from(b' '), 127);
    }
    without_prefix(all).map(|b| fraction(b, STRING_BYTES, least, most))
}

/// The bytes as the digits of a fraction in base `most - least + 1`.
fn fraction(bytes: &[u8], count: usize, least: i32, most: i32) -> f64 {
    let base = f64::from(most - least + 1);
    let mut place = base;
    let mut number = 0.0;
    for byte in bytes.iter().take(count) {
        let digit = i32::from(*byte).clamp(least - 1, most + 1) - least;
        number += f64::from(digit) / place;
        place *= base;
    }
    number
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_testkit::Kit;

    #[test]
    fn a_string_is_between_its_bounds() {
        let [value, low, high] = strings_to_scalars([b"abm", b"aba", b"abz"]);
        assert_eq!((low, high), (0.0, 25.0 / 26.0));
        assert_eq!(value, 12.0 / 26.0);
        // With digits and letters every character between them counts.
        let [value, ..] = strings_to_scalars([b"5", b"0", b"z"]);
        assert_eq!(value, 5.0 / 75.0);
    }

    #[test]
    fn an_address_of_eight_bytes_has_a_sign() {
        let s = &mut Kit::new(&[]).session;
        let address = |first| Datum::bytes([first, 0, 0, 0, 0, 0, 0, 1]);
        let of = |s: &mut Session, first| number_of(s, &address(first), t::MACADDR8OID);
        assert_eq!(of(s, 1), Ok(Some(2f64.powi(56))));
        assert_eq!(of(s, 0x80), Ok(Some(-(2f64.powi(63)))));
        let empty = string_bytes(s, &Datum::Char(0), t::CHAROID, Oid::INVALID);
        assert_eq!(empty, Ok(Some(Vec::new())));
    }

    #[test]
    fn types_without_a_scale_give_nothing() {
        let s = &mut Kit::new(&[]).session;
        let (a, b): (Datum, Datum) = (1.into(), 9.into());
        let int = t::INT4OID;
        assert_eq!(
            to_scalars(s, (&a, int), Oid::INVALID, (&a, &b, int)),
            Ok(Some([1.0, 1.0, 9.0]))
        );
        assert_eq!(to_scalars(s, (&a, t::POINTOID), Oid::INVALID, (&a, &b, int)), Ok(None));
        let day = Datum::from(1);
        let moment = Datum::Int8(43_200_000_000);
        let found =
            to_scalars(s, (&moment, t::TIMESTAMPOID), Oid::INVALID, (&0.into(), &day, t::DATEOID));
        assert_eq!(found, Ok(Some([43_200_000_000.0, 0.0, USECS_PER_DAY])));
    }
}
