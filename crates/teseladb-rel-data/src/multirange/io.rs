//! The text and the binary forms of multiranges.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{Multirange, take_apart};
use crate::range::{self, RangeInfo, multirange_info};
use crate::support::call::IoKind;
use crate::support::wire::{Message, put_counted};
use crate::support::{Fail, Io, Read, finish, is_space};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("multirange_in", multirange_in),
        ("multirange_out", multirange_out),
        ("multirange_recv", multirange_recv),
        ("multirange_send", multirange_send),
        ("anymultirange_out", multirange_out),
        ("anycompatiblemultirange_out", multirange_out),
    ]);
}

fn multirange_in(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let info = multirange_info(s, call.arg_oid(1)?)?;
    let type_mod = call.arg_i32(2)?;
    let value = read_text(s, &info, call.arg_bytes(0)?, type_mod)
        .and_then(|value| Ok(Some(value.to_datum(&info)?)));
    finish(call, value)
}

/// Where the reader of the text is.
#[derive(Clone, Copy)]
enum At {
    BeforeRange,
    InRange,
    Escaped,
    Quoted,
    QuotedEscaped,
    AfterRange,
}

/// Reads the text of a multirange.
pub fn read_text(
    s: &mut Session,
    info: &RangeInfo,
    text: &[u8],
    type_mod: i32,
) -> Read<Multirange> {
    let malformed = |detail: &str| {
        let text = String::from_utf8_lossy(text);
        Fail::Soft(
            SqlError::new(
                states::INVALID_TEXT_REPRESENTATION,
                format!("malformed multirange literal: \"{text}\""),
            )
            .detail(detail),
        )
    };
    let mut i = text.iter().take_while(|b| is_space(**b)).count();
    if text.get(i) != Some(&b'{') {
        return Err(malformed("Missing left brace."));
    }
    let (mut at, mut start, mut seen, mut ranges) = (At::BeforeRange, 0, false, Vec::new());
    loop {
        i += 1;
        let Some(b) = text.get(i).copied() else {
            return Err(malformed("Unexpected end of input."));
        };
        // A space says nothing, not even after a backslash.
        if is_space(b) {
            continue;
        }
        at = match (at, b) {
            (At::BeforeRange, b'[' | b'(') => {
                start = i;
                At::InRange
            }
            (At::BeforeRange, b'}') if !seen => break,
            (At::BeforeRange, _) => {
                let length = range::EMPTY_TEXT.len();
                let word = text.get(i..i + length).unwrap_or_default();
                if !word.eq_ignore_ascii_case(range::EMPTY_TEXT.as_bytes()) {
                    return Err(malformed("Expected range start."));
                }
                seen = true;
                i += length - 1;
                At::AfterRange
            }
            (At::InRange, b']' | b')') => {
                seen = true;
                ranges.push(range::read_text(s, info, &text[start..=i], type_mod)?);
                At::AfterRange
            }
            (At::InRange, b'"') => At::Quoted,
            (At::InRange, b'\\') => At::Escaped,
            (At::Escaped, _) => At::InRange,
            (At::Quoted, b'"') if text.get(i + 1) == Some(&b'"') => {
                i += 1;
                At::Quoted
            }
            (At::Quoted, b'"') => At::InRange,
            (At::Quoted, b'\\') => At::QuotedEscaped,
            (At::QuotedEscaped, _) => At::Quoted,
            (At::InRange | At::Quoted, _) => at,
            (At::AfterRange, b',') => At::BeforeRange,
            (At::AfterRange, b'}') => break,
            (At::AfterRange, _) => return Err(malformed("Expected comma or end of multirange.")),
        };
    }
    if text[i + 1..].iter().any(|b| !is_space(*b)) {
        return Err(malformed("Junk after closing right brace."));
    }
    Ok(Multirange::new(s, info, ranges)?)
}

fn multirange_out(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (info, value) = take_apart(s, call.arg(0)?)?;
    let mut output = Io::new(s, info.subtype, IoKind::Output)?;
    let mut out = vec![b'{'];
    for (i, range) in value.ranges.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        range::write_text(s, &mut output, range, &mut out)?;
    }
    out.push(b'}');
    Ok(Some(out.into()))
}

fn multirange_recv(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let info = multirange_info(s, call.arg_oid(1)?)?;
    let type_mod = call.arg_i32(2)?;
    let mut message = Message::new(call.arg_bytes(0)?);
    let count = message.i32()?;
    if !(0..=(crate::support::MAX_VALUE / 8) as i32).contains(&count) {
        let size = i64::from(count) as u64;
        return Err(SqlError::internal(format!(
            "invalid memory alloc request size {}",
            size.wrapping_mul(8)
        )));
    }
    let mut ranges = Vec::new();
    for _ in 0..count {
        let length = message.u32()? as usize;
        ranges.push(range::receive(s, &info, message.take(length)?, type_mod)?);
    }
    message.end()?;
    Multirange::new(s, &info, ranges)?.to_datum(&info).map(Some)
}

fn multirange_send(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (info, value) = take_apart(s, call.arg(0)?)?;
    let mut output = Io::new(s, info.subtype, IoKind::Send)?;
    let mut out = (value.ranges.len() as i32).to_be_bytes().to_vec();
    for range in &value.ranges {
        let mut one = Vec::new();
        range::send(s, &mut output, range, &mut one)?;
        put_counted(&mut out, &one);
    }
    Ok(Some(out.into()))
}
