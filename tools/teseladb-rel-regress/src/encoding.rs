//! The functions that try the encodings, with texts that are not valid too.

use teseladb_rel_core::fmgr::PgFn;
use teseladb_rel_core::record;
use teseladb_rel_core::{
    Attribute, FnCall, Oid, Row, Session, Severity, SqlError, SqlResult, TupleDesc, ids::pg_type,
    states,
};
use teseladb_rel_types::encoding::names::{self, UTF8};
use teseladb_rel_types::encoding::{invalid_bytes, run_conversion, verify};

use crate::{Given, void};

pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("test_enc_setup", setup),
    ("test_enc_conversion", conversion),
    ("test_bytea_to_text", same),
    ("test_text_to_bytea", same),
    ("test_mblen_func", length),
    ("test_valid_server_encoding", is_of_server),
];

/// The value of a type as one of another, whatever its bytes are.
fn same(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    Ok(Some(call.arg(0)?.clone()))
}

/// Tries that the bytes that no text has are not valid in any encoding.
fn setup(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    let warn = |text: String| {
        s.notice(SqlError::message(Severity::Warning, states::SUCCESSFUL_COMPLETION, text));
    };
    let encodings = (0..).map_while(|e| Some((e, names::name(e)?)));
    for (encoding, name) in encodings.filter(|(e, _)| verify::max_length(*e) > 1) {
        let invalid = [if encoding == UTF8 { 0xc0 } else { 0x8d }, b' '];
        let length = verify::char_length(encoding, &invalid).unwrap_or_default();
        if length != 2 {
            warn(format!("official invalid string for encoding \"{name}\" has mblen {length}"));
        }
        let mut long = [b' '; 16];
        long[..2].copy_from_slice(&invalid);
        for (what, bytes) in [
            ("official invalid string", &invalid[..]),
            ("first byte of official invalid string", &invalid[..1]),
            ("official invalid string with trailing data", &long[..]),
        ] {
            let valid = verify::verify_text(encoding, bytes);
            if valid != 0 {
                warn(format!("{what} for encoding \"{name}\" has valid prefix of length {valid}"));
            }
        }
    }
    void()
}

/// The encoding of a name that is an argument.
fn named(call: &FnCall<'_>, at: usize, what: &str) -> SqlResult<i32> {
    let name = call.arg_str(at)?;
    names::by_name(name).ok_or_else(|| {
        let message = format!("invalid {what} encoding name \"{name}\"");
        SqlError::new(states::INVALID_PARAMETER_VALUE, message)
    })
}

/// How many bytes a conversion reads, and the text it gives.
fn conversion(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let [from, to] = [named(call, 1, "source")?, named(call, 2, "destination")?];
    let (bytes, no_error) = (call.arg_bytes(0)?, call.arg_bool(3)?);
    let (text, read) = if from == to {
        let valid = verify::verify_text(from, bytes);
        if valid < bytes.len() && !no_error {
            return Err(invalid_bytes(from, &bytes[valid..]));
        }
        (bytes[..valid].to_vec(), valid)
    } else {
        let (mut text, read) = run_conversion(s, bytes, from, to, no_error)?;
        text.truncate(text.iter().position(|b| *b == 0).unwrap_or(text.len()));
        (text, read)
    };
    let read = i32::try_from(read).map_err(|_| SqlError::internal("a text is too long"))?;
    let columns = [("validlen", pg_type::INT4OID), ("result", pg_type::BYTEAOID)]
        .map(|(name, of)| Attribute::new(name, of, -1, Oid::INVALID));
    let desc = record::bless(s, &TupleDesc::new(columns.to_vec()));
    record::form(s, &desc, Row(vec![Some(read.into()), Some(text.into())])).map(Some)
}

/// How long the character at a place of a text is, as each of the functions that say it does.
fn length(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let how = call.arg_str(0)?;
    let (whole, from) = (call.arg_bytes(2)?, call.arg_i32(3)?);
    let bytes = usize::try_from(from).ok().and_then(|from| whole.get(from..));
    let bytes = bytes.ok_or_else(|| SqlError::internal("the place is out of the text"))?;
    let (encoding, end) = match how {
        "pg_mblen_unbounded" => (UTF8, None),
        "pg_mblen_cstr" => {
            // The end of the text is a character too.
            let zero = bytes.iter().skip(1).position(|b| *b == 0).map(|at| at + 1);
            (UTF8, Some(zero.unwrap_or(bytes.len())))
        }
        "pg_mblen_with_len" | "pg_mblen_range" => (UTF8, Some(bytes.len())),
        "pg_encoding_mblen" => (named(call, 1, "source")?, None),
        _ => return Err(SqlError::internal("unknown function")),
    };
    let length = verify::char_length(encoding, bytes).ok_or_else(|| {
        SqlError::internal("the text ends before its character says how long it is")
    })?;
    match end {
        Some(end) if length > end => Err(invalid_bytes(encoding, &bytes[..end])),
        _ => Ok(Some((length as i32).into())),
    }
}

fn is_of_server(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let encoding = names::by_name(call.arg_str(0)?);
    Ok(Some(encoding.is_some_and(|e| e <= names::LAST_OF_SERVER).into()))
}
