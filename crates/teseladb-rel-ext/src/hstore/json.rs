//! A `hstore` as a document. In the loose one, what looks like a number or a boolean is one.

use teseladb_rel_core::{Datum, FnCall, SqlResult};
use teseladb_rel_data::json::jsonb::{Builder, Tree};
use teseladb_rel_data::json::write::escape;
use teseladb_rel_types::numeric;

use super::value::Pairs;

/// What a value is in a document.
enum Kind {
    Null,
    Bool(bool),
    Number,
    String,
}

/// Whether a text is, all of it, a number as a document writes them.
fn is_number(text: &[u8]) -> bool {
    /// What follows the digits a text starts with, if there are any.
    fn digits(text: &[u8]) -> Option<&[u8]> {
        let count = text.iter().take_while(|b| b.is_ascii_digit()).count();
        text.get(count..).filter(|_| count > 0)
    }
    let text = text.strip_prefix(b"-").unwrap_or(text);
    let whole = text.strip_prefix(b"0").or_else(|| digits(text));
    let fraction = whole.and_then(|rest| match rest.strip_prefix(b".") {
        Some(rest) => digits(rest),
        None => Some(rest),
    });
    let exponent = fraction.and_then(|rest| match rest {
        [b'e' | b'E', b'+' | b'-', rest @ ..] | [b'e' | b'E', rest @ ..] => digits(rest),
        _ => Some(rest),
    });
    exponent.is_some_and(<[u8]>::is_empty)
}

fn kind(value: Option<&[u8]>, loose: bool) -> Kind {
    match value {
        None => Kind::Null,
        Some(b"t") if loose => Kind::Bool(true),
        Some(b"f") if loose => Kind::Bool(false),
        Some(value) if loose && is_number(value) => Kind::Number,
        Some(_) => Kind::String,
    }
}

pub(super) fn to_json(c: &FnCall<'_>, loose: bool) -> SqlResult<Option<Datum>> {
    let mut out = vec![b'{'];
    for (i, (key, value)) in Pairs::new(c.arg(0)?)?.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(b", ");
        }
        escape(key, &mut out);
        out.extend_from_slice(b": ");
        let text = value.unwrap_or_default();
        match kind(value, loose) {
            Kind::Null => out.extend_from_slice(b"null"),
            Kind::Bool(value) => out.extend_from_slice(value.to_string().as_bytes()),
            Kind::Number => out.extend_from_slice(text),
            Kind::String => escape(text, &mut out),
        }
    }
    out.push(b'}');
    Ok(Some(out.into()))
}

pub(super) fn to_jsonb(c: &FnCall<'_>, loose: bool) -> SqlResult<Option<Datum>> {
    let mut document = Builder::default();
    document.begin_object();
    for (key, value) in Pairs::new(c.arg(0)?)?.iter() {
        document.key(key)?;
        let text = value.unwrap_or_default();
        document.add(match kind(value, loose) {
            Kind::Null => Tree::Null,
            Kind::Bool(value) => Tree::Bool(value),
            Kind::Number => {
                let number = numeric::parse(Datum::bytes(text).as_str()?, -1)?;
                Tree::Numeric(number.to_bytes().into())
            }
            Kind::String => Tree::String(text.into()),
        })?;
    }
    document.end()?;
    document.finish().map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_one_of_a_document() {
        for number in ["0", "-0", "1e5", "-1.50", "10.0E+3", "7e-1", "0.5"] {
            assert!(is_number(number.as_bytes()), "{number}");
        }
        for other in [
            "", "-", "012", "-012", "00", "1.", ".5", "0x1", "1_0", "NaN", " 1", "1 ", "1e", "1e+",
            "--1", "+1", "1.e5", "1.5.2",
        ] {
            assert!(!is_number(other.as_bytes()), "{other}");
        }
    }
}
