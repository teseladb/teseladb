//! Translated from utils/adt/oid.c, oid8.c, xid.c, tid.c, pg_lsn.c, bool.c and char.c of the reference (see NOTICE):
//! identifiers, positions, `boolean` and `"char"`.

use std::cmp::Ordering;

use teseladb_rel_core::ids::pg_type::OIDOID;
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::{Datum, FnTable, Oid, SqlError, SqlResult, states};

use crate::numeric::{self, Numeric};
use crate::numutils::{is_space, parse_u32, parse_u32_prefix, parse_u64, skip_spaces, strtou64};
use crate::support::{
    Ret, agg_state, agg_state_opt, bad_syntax, compare, f, get_opt, ok, out_of_range, soft,
};
use crate::vector;
use crate::wire::Message;

/// The first transaction a user can have.
const FIRST_NORMAL_XID: u32 = 3;

fn oid_vector_in(text: &str) -> SqlResult<Datum> {
    let (mut rest, mut values) = (text, Vec::new());
    loop {
        rest = &rest[rest.len() - skip_spaces(rest.as_bytes()).len()..];
        if rest.is_empty() {
            return vector::build(OIDOID, values);
        }
        let (value, after) = parse_u32_prefix(rest, "oid")?;
        values.push(Oid(value));
        rest = after;
    }
}

/// Vectors order by their length first.
fn compare_vectors(a: &Datum, b: &Datum) -> SqlResult<i32> {
    let (a, b): (Vec<Oid>, Vec<Oid>) = (vector::values(a, OIDOID)?, vector::values(b, OIDOID)?);
    Ok(if a.len() == b.len() { a.cmp(&b) as i32 } else { a.len() as i32 - b.len() as i32 })
}

