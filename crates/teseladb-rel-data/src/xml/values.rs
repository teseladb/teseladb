//! The values of SQL in a document, by section 9.8 of SQL/XML.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use crate::array::take_apart;
use crate::json::category::datetime_text;
use crate::support::Io;
use crate::support::call::IoKind;
use crate::support::typcache::{base_type, is_array};

/// How many characters of base 64 go in a line.
const LINE: usize = 72;

/// Whether the texts of `bytea` are in base 64, and not in hexadecimal.
pub(super) fn uses_base64(s: &Session) -> bool {
    s.guc.get("xmlbinary") != Some("hex")
}

/// Changes the characters that mean something in a document.
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#x0d;"),
            c => out.push(c),
        }
    }
    out
}

fn infinite(what: &str) -> SqlError {
    SqlError::new(states::DATETIME_FIELD_OVERFLOW, format!("{what} out of range"))
        .detail(format!("XML does not support infinite {what} values."))
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut width = 0;
    for part in bytes.chunks(3) {
        if width >= LINE {
            out.push_str("\r\n");
            width = 0;
        }
        let byte = |n: usize| u32::from(part.get(n).copied().unwrap_or(0));
        let group = byte(0) << 16 | byte(1) << 8 | byte(2);
        for n in 0..4 {
            let letter = LETTERS[(group >> (18 - 6 * n) & 63) as usize];
            out.push(if n <= part.len() { letter.into() } else { '=' });
        }
        width += 4;
    }
    out
}

/// The text of a value. A text only changes with `escapes`; an attribute changes it by itself.
pub(super) fn text_of(
    s: &mut Session,
    value: &Datum,
    type_oid: Oid,
    escapes: bool,
) -> SqlResult<String> {
    let type_oid = base_type(s, type_oid)?;
    let is_infinite_time = || Ok::<_, SqlError>(matches!(value.as_i64()?, i64::MIN | i64::MAX));
    match type_oid {
        t::BOOLOID => return Ok(value.as_bool()?.to_string()),
        t::DATEOID if matches!(value.as_i32()?, i32::MIN | i32::MAX) => {
            return Err(infinite("date"));
        }
        t::TIMESTAMPOID | t::TIMESTAMPTZOID if is_infinite_time()? => {
            return Err(infinite("timestamp"));
        }
        t::DATEOID | t::TIMESTAMPOID | t::TIMESTAMPTZOID => {
            return as_text(datetime_text(s, value, type_oid)?);
        }
        t::BYTEAOID => {
            let bytes = value.as_bytes()?;
            if uses_base64(s) {
                return Ok(base64(bytes));
            }
            return Ok(bytes.iter().map(|b| format!("{b:02X}")).collect());
        }
        _ => {}
    }
    if is_array(s, type_oid)? {
        s.check_stack()?;
        let array = take_apart(s, value)?.0;
        let mut out = String::new();
        for value in array.values.iter().flatten() {
            out.push_str("<element>");
            out.push_str(&text_of(s, value, array.element, true)?);
            out.push_str("</element>");
        }
        return Ok(out);
    }
    let text = as_text(Io::new(s, type_oid, IoKind::Output)?.write(s, value)?.to_vec())?;
    Ok(if type_oid == t::XMLOID || !escapes { text } else { escape(&text) })
}

fn as_text(bytes: Vec<u8>) -> SqlResult<String> {
    String::from_utf8(bytes).map_err(|_| SqlError::internal("a value has a text that is not UTF-8"))
}
