//! Translated from utils/adt/varchar.c of the reference (see NOTICE): `character(n)` and `character varying(n)`
//! (029 FR-004, FR-012).

use std::cmp::Ordering;

use teseladb_rel_core::ids::pg_type::CSTRINGOID;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use crate::collation::{self, Locale};
use crate::encoding;
use crate::hash::{hash_bytes, hash_bytes_extended};
use crate::numutils::parse_i32;
use crate::support::{MAX_ALLOC, Ret, bad_parameter, clip, collated, f, get, give, ok};
use crate::text::{NAME_LENGTH, length, offset};

/// What a modifier has over the length it is of.
const HEADER: i32 = 4;
/// The most characters a type can have.
const MAX_LENGTH: i32 = 10 * 1024 * 1024;

fn typmod_in(array: &Datum, type_name: &str) -> SqlResult<i32> {
    let [length] = integer_modifiers(array)?[..] else {
        return Err(bad_parameter("invalid type modifier"));
    };
    if length < 1 {
        return Err(bad_parameter(format!("length for type {type_name} must be at least 1")));
    }
    if length > MAX_LENGTH {
        return Err(bad_parameter(format!(
            "length for type {type_name} cannot exceed {MAX_LENGTH}"
        )));
    }
    Ok(HEADER + length)
}

/// The modifiers of a type, which come as an array of `cstring`.
pub fn modifiers(array: &Datum) -> SqlResult<Vec<String>> {
    let array =
        teseladb_rel_core::array::Array::from_datum(array, crate::hash::layout(CSTRINGOID)?)?;
    if array.lengths.len() != 1 {
        return Err(SqlError::new(
            states::ARRAY_SUBSCRIPT_ERROR,
            "typmod array must be one-dimensional",
        ));
    }
    let text = |v: &Option<Datum>| match v {
        Some(v) => v.as_str().map(str::to_owned),
        None => Err(SqlError::new(
            states::NULL_VALUE_NOT_ALLOWED,
            "typmod array must not contain nulls",
        )),
    };
    array.values.iter().map(text).collect()
}

/// The modifiers of a type whose modifiers are integers.
pub fn integer_modifiers(array: &Datum) -> SqlResult<Vec<i32>> {
    modifiers(array)?.iter().map(|m| parse_i32(m)).collect()
}

fn typmod_out(typmod: i32) -> String {
    if typmod > HEADER { format!("({})", typmod - HEADER) } else { String::new() }
}

/// The text without the spaces at its end, which do not count in a `character(n)`.
pub fn without_spaces(text: &[u8]) -> &[u8] {
    let end = text.iter().rposition(|b| *b != b' ').map_or(0, |at| at + 1);
    &text[..end]
}

/// The first `most` characters of a text. It fails if what is left has something that is not a space, unless it was asked
/// with a cast.
fn cut<'a>(text: &'a str, most: usize, cast: bool, type_name: &str) -> SqlResult<&'a str> {
    let (kept, rest) = text.split_at(offset(text, most));
    if cast || rest.bytes().all(|b| b == b' ') {
        return Ok(kept);
    }
    Err(SqlError::new(
        states::STRING_DATA_RIGHT_TRUNCATION,
        format!("value too long for type {type_name}({most})"),
    ))
}

fn to_bpchar(text: &str, typmod: i32, cast: bool) -> SqlResult<String> {
    if typmod < HEADER {
        return Ok(text.to_owned());
    }
    let most = (typmod - HEADER) as usize;
    let kept = cut(text, most, cast, "character")?;
    let missing = most - length(kept);
    let size = kept.len() + missing + HEADER as usize;
    if size > MAX_ALLOC {
        return Err(SqlError::internal(format!("invalid memory alloc request size {size}")));
    }
    Ok(format!("{kept}{}", " ".repeat(missing)))
}

fn to_varchar(text: &str, typmod: i32, cast: bool) -> SqlResult<&str> {
    let most = typmod - HEADER;
    if most < 0 || text.len() <= most as usize {
        return Ok(text);
    }
    cut(text, most as usize, cast, "character varying")
}

fn bpchar_in(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let result = to_bpchar(get(c.args, 0)?, get(c.args, 2)?, false);
    give(c, result)
}

fn varchar_in(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let result = to_varchar(get(c.args, 0)?, get(c.args, 2)?, false);
    give(c, result)
}