fn oids(table: &mut FnTable) {
    fn two(a: Oid, b: Oid) -> Ordering {
        a.cmp(&b)
    }
    fn eight(a: u64, b: u64) -> Ordering {
        a.cmp(&b)
    }
    table.add(&compare!(Oid, two, ["oideq", "oidne", "oidlt", "oidle", "oidgt", "oidge"]));
    table.add(&compare!(u64, eight, ["oid8eq", "oid8ne", "oid8lt", "oid8le", "oid8gt", "oid8ge"]));
    table.add(&compare!(u64, eight, ["xid8eq", "xid8ne", "xid8lt", "xid8le", "xid8gt", "xid8ge"]));
    table.add(&compare!(
        u64,
        eight,
        ["pg_lsn_eq", "pg_lsn_ne", "pg_lsn_lt", "pg_lsn_le", "pg_lsn_gt", "pg_lsn_ge"]
    ));
    let receive = f!(|m: &[u8]| Oid(Message::whole(m, |m| m.u32())?));
    let send = f!(|v: u32| v.to_be_bytes().to_vec());
    let receive8 = f!(|m: &[u8]| Message::whole(m, |m| m.i64())?);
    let send8 = f!(|v: i64| v.to_be_bytes().to_vec());
    let order8 = f!(|a: u64, b: u64| a.cmp(&b) as i32);
    let larger8 = f!(|a: u64, b: u64| a.max(b) as i64);
    let smaller8 = f!(|a: u64, b: u64| a.min(b) as i64);
    let out = f!(|v: u32| v.to_string());
    let out8 = f!(|v: u64| v.to_string());
    let same = f!(|a: u32, b: u32| a == b);
    // The operators of an `xid` and an `integer` have the functions of two `xid`.
    let same_xid = f!(|a: Oid, b: &Datum| a == b.clone().held_as(Storage::Oid).as_oid()?);
    let other_xid = f!(|a: Oid, b: &Datum| a != b.clone().held_as(Storage::Oid).as_oid()?);
    table.add(&[
        ("oidin", soft!(|t: &str| parse_u32(t, "oid").map(Oid))),
        ("xidin", soft!(|t: &str| parse_u32(t, "xid").map(Oid))),
        ("cidin", soft!(|t: &str| parse_u32(t, "cid").map(Oid))),
        ("oid8in", soft!(|t: &str| parse_u64(t, "oid8").map(|v| v as i64))),
        ("xid8in", soft!(|t: &str| parse_u64(t, "xid8").map(|v| v as i64))),
        ("oidout", out),
        ("xidout", out),
        ("cidout", out),
        ("oid8out", out8),
        ("xid8out", out8),
        ("oidrecv", receive),
        ("xidrecv", receive),
        ("cidrecv", receive),
        ("oidsend", send),
        ("xidsend", send),
        ("cidsend", send),
        ("oid8recv", receive8),
        ("xid8recv", receive8),
        ("pg_lsn_recv", receive8),
        ("oid8send", send8),
        ("xid8send", send8),
        ("pg_lsn_send", send8),
        ("xideq", same_xid),
        ("cideq", same),
        ("xidneq", other_xid),
        ("btoidcmp", f!(|a: Oid, b: Oid| a.cmp(&b) as i32)),
        ("btoid8cmp", order8),
        ("xid8cmp", order8),
        ("pg_lsn_cmp", order8),
        ("oidlarger", f!(|a: Oid, b: Oid| a.max(b))),
        ("oidsmaller", f!(|a: Oid, b: Oid| a.min(b))),
        ("oid8larger", larger8),
        ("oid8smaller", smaller8),
        ("xid8_larger", larger8),
        ("xid8_smaller", smaller8),
        ("pg_lsn_larger", larger8),
        ("pg_lsn_smaller", smaller8),
        ("xid8toxid", f!(|v: u64| Oid(v as u32))),
        ("xid_age", |s, c| {
            let xid: Option<u32> = get_opt(c.args, 0)?;
            let now = s.txn().xid(s)? as u32;
            let xid = xid.unwrap_or(0);
            ok(if xid < FIRST_NORMAL_XID { i32::MAX } else { now.wrapping_sub(xid) as i32 })
        }),
        // There are no groups of transactions, so the next one is always the first.
        ("mxid_age", f!(|v: u32| if v == 0 { i32::MAX } else { 1u32.wrapping_sub(v) as i32 })),
        ("oidvectorin", soft!(|t: &str| oid_vector_in(t))),
        (
            "oidvectorout",
            f!(|v: &Datum| {
                let values: Vec<Oid> = vector::values(v, OIDOID)?;
                values.iter().map(Oid::to_string).collect::<Vec<_>>().join(" ")
            }),
        ),
        ("oidvectorrecv", f!(|m: &[u8]| vector::receive::<Oid>(m, OIDOID, "oidvector")?)),
        ("oidvectorsend", f!(|v: &Datum| vector::send::<Oid>(v, OIDOID)?)),
        ("btoidvectorcmp", f!(|a: &Datum, b: &Datum| compare_vectors(a, b)?)),
        ("oidvectoreq", f!(|a: &Datum, b: &Datum| compare_vectors(a, b)? == 0)),
        ("oidvectorne", f!(|a: &Datum, b: &Datum| compare_vectors(a, b)? != 0)),
        ("oidvectorlt", f!(|a: &Datum, b: &Datum| compare_vectors(a, b)? < 0)),
        ("oidvectorle", f!(|a: &Datum, b: &Datum| compare_vectors(a, b)? <= 0)),
        ("oidvectorgt", f!(|a: &Datum, b: &Datum| compare_vectors(a, b)? > 0)),
        ("oidvectorge", f!(|a: &Datum, b: &Datum| compare_vectors(a, b)? >= 0)),
    ]);
}

/// The block and the place in it of a `tid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tid {
    /// The block.
    pub block: u32,
    /// The place, from 1.
    pub offset: u16,
}

