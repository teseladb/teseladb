//! The text and the binary forms of rows.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::record::{bless, deform, form, row_type};
use teseladb_rel_core::row::TupleDesc;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};

use crate::support::call::IoKind;
use crate::support::wire::{Message, put_counted};
use crate::support::{Fail, Io, Read, finish, format_type, is_space, soft};

/// The types from here on are of the user, and have other identifiers in other servers.
const FIRST_GENERATED: u32 = 10_000;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("record_in", record_in),
        ("record_out", record_out),
        ("record_recv", record_recv),
        ("record_send", record_send),
    ]);
}

/// The columns of the type an input function is asked for.
fn wanted(s: &mut Session, call: &FnCall<'_>) -> Read<Rc<TupleDesc>> {
    s.check_stack()?;
    let (type_oid, type_mod) = (call.arg_oid(1)?, call.arg_i32(2)?);
    if type_oid == pg_type::RECORDOID && type_mod < 0 {
        return soft(SqlError::new(
            states::FEATURE_NOT_SUPPORTED,
            "input of anonymous composite types is not implemented",
        ));
    }
    Ok(row_type(s, type_oid, type_mod)?)
}

fn record_in(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let value = wanted(s, call).and_then(|desc| {
        let row = read_text(s, &desc, call.arg_bytes(0)?)?;
        Ok(Some(form(s, &desc, row)?))
    });
    finish(call, value)
}

/// Reads the text of a row.
fn read_text(s: &mut Session, desc: &TupleDesc, text: &[u8]) -> Read<Row> {
    let mut p = Parser { text, at: 0 };
    p.spaces();
    if p.peek() != b'(' {
        return Err(p.malformed("Missing left parenthesis."));
    }
    p.at += 1;
    let mut values = Vec::with_capacity(desc.len());
    let mut first = true;
    for column in &desc.attributes {
        if column.dropped {
            values.push(None);
            continue;
        }
        if !first {
            if p.peek() != b',' {
                return Err(p.malformed("Too few columns."));
            }
            p.at += 1;
        }
        first = false;
        let text = p.column()?;
        let mut input = Io::new(s, column.type_oid, IoKind::Input)?;
        values.push(input.read(s, text.as_deref(), column.type_mod)?);
    }
    if p.peek() != b')' {
        return Err(p.malformed("Too many columns."));
    }
    p.at += 1;
    p.spaces();
    if p.at < text.len() {
        return Err(p.malformed("Junk after right parenthesis."));
    }
    Ok(Row(values))
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
}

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
        let message = format!("malformed record literal: \"{text}\"");
        Fail::Soft(SqlError::new(states::INVALID_TEXT_REPRESENTATION, message).detail(detail))
    }

    /// The text of a column without its quotes, or `None` when there is nothing at all.
    fn column(&mut self) -> Read<Option<Vec<u8>>> {
        let ends = |b| matches!(b, b',' | b')');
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

fn record_out(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let (desc, row) = deform(s, call.arg(0)?)?;
    let mut out = vec![b'('];
    let mut first = true;
    for (column, value) in desc.attributes.iter().zip(&row.0) {
        if column.dropped {
            continue;
        }
        if !first {
            out.push(b',');
        }
        first = false;
        if let Some(value) = value {
            let text = Io::new(s, column.type_oid, IoKind::Output)?.write(s, value)?;
            write_column(&text, &mut out);
        }
    }
    out.push(b')');
    Ok(Some(out.into()))
}

fn write_column(text: &[u8], out: &mut Vec<u8>) {
    let special = |b: &u8| b"\"\\(),".contains(b) || is_space(*b);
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

fn mismatch(message: String) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, message)
}

fn record_recv(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let desc = wanted(s, call)?;
    let mut m = Message::new(call.arg_bytes(0)?);
    let (sent, expected) = (m.i32()?, desc.attributes.iter().filter(|a| !a.dropped).count());
    if usize::try_from(sent) != Ok(expected) {
        return Err(mismatch(format!("wrong number of columns: {sent}, expected {expected}")));
    }
    let mut values = Vec::with_capacity(desc.len());
    for (i, column) in desc.attributes.iter().enumerate() {
        if column.dropped {
            values.push(None);
            continue;
        }
        let (given, wanted) = (Oid(m.u32()?), column.type_oid);
        if given != wanted && given.0 < FIRST_GENERATED && wanted.0 < FIRST_GENERATED {
            let names = [format_type(s, given)?, format_type(s, wanted)?];
            return Err(mismatch(format!(
                "binary data has type {given} ({}) instead of expected {wanted} ({}) in record column {}",
                names[0],
                names[1],
                i + 1
            )));
        }
        let length = m.i32()?;
        if length < -1 || i64::from(length) > m.rest.len() as i64 {
            return Err(SqlError::new(
                states::INVALID_BINARY_REPRESENTATION,
                "insufficient data left in message",
            ));
        }
        let bytes = if length < 0 { None } else { Some(m.take(length as usize)?) };
        let mut input = Io::new(s, wanted, IoKind::Receive)?;
        values.push(input.read(s, bytes, column.type_mod)?);
    }
    m.end()?;
    form(s, &desc, Row(values)).map(Some)
}

fn record_send(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let (desc, row) = deform(s, call.arg(0)?)?;
    let live = desc.attributes.iter().filter(|a| !a.dropped).count();
    let mut out = (live as i32).to_be_bytes().to_vec();
    for (column, value) in desc.attributes.iter().zip(&row.0) {
        if column.dropped {
            continue;
        }
        out.extend_from_slice(&column.type_oid.0.to_be_bytes());
        match value {
            None => out.extend_from_slice(&(-1i32).to_be_bytes()),
            Some(value) => {
                let bytes = Io::new(s, column.type_oid, IoKind::Send)?.write(s, value)?;
                put_counted(&mut out, &bytes);
            }
        }
    }
    Ok(Some(out.into()))
}

/// A row without a named type as a value.
pub fn anonymous(s: &mut Session, desc: &TupleDesc, row: Row) -> SqlResult<Datum> {
    let desc = bless(s, desc);
    form(s, &desc, row)
}