fn hash_key(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Vec<u8>> {
    let key = without_spaces(get(c.args, 0)?);
    Ok(collation::hash_key(s, c.collation, key)?.into_owned())
}

fn comparisons(table: &mut FnTable) {
    fn cmp(l: &Locale, a: &[u8], b: &[u8]) -> Ordering {
        l.compare(without_spaces(a), without_spaces(b))
    }
    fn bytes(a: &[u8], b: &[u8]) -> Ordering {
        without_spaces(a).cmp(without_spaces(b))
    }
    macro_rules! both {
        ($($name:literal, $pattern:literal: $method:ident),*) => {
            table.add(&[$(
                ($name, collated!("string comparison", |l, a: &[u8], b: &[u8]| cmp(&l, a, b).$method())),
                ($pattern, f!(|a: &[u8], b: &[u8]| bytes(a, b).$method())),
            )*])
        };
    }
    both!("bpcharlt", "bpchar_pattern_lt": is_lt, "bpcharle", "bpchar_pattern_le": is_le,
        "bpchargt", "bpchar_pattern_gt": is_gt, "bpcharge", "bpchar_pattern_ge": is_ge);
    let larger = collated!("string comparison", |l, a: &Datum, b: &Datum| {
        if cmp(&l, a.as_bytes()?, b.as_bytes()?).is_ge() { a } else { b }.clone()
    });
    let smaller = collated!("string comparison", |l, a: &Datum, b: &Datum| {
        if cmp(&l, a.as_bytes()?, b.as_bytes()?).is_le() { a } else { b }.clone()
    });
    table.add(&[
        ("bpchareq", collated!("string comparison", |l, a: &[u8], b: &[u8]| cmp(&l, a, b).is_eq())),
        ("bpcharne", collated!("string comparison", |l, a: &[u8], b: &[u8]| cmp(&l, a, b).is_ne())),
        ("bpcharcmp", collated!("string comparison", |l, a: &[u8], b: &[u8]| cmp(&l, a, b) as i32)),
        ("btbpchar_pattern_cmp", f!(|a: &[u8], b: &[u8]| bytes(a, b) as i32)),
        ("bpchar_larger", larger),
        ("bpchar_smaller", smaller),
        ("hashbpchar", |s, c| ok(hash_bytes(&hash_key(s, c)?) as i32)),
        ("hashbpcharextended", |s, c| {
            ok(hash_bytes_extended(&hash_key(s, c)?, get(c.args, 1)?) as i64)
        }),
    ]);
}

pub(crate) fn register(table: &mut FnTable) {
    comparisons(table);
    let same = f!(|v: &Datum| v.clone());
    table.add(&[
        ("bpcharin", bpchar_in),
        ("varcharin", varchar_in),
        ("bpcharout", same),
        ("varcharout", same),
        ("name_bpchar", same),
        ("bpcharrecv", |s, c| {
            let text = encoding::client_to_server(s, get(c.args, 0)?)?;
            ok(to_bpchar(&text, get(c.args, 2)?, false)?)
        }),
        ("varcharrecv", |s, c| {
            let text = encoding::client_to_server(s, get(c.args, 0)?)?;
            ok(to_varchar(&text, get(c.args, 2)?, false)?)
        }),
        ("bpcharsend", encoding::send),
        ("varcharsend", encoding::send),
        ("bpchartypmodin", f!(|a: &Datum| typmod_in(a, "char")?)),
        ("varchartypmodin", f!(|a: &Datum| typmod_in(a, "varchar")?)),
        ("bpchartypmodout", f!(|t: i32| typmod_out(t))),
        ("varchartypmodout", f!(|t: i32| typmod_out(t))),
        ("bpchar", |_, c| {
            let result = to_bpchar(get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
            give(c, result)
        }),
        ("varchar", |_, c| {
            let result = to_varchar(get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
            give(c, result)
        }),
        ("char_bpchar", f!(|v: u8| vec![v])),
        (
            "bpchar_name",
            f!(|v: &str| Datum::bytes(without_spaces(clip(v, NAME_LENGTH).as_bytes()))),
        ),
        ("bpcharlen", f!(|v: &str| length(v.trim_end_matches(' ')) as i32)),
        ("bpcharoctetlen", f!(|v: &[u8]| v.len() as i32)),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_cuts_spaces_only_unless_it_is_a_cast() {
        assert_eq!(to_bpchar("ñu", 7, false).unwrap(), "ñu ");
        assert_eq!(to_bpchar("ñu  ", 6, false).unwrap(), "ñu");
        assert_eq!(to_bpchar("ñandú", 6, true).unwrap(), "ña");
        assert!(to_bpchar("ñandú", 6, false).is_err());
        assert_eq!(to_varchar("ñu  ", 7, false).unwrap(), "ñu ");
        assert_eq!(to_varchar("ñandú", -1, false).unwrap(), "ñandú");
    }
}