impl Tid {
    /// Reads the value: the high half of the block, the low one and the place.
    pub fn read(bytes: &[u8]) -> SqlResult<Tid> {
        let &[a, b, c, d, e, f] = bytes else {
            return Err(SqlError::new(states::DATA_CORRUPTED, "a tid does not have six bytes"));
        };
        let block =
            u32::from(u16::from_le_bytes([a, b])) << 16 | u32::from(u16::from_le_bytes([c, d]));
        Ok(Tid { block, offset: u16::from_le_bytes([e, f]) })
    }

    /// The value.
    pub fn to_datum(self) -> Datum {
        let half = |v: u32| (v as u16).to_le_bytes();
        let (high, low, at) = (half(self.block >> 16), half(self.block), self.offset.to_le_bytes());
        Datum::bytes([high[0], high[1], low[0], low[1], at[0], at[1]])
    }

    fn parse(text: &str) -> SqlResult<Tid> {
        let bad = || bad_syntax("tid", text);
        let bytes = text.as_bytes();
        let mut starts = Vec::new();
        for (i, b) in bytes.iter().enumerate().take_while(|(_, b)| **b != b')') {
            if starts.len() < 2 && (*b == b',' || (*b == b'(' && starts.is_empty())) {
                starts.push(i + 1);
            }
        }
        let [block, offset] = starts[..] else { return Err(bad()) };
        let number = |start: usize, end: u8| {
            let (value, length) = strtou64(&bytes[start..], 10);
            let ends = bytes.get(start + length) == Some(&end);
            value.filter(|_| ends).ok_or_else(bad)
        };
        let block = number(block, b',')?;
        if block > u64::from(u32::MAX) && block as i64 != i64::from(block as i32) {
            return Err(bad());
        }
        let offset = u16::try_from(number(offset, b')')?).map_err(|_| bad())?;
        Ok(Tid { block: block as u32, offset })
    }
}

fn tids(table: &mut FnTable) {
    fn two(a: &[u8], b: &[u8]) -> SqlResult<Ordering> {
        Ok(Tid::read(a)?.cmp(&Tid::read(b)?))
    }
    table.add(&[
        ("tidin", soft!(|t: &str| Tid::parse(t).map(Tid::to_datum))),
        (
            "tidout",
            f!(|v: &[u8]| {
                let tid = Tid::read(v)?;
                format!("({},{})", tid.block, tid.offset)
            }),
        ),
        (
            "tidrecv",
            f!(|m: &[u8]| {
                Message::whole(m, |m| Ok(Tid { block: m.u32()?, offset: m.u16()? }))?.to_datum()
            }),
        ),
        (
            "tidsend",
            f!(|v: &[u8]| {
                let tid = Tid::read(v)?;
                [&tid.block.to_be_bytes()[..], &tid.offset.to_be_bytes()].concat()
            }),
        ),
        ("tideq", f!(|a: &[u8], b: &[u8]| two(a, b)?.is_eq())),
        ("tidne", f!(|a: &[u8], b: &[u8]| two(a, b)?.is_ne())),
        ("tidlt", f!(|a: &[u8], b: &[u8]| two(a, b)?.is_lt())),
        ("tidle", f!(|a: &[u8], b: &[u8]| two(a, b)?.is_le())),
        ("tidgt", f!(|a: &[u8], b: &[u8]| two(a, b)?.is_gt())),
        ("tidge", f!(|a: &[u8], b: &[u8]| two(a, b)?.is_ge())),
        ("bttidcmp", f!(|a: &[u8], b: &[u8]| two(a, b)? as i32)),
        (
            "tidlarger",
            f!(|a: &[u8], b: &[u8]| Datum::bytes(if two(a, b)?.is_ge() { a } else { b })),
        ),
        (
            "tidsmaller",
            f!(|a: &[u8], b: &[u8]| Datum::bytes(if two(a, b)?.is_le() { a } else { b })),
        ),
        ("tid_block", f!(|v: &[u8]| i64::from(Tid::read(v)?.block))),
        ("tid_offset", f!(|v: &[u8]| i32::from(Tid::read(v)?.offset))),
    ]);
}

