//! Translated from utils/adt/bytea.c, utils/adt/cryptohashfuncs.c and utils/hash/pg_crc.c of the reference (see NOTICE):
//! `bytea` and its digests (029 FR-004, FR-012).

use std::cmp::Ordering;

use teseladb_hash::{crc32, crc32c, md5, sha256};
use teseladb_rel_core::{Datum, FnTable, SqlError, SqlResult, states};

use crate::encode::{self, unescape};
use crate::support::{Ret, bad_parameter, compare, f, get, ok, out_of_range, soft};
use crate::text::{negative_length, span};

fn read(text: &str) -> SqlResult<Vec<u8>> {
    match text.strip_prefix("\\x") {
        Some(hex) => encode::from_hex(hex),
        None => unescape(text.as_bytes()),
    }
}

/// The text of the value with `bytea_output` as `escape`: what is not printable in octal.
fn escaped(value: &[u8]) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value {
        match b {
            b'\\' => out.push_str(r"\\"),
            0x20..=0x7e => out.push(*b as char),
            _ => out.push_str(&format!("\\{b:03o}")),
        }
    }
    out
}

fn substring(value: &[u8], start: i32, length: Option<i32>) -> SqlResult<&[u8]> {
    let (from, end) = span(start, length)?;
    let end = end.unwrap_or(value.len()).min(value.len());
    Ok(&value[from.min(end)..end])
}

fn overlay(value: &[u8], new: &[u8], start: i32, length: i32) -> SqlResult<Vec<u8>> {
    if start <= 0 {
        return Err(negative_length());
    }
    let end = start.checked_add(length).ok_or_else(|| out_of_range("integer"))?;
    Ok([substring(value, 1, Some(start - 1))?, new, substring(value, end, None)?].concat())
}

/// Checks a place from 0.
fn place(n: i64, count: usize) -> SqlResult<usize> {
    usize::try_from(n).ok().filter(|n| *n < count).ok_or_else(|| {
        SqlError::new(
            states::ARRAY_SUBSCRIPT_ERROR,
            format!("index {n} out of valid range, 0..{}", count as i64 - 1),
        )
    })
}

fn set_byte(value: &[u8], n: i32, byte: i32) -> SqlResult<Vec<u8>> {
    let mut out = value.to_vec();
    out[place(n.into(), value.len())?] = byte as u8;
    Ok(out)
}

fn set_bit(value: &[u8], n: i64, bit: i32) -> SqlResult<Vec<u8>> {
    let at = place(n, value.len() * 8)?;
    let mut out = value.to_vec();
    match bit {
        0 => out[at / 8] &= !(1 << (at % 8)),
        1 => out[at / 8] |= 1 << (at % 8),
        _ => return Err(bad_parameter("new bit must be 0 or 1")),
    }
    Ok(out)
}

fn number(value: &[u8], bytes: usize, type_name: &str) -> SqlResult<u64> {
    if value.len() > bytes {
        return Err(out_of_range(type_name));
    }
    Ok(value.iter().fold(0, |n, b| n << 8 | u64::from(*b)))
}

fn hex(value: impl AsRef<[u8]>) -> Datum {
    encode::to_hex(value.as_ref()).into()
}

fn larger(a: &Datum, b: &Datum, order: Ordering) -> Ret {
    ok(if a.as_bytes()?.cmp(b.as_bytes()?) == order { a } else { b }.clone())
}

