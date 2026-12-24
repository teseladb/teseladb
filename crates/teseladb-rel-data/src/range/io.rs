//! The text and the binary forms of ranges.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::{
    Bound, EMPTY, LOWER_INCLUSIVE, LOWER_INFINITE, Range, RangeInfo, UPPER_INCLUSIVE,
    UPPER_INFINITE, range_info, take_apart,
};
use crate::support::call::IoKind;
use crate::support::wire::{Message, put_counted};
use crate::support::{Fail, Io, Read, finish, is_space};

/// The text of a range without values.
pub const EMPTY_TEXT: &str = "empty";

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("range_in", range_in),
        ("range_out", range_out),
        ("range_recv", range_recv),
        ("range_send", range_send),
        ("anyrange_out", range_out),
        ("anycompatiblerange_out", range_out),
    ]);
}

fn range_in(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let info = range_info(s, call.arg_oid(1)?)?;
    let type_mod = call.arg_i32(2)?;
    let value = read_text(s, &info, call.arg_bytes(0)?, type_mod)
        .and_then(|range| Ok(Some(range.to_datum(&info)?)));
    finish(call, value)
}

/// Reads the text of a range.
pub fn read_text(s: &mut Session, info: &RangeInfo, text: &[u8], type_mod: i32) -> Read<Range> {
    let mut input = Io::new(s, info.subtype, IoKind::Input)?;
    let mut p = Parser { text, at: 0 };
    let Some((mut lower, mut upper, texts)) = p.range()? else {
        return Ok(Range::empty(info.type_oid));
    };
    for (bound, text) in [&mut lower, &mut upper].into_iter().zip(texts) {
        if let Some(text) = text {
            bound.value = input.read(s, Some(&text), type_mod)?;
        }
    }
    info.make(s, lower, upper)
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
}

type Parsed = (Bound, Bound, [Option<Vec<u8>>; 2]);

impl Parser<'_> {
    fn peek(&self) -> u8 {
        self.text.get(self.at).copied().unwrap_or(0)
    }

    fn spaces(&mut self) {
        while is_space(self.peek()) {
            self.at += 1;
        }
    }

    #[cold]
    fn malformed(&self, detail: &str) -> Fail {
        let text = String::from_utf8_lossy(self.text);
        Fail::Soft(
            SqlError::new(
                states::INVALID_TEXT_REPRESENTATION,
                format!("malformed range literal: \"{text}\""),
            )
            .detail(detail),
        )
    }

    fn end(&mut self, detail: &str) -> Read<()> {
        self.spaces();
        if self.at < self.text.len() { Err(self.malformed(detail)) } else { Ok(()) }
    }

    /// The bounds without their values and the texts of those, or `None` for the empty range.
    fn range(&mut self) -> Read<Option<Parsed>> {
        self.spaces();
        let rest = &self.text[self.at..];
        if rest.len() >= EMPTY_TEXT.len()
            && rest[..EMPTY_TEXT.len()].eq_ignore_ascii_case(EMPTY_TEXT.as_bytes())
        {
            self.at += EMPTY_TEXT.len();
            self.end("Junk after \"empty\" key word.")?;
            return Ok(None);
        }
        let (mut lower, mut upper) = (Bound::infinite(true), Bound::infinite(false));
        lower.inclusive = match self.peek() {
            b'[' => true,
            b'(' => false,
            _ => return Err(self.malformed("Missing left parenthesis or bracket.")),
        };
        self.at += 1;
        let first = self.bound()?;
        if self.peek() != b',' {
            return Err(self.malformed("Missing comma after lower bound."));
        }
        self.at += 1;
        let second = self.bound()?;
        upper.inclusive = match self.peek() {
            b']' => true,
            b')' => false,
            _ => return Err(self.malformed("Too many commas.")),
        };
        self.at += 1;
        self.end("Junk after right parenthesis or bracket.")?;
        Ok(Some((lower, upper, [first, second])))
    }

    /// The text of a bound without its quotes, or `None` when there is nothing at all.
    fn bound(&mut self) -> Read<Option<Vec<u8>>> {
        let ends = |b| matches!(b, b',' | b')' | b']');
        if ends(self.peek()) {
            return Ok(None);
        }
        let (mut out, mut quoted) = (Vec::new(), false);
        while quoted || !ends(self.peek()) {
            let next = self.text.get(self.at).copied();
            self.at += 1;
            match next {
                None => return Err(self.malformed("Unexpected end of input.")),
                Some(b'\\') => {
                    let Some(next) = self.text.get(self.at) else {
                        return Err(self.malformed("Unexpected end of input."));
                    };
                    out.push(*next);
                    self.at += 1;
                }
                Some(b'"') if !quoted => quoted = true,
                Some(b'"') if self.peek() == b'"' => {
                    out.push(b'"');
                    self.at += 1;
                }
                Some(b'"') => quoted = false,
                Some(b) => out.push(b),
            }
        }
        Ok(Some(out))
    }
}