/// A position of the log from its text.
pub fn parse_lsn(text: &str) -> SqlResult<u64> {
    let half = |t: &str| {
        let hex = (1..=8).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit());
        hex.then(|| u64::from_str_radix(t, 16).ok()).flatten()
    };
    text.split_once('/')
        .and_then(|(high, low)| Some(half(high)? << 32 | half(low)?))
        .ok_or_else(|| bad_syntax("pg_lsn", text))
}

fn move_lsn(lsn: u64, bytes: &[u8], back: bool) -> SqlResult<i64> {
    let bytes = Numeric::from_bytes(bytes)?;
    if bytes.is_nan() {
        return Err(SqlError::unsupported(if back {
            "cannot subtract NaN from pg_lsn"
        } else {
            "cannot add NaN to pg_lsn"
        }));
    }
    let lsn = Numeric::from(lsn);
    let sum = if back { numeric::sub(&lsn, &bytes)? } else { numeric::add(&lsn, &bytes)? };
    sum.to_lsn().map(|v| v as i64)
}

fn lsns(table: &mut FnTable) {
    table.add(&[
        ("pg_lsn_in", soft!(|t: &str| parse_lsn(t).map(|v| v as i64))),
        ("pg_lsn_out", f!(|v: u64| format!("{:X}/{:08X}", v >> 32, v as u32))),
        ("pg_lsn_mi", f!(|a: u64, b: u64| numeric::sub(&Numeric::from(a), &Numeric::from(b))?)),
        ("pg_lsn_pli", f!(|lsn: u64, n: &[u8]| move_lsn(lsn, n, false)?)),
        ("pg_lsn_mii", f!(|lsn: u64, n: &[u8]| move_lsn(lsn, n, true)?)),
    ]);
}

/// A boolean from any of its spellings, or from the start of one that no other shares.
pub fn parse_bool(text: &str) -> Option<bool> {
    let text = text.to_ascii_lowercase();
    let starts = |word: &str, least: usize| text.len() >= least && word.starts_with(&text);
    match text.as_bytes() {
        [b't', ..] if starts("true", 1) => Some(true),
        [b'f', ..] if starts("false", 1) => Some(false),
        [b'y', ..] if starts("yes", 1) => Some(true),
        [b'n', ..] if starts("no", 1) => Some(false),
        [b'o', ..] if text == "on" => Some(true),
        [b'o', ..] if starts("off", 2) => Some(false),
        b"1" => Some(true),
        b"0" => Some(false),
        _ => None,
    }
}

#[derive(Default)]
struct BoolCount {
    all: i64,
    yes: i64,
}

fn count(c: &mut teseladb_rel_core::FnCall<'_>, by: i64) -> Ret {
    let value: Option<bool> = get_opt(c.args, 1)?;
    let state = agg_state(c, BoolCount::default)?;
    if let Some(value) = value {
        state.all += by;
        state.yes += if value { by } else { 0 };
    }
    Ok(None)
}

fn counted(c: &mut teseladb_rel_core::FnCall<'_>, all: bool) -> Ret {
    let state = agg_state_opt::<BoolCount>(c)?;
    Ok(state.filter(|s| s.all > 0).map(|s| if all { s.yes == s.all } else { s.yes > 0 }.into()))
}