pub(crate) fn register(table: &mut FnTable) {
    fn cmp(a: &[u8], b: &[u8]) -> Ordering {
        a.cmp(b)
    }
    let same = f!(|v: &Datum| v.clone());
    let digest = f!(|v: &[u8]| hex(md5(v)));
    table.add(&compare!(
        &[u8],
        cmp,
        ["byteaeq", "byteane", "bytealt", "byteale", "byteagt", "byteage"]
    ));
    table.add(&[
        ("byteain", soft!(|t: &str| read(t))),
        ("byteaout", |s, c| {
            let value: &[u8] = get(c.args, 0)?;
            if s.guc.get("bytea_output") == Some("escape") {
                return ok(escaped(value));
            }
            ok([b"\\x", encode::to_hex(value).as_bytes()].concat())
        }),
        ("bytearecv", same),
        ("byteasend", same),
        ("byteacmp", f!(|a: &[u8], b: &[u8]| a.cmp(b) as i32)),
        ("bytea_larger", |_, c| larger(get(c.args, 0)?, get(c.args, 1)?, Ordering::Greater)),
        ("bytea_smaller", |_, c| larger(get(c.args, 0)?, get(c.args, 1)?, Ordering::Less)),
        ("byteaoctetlen", f!(|v: &[u8]| v.len() as i32)),
        ("byteacat", f!(|a: &[u8], b: &[u8]| [a, b].concat())),
        ("bytea_substr", f!(|v: &[u8], from: i32, n: i32| substring(v, from, Some(n))?.to_vec())),
        ("bytea_substr_no_len", f!(|v: &[u8], from: i32| Datum::bytes(substring(v, from, None)?))),
        ("byteaoverlay", f!(|v: &[u8], new: &[u8], from: i32, n: i32| overlay(v, new, from, n)?)),
        (
            "byteaoverlay_no_len",
            f!(|v: &[u8], new: &[u8], from: i32| overlay(v, new, from, new.len() as i32)?),
        ),
        (
            "bytea_bit_count",
            f!(|v: &[u8]| v.iter().map(|b| i64::from(b.count_ones())).sum::<i64>()),
        ),
        ("bytea_reverse", f!(|v: &[u8]| v.iter().rev().copied().collect::<Vec<u8>>())),
        ("byteaGetByte", f!(|v: &[u8], n: i32| i32::from(v[place(n.into(), v.len())?]))),
        (
            "byteaGetBit",
            f!(|v: &[u8], n: i64| {
                let at = place(n, v.len() * 8)?;
                i32::from(v[at / 8] >> (at % 8) & 1)
            }),
        ),
        ("byteaSetByte", f!(|v: &[u8], n: i32, byte: i32| set_byte(v, n, byte)?)),
        ("byteaSetBit", f!(|v: &[u8], n: i64, bit: i32| set_bit(v, n, bit)?)),
        ("bytea_int2", soft!(|v: &[u8]| number(v, 2, "smallint").map(|n| n as i16))),
        ("bytea_int4", soft!(|v: &[u8]| number(v, 4, "integer").map(|n| n as i32))),
        ("bytea_int8", soft!(|v: &[u8]| number(v, 8, "bigint").map(|n| n as i64))),
        ("int2_bytea", f!(|v: i16| v.to_be_bytes().to_vec())),
        ("int4_bytea", f!(|v: i32| v.to_be_bytes().to_vec())),
        ("int8_bytea", f!(|v: i64| v.to_be_bytes().to_vec())),
        ("md5_text", digest),
        ("md5_bytea", digest),
        ("sha224_bytea", f!(|v: &[u8]| teseladb_crypto::sha224::sha224(v).to_vec())),
        ("sha256_bytea", f!(|v: &[u8]| sha256(v).to_vec())),
        ("sha384_bytea", f!(|v: &[u8]| teseladb_crypto::sha512::sha384(v).to_vec())),
        ("sha512_bytea", f!(|v: &[u8]| teseladb_crypto::sha512::sha512(v).to_vec())),
        ("crc32_bytea", f!(|v: &[u8]| i64::from(crc32(v)))),
        ("crc32c_bytea", f!(|v: &[u8]| i64::from(crc32c(v)))),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_texts_of_the_value_are_read() {
        assert_eq!(read(r"\xDe Ad").unwrap(), [0xde, 0xad]);
        assert_eq!(read(r"a\\b\001").unwrap(), b"a\\b\x01");
        assert_eq!(escaped(b"a\\\x01\xff"), r"a\\\001\377");
        for bad in [r"\xD", r"\xg0", r"a\b", r"\400"] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_part_ends_where_the_value_does() {
        assert_eq!(substring(b"abc", 2, Some(i32::MAX)).unwrap(), b"bc");
        assert_eq!(substring(b"abc", 9, Some(2)).unwrap(), b"");
        assert_eq!(substring(b"abc", -1, Some(3)).unwrap(), b"a");
        assert_eq!(set_bit(&[0, 0], 9, 1).unwrap(), [0, 2]);
        assert!(set_bit(&[0], 8, 1).is_err() && set_bit(&[0], 0, 2).is_err());
    }
}