fn range_out(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let (info, range) = take_apart(s, call.arg(0)?)?;
    let mut output = Io::new(s, info.subtype, IoKind::Output)?;
    let mut out = Vec::new();
    write_text(s, &mut output, &range, &mut out)?;
    Ok(Some(out.into()))
}

/// Appends the text of a range. `output` writes its bounds.
pub fn write_text(
    s: &mut Session,
    output: &mut Io,
    range: &Range,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    if range.empty {
        out.extend_from_slice(EMPTY_TEXT.as_bytes());
        return Ok(());
    }
    out.push(if range.lower.inclusive { b'[' } else { b'(' });
    if let Some(value) = &range.lower.value {
        write_bound(&output.write(s, value)?, out);
    }
    out.push(b',');
    if let Some(value) = &range.upper.value {
        write_bound(&output.write(s, value)?, out);
    }
    out.push(if range.upper.inclusive { b']' } else { b')' });
    Ok(())
}

fn write_bound(text: &[u8], out: &mut Vec<u8>) {
    let special = |b: &u8| b"\"\\()[],".contains(b) || is_space(*b);
    let quoted = text.is_empty() || text.iter().any(special);
    if quoted {
        out.push(b'"');
    }
    for b in text {
        if matches!(b, b'"' | b'\\') {
            out.push(*b);
        }
        out.push(*b);
    }
    if quoted {
        out.push(b'"');
    }
}

fn range_recv(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let info = range_info(s, call.arg_oid(1)?)?;
    let range = receive(s, &info, call.arg_bytes(0)?, call.arg_i32(2)?)?;
    range.to_datum(&info).map(Some)
}

/// Reads the binary form of a range.
pub(crate) fn receive(
    s: &mut Session,
    info: &RangeInfo,
    bytes: &[u8],
    type_mod: i32,
) -> SqlResult<Range> {
    let mut input = Io::new(s, info.subtype, IoKind::Receive)?;
    let mut message = Message::new(bytes);
    let flags = message.u8()?;
    let mut bound = |has: bool, inclusive: bool, lower: bool| -> SqlResult<Bound> {
        let mut value = None;
        if has && flags & EMPTY == 0 {
            let length = message.u32()? as usize;
            value = input.read(s, Some(message.take(length)?), type_mod)?;
        }
        Ok(Bound { value, inclusive, lower })
    };
    let lower = bound(flags & LOWER_INFINITE == 0, flags & LOWER_INCLUSIVE != 0, true)?;
    let upper = bound(flags & UPPER_INFINITE == 0, flags & UPPER_INCLUSIVE != 0, false)?;
    message.end()?;
    if flags & EMPTY != 0 {
        return Ok(Range::empty(info.type_oid));
    }
    Ok(info.make(s, lower, upper)?)
}

fn range_send(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let (info, range) = take_apart(s, call.arg(0)?)?;
    let mut output = Io::new(s, info.subtype, IoKind::Send)?;
    let mut out = Vec::new();
    send(s, &mut output, &range, &mut out)?;
    Ok(Some(out.into()))
}

/// Appends the binary form of a range. `output` writes its bounds.
pub(crate) fn send(
    s: &mut Session,
    output: &mut Io,
    range: &Range,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    out.push(range.flags());
    if range.empty {
        return Ok(());
    }
    for value in [&range.lower.value, &range.upper.value].into_iter().flatten() {
        put_counted(out, &output.write(s, value)?);
    }
    Ok(())
}