fn booleans(table: &mut FnTable) {
    fn two(a: bool, b: bool) -> Ordering {
        a.cmp(&b)
    }
    let word = f!(|v: bool| if v { "true" } else { "false" });
    table.add(&compare!(bool, two, ["booleq", "boolne", "boollt", "boolle", "boolgt", "boolge"]));
    table.add(&[
        (
            "boolin",
            soft!(|t: &str| {
                parse_bool(t.trim_matches(|c| u8::try_from(c).is_ok_and(is_space)))
                    .ok_or_else(|| bad_syntax("boolean", t))
            }),
        ),
        ("boolout", f!(|v: bool| if v { "t" } else { "f" })),
        ("booltext", word),
        ("boolrecv", f!(|m: &[u8]| Message::whole(m, |m| m.u8())? != 0)),
        ("boolsend", f!(|v: bool| vec![u8::from(v)])),
        ("btboolcmp", f!(|a: bool, b: bool| i32::from(a) - i32::from(b))),
        ("booland_statefunc", f!(|a: bool, b: bool| a && b)),
        ("boolor_statefunc", f!(|a: bool, b: bool| a || b)),
        ("bool_accum", |_, c| count(c, 1)),
        ("bool_accum_inv", |_, c| {
            if agg_state_opt::<BoolCount>(c)?.is_none() {
                return Err(SqlError::internal("bool_accum_inv called with NULL state"));
            }
            count(c, -1)
        }),
        ("bool_alltrue", |_, c| counted(c, true)),
        ("bool_anytrue", |_, c| counted(c, false)),
    ]);
}

fn char_in(text: &[u8]) -> u8 {
    match text {
        [b'\\', a @ b'0'..=b'7', b @ b'0'..=b'7', c @ b'0'..=b'7'] => {
            (a - b'0') << 6 | (b - b'0') << 3 | (c - b'0')
        }
        _ => text.first().copied().unwrap_or(0),
    }
}

/// The text of a `"char"`: nothing for a zero and an octal escape for what is not ASCII.
pub fn char_text(v: u8) -> String {
    match v {
        0 => String::new(),
        128.. => format!("\\{v:03o}"),
        _ => (v as char).to_string(),
    }
}

fn chars(table: &mut FnTable) {
    fn two(a: u8, b: u8) -> Ordering {
        a.cmp(&b)
    }
    let read = f!(|t: &[u8]| char_in(t));
    let write = f!(|v: u8| char_text(v));
    table.add(&compare!(u8, two, ["chareq", "charne", "charlt", "charle", "chargt", "charge"]));
    table.add(&[
        ("charin", read),
        ("text_char", read),
        ("charout", write),
        ("char_text", write),
        ("charrecv", f!(|m: &[u8]| Message::whole(m, |m| m.u8())?)),
        ("charsend", f!(|v: u8| vec![v])),
        ("btcharcmp", f!(|a: u8, b: u8| i32::from(a) - i32::from(b))),
        ("chartoi4", f!(|v: u8| i32::from(v as i8))),
        (
            "i4tochar",
            soft!(|v: i32| {
                i8::try_from(v).map(|v| v as u8).map_err(|_| out_of_range("\"char\""))
            }),
        ),
    ]);
}

pub(crate) fn register(table: &mut FnTable) {
    oids(table);
    tids(table);
    lsns(table);
    booleans(table);
    chars(table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boolean_takes_the_start_of_its_words() {
        for (text, value) in
            [("t", true), ("TR", true), ("fals", false), ("of", false), ("on", true)]
        {
            assert_eq!(parse_bool(text), Some(value), "{text}");
        }
        for bad in ["", "o", "truex", "yeah", "11", "000", "nay"] {
            assert_eq!(parse_bool(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_tid_keeps_its_two_numbers() {
        let tid = Tid::parse("(4294967295,65535)").unwrap();
        assert_eq!(Tid::read(tid.to_datum().as_bytes().unwrap()).unwrap(), tid);
        assert_eq!(Tid::parse("(-1,0)").unwrap().block, u32::MAX);
        for bad in ["(4294967296,1)", "(1,65536)", "(0)", "(1,x)"] {
            assert!(Tid::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_position_needs_its_slash() {
        assert_eq!(parse_lsn("16/B374D848").unwrap(), 0x16_b374_d848);
        for bad in ["G/0", "-1/0", " 0/12345678", "ABCD/", "/ABCD", "0/123456789"] {
            assert!(parse_lsn(bad).is_err(), "{bad}");
        }
    }
}
