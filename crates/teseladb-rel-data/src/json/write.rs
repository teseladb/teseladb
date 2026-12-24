//! Writes values as the text of a document.

use teseladb_rel_core::record::deform;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};

use super::category::{Categorized, Category, datetime_text};
use crate::array::take_apart;

/// What goes between the parts when lines are asked for.
const LINE: &[u8] = b",\n ";

/// Writes a string with its quotes and escapes.
pub fn escape(text: &[u8], out: &mut Vec<u8>) {
    out.reserve(text.len() + 2);
    out.push(b'"');
    let mut from = 0;
    for (i, b) in text.iter().enumerate() {
        let short = match b {
            8 => b'b',
            12 => b'f',
            b'\n' => b'n',
            b'\r' => b'r',
            b'\t' => b't',
            b'"' | b'\\' => *b,
            0..=31 => 0,
            _ => continue,
        };
        out.extend_from_slice(&text[from..i]);
        from = i + 1;
        if short == 0 {
            out.extend_from_slice(format!("\\u{b:04x}").as_bytes());
        } else {
            out.extend_from_slice(&[b'\\', short]);
        }
    }
    out.extend_from_slice(&text[from..]);
    out.push(b'"');
}

/// The error of a key of a kind that cannot be one.
pub fn key_error() -> SqlError {
    SqlError::new(
        states::INVALID_PARAMETER_VALUE,
        "key value must be scalar, not array, composite, or json",
    )
}

/// Whether the text of a number is one of JSON.
pub fn is_number(text: &[u8]) -> bool {
    let digits = text.strip_prefix(b"-").unwrap_or(text);
    digits.first().is_some_and(u8::is_ascii_digit)
}

/// Writes a value; a key goes as a string.
pub fn datum(
    s: &mut Session,
    value: Option<&Datum>,
    how: &Categorized,
    key: bool,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    s.check_stack()?;
    let Some(value) = value else {
        out.extend_from_slice(b"null");
        return Ok(());
    };
    if key && how.not_a_key() {
        return Err(key_error());
    }
    let quoted = |text: &[u8], out: &mut Vec<u8>| {
        out.push(b'"');
        out.extend_from_slice(text);
        out.push(b'"');
    };
    match how.category {
        Category::Null => out.extend_from_slice(b"null"),
        Category::Array => array(s, value, false, out)?,
        Category::Composite => composite(s, value, false, out)?,
        Category::Bool => {
            let text: &[u8] = if value.as_bool()? { b"true" } else { b"false" };
            if key { quoted(text, out) } else { out.extend_from_slice(text) }
        }
        Category::Numeric => {
            let text = how.output(s, value)?;
            if !key && is_number(&text) {
                out.extend_from_slice(&text);
            } else {
                quoted(&text, out);
            }
        }
        Category::Datetime => quoted(&datetime_text(s, value, how.type_oid)?, out),
        Category::Json | Category::Jsonb => out.extend_from_slice(&how.output(s, value)?),
        Category::Cast => out.extend_from_slice(how.cast(s, value)?.as_bytes()?),
        Category::Other => escape(&how.output(s, value)?, out),
    }
    Ok(())
}

/// Writes a value of a type.
pub fn typed(
    s: &mut Session,
    value: Option<&Datum>,
    type_oid: Oid,
    key: bool,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    let how = match value {
        None if type_oid.is_valid() => Categorized::NULL,
        _ => Categorized::of_argument(s, type_oid, false)?,
    };
    datum(s, value, &how, key, out)
}

/// Writes an array, with its outermost elements in lines if asked.
pub fn array(s: &mut Session, value: &Datum, lines: bool, out: &mut Vec<u8>) -> SqlResult<()> {
    let (array, _) = take_apart(s, value)?;
    if array.values.is_empty() {
        out.extend_from_slice(b"[]");
        return Ok(());
    }
    let how = Categorized::new(s, array.element, false)?;
    let mut values = array.values.iter();
    dimension(s, &array.lengths, &mut values, &how, lines, out)
}

fn dimension<'a>(
    s: &mut Session,
    lengths: &[i32],
    values: &mut impl Iterator<Item = &'a Option<Datum>>,
    how: &Categorized,
    lines: bool,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    let Some((length, inner)) = lengths.split_first() else { return Ok(()) };
    out.push(b'[');
    for i in 0..*length {
        if i > 0 {
            out.extend_from_slice(if lines { LINE } else { b"," });
        }
        if inner.is_empty() {
            datum(s, values.next().and_then(Option::as_ref), how, false, out)?;
        } else {
            dimension(s, inner, values, how, false, out)?;
        }
    }
    out.push(b']');
    Ok(())
}

/// Writes a row, with its columns in lines if asked.
pub fn composite(s: &mut Session, value: &Datum, lines: bool, out: &mut Vec<u8>) -> SqlResult<()> {
    let (desc, row) = deform(s, value)?;
    out.push(b'{');
    let mut first = true;
    for (column, value) in desc.attributes.iter().zip(&row.0) {
        if column.dropped {
            continue;
        }
        if !first {
            out.extend_from_slice(if lines { LINE } else { b"," });
        }
        first = false;
        escape(column.name.as_bytes(), out);
        out.push(b':');
        typed(s, value.as_ref(), column.type_oid, false, out)?;
    }
    out.push(b'}');
    Ok(())
}
