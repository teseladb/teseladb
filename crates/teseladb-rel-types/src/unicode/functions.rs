//! Translated from utils/adt/varlena.c of the reference (see NOTICE): the functions of SQL about Unicode (029 FR-004).

use teseladb_rel_core::{FnTable, SqlError, SqlResult, states};

use super::normalize::{Form, normalize};
use super::{VERSION, category};
use crate::support::{bad_parameter, f, ok};

fn form(name: &str) -> SqlResult<Form> {
    match name.to_ascii_uppercase().as_str() {
        "NFC" => Ok(Form::Nfc),
        "NFD" => Ok(Form::Nfd),
        "NFKC" => Ok(Form::Nfkc),
        "NFKD" => Ok(Form::Nfkd),
        _ => Err(bad_parameter(format!("invalid normalization form: {name}"))),
    }
}

#[cold]
fn bad_pair() -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, "invalid Unicode surrogate pair")
}

/// The code of an escape and its bytes: `\XXXX`, `\uXXXX`, `\+XXXXXX` or `\UXXXXXXXX`.
fn escape(text: &str) -> Option<(u32, usize)> {
    let hex = |from: usize, digits: usize| {
        let digits = text.get(from..from + digits)?;
        let all = digits.bytes().all(|b| b.is_ascii_hexdigit());
        all.then(|| u32::from_str_radix(digits, 16).ok())
            .flatten()
            .map(|c| (c, from + digits.len()))
    };
    hex(1, 4).or_else(|| match text.as_bytes().get(1)? {
        b'u' => hex(2, 4),
        b'+' => hex(2, 6),
        b'U' => hex(2, 8),
        _ => None,
    })
}

/// A text with the escapes of its characters replaced.
pub fn unistr(text: &str) -> SqlResult<String> {
    let mut out = String::with_capacity(text.len());
    let mut high = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c != '\\' || rest.starts_with(r"\\") {
            if high.is_some() {
                return Err(bad_pair());
            }
            out.push(c);
            rest = &rest[if c == '\\' { 2 } else { c.len_utf8() }..];
            continue;
        }
        let (code, length) = escape(rest).ok_or_else(|| {
            SqlError::new(states::SYNTAX_ERROR, "invalid Unicode escape")
                .hint("Unicode escapes must be \\XXXX, \\+XXXXXX, \\uXXXX, or \\UXXXXXXXX.")
        })?;
        rest = &rest[length..];
        if code == 0 || code > 0x10_ffff {
            return Err(bad_parameter(format!("invalid Unicode code point: {code:04X}")));
        }
        match (high.take(), code) {
            (None, 0xd800..=0xdbff) => high = Some(code),
            (Some(high), 0xdc00..=0xdfff) => {
                out.extend(char::from_u32(0x1_0000 + ((high - 0xd800) << 10) + (code - 0xdc00)));
            }
            (Some(_), _) | (None, 0xdc00..=0xdfff) => return Err(bad_pair()),
            (None, _) => out.extend(char::from_u32(code)),
        }
    }
    if high.is_some() { Err(bad_pair()) } else { Ok(out) }
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("unicode_version", |_, _| ok(VERSION)),
        ("icu_unicode_version", |_, _| ok(VERSION)),
        ("unicode_assigned", f!(|v: &str| v.chars().all(|c| category(c.into()) != 0))),
        ("unicode_normalize_func", f!(|v: &str, to: &str| normalize(v, form(to)?))),
        ("unicode_is_normalized", f!(|v: &str, to: &str| normalize(v, form(to)?) == v)),
        ("unistr", f!(|v: &str| unistr(v)?)),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_make_characters() {
        assert_eq!(unistr(r"\0064at\+0000E9\\ \u00f1\U0001F600").unwrap(), "daté\\ ñ😀");
        assert_eq!(unistr(r"\D83D\DE00").unwrap(), "😀");
        for bad in [r"\D83D", r"\D83Dx", r"\DE00", r"\00", r"\x", r"\U00110000", r"\0000"] {
            assert!(unistr(bad).is_err(), "{bad}");
        }
    }
}
