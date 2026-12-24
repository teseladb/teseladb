//! Translated from utils/mb/mbutils.c and common/wchar.c of the reference (see NOTICE): the text of a client in its encoding
//! and the one of the database, which is always UTF-8 (029 FR-009, DP-010).

pub mod convert;
mod east_asia;
pub mod names;
pub mod verify;

use std::borrow::Cow;

use convert::Converted;
use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::ids::{CacheId, pg_conversion, pg_namespace};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use crate::support::{MAX_ALLOC, Ret, bad_parameter, f, get, ok};

/// The character that some bytes start with, as an error says it.
fn shown(encoding: i32, bytes: &[u8]) -> String {
    const MOST: usize = 8;
    let length = verify::char_length(encoding, bytes).unwrap_or(MOST).min(MOST);
    let shown: Vec<String> = bytes.iter().take(length).map(|b| format!("0x{b:02x}")).collect();
    shown.join(" ")
}

/// The error of bytes that are not text in an encoding.
#[cold]
pub fn invalid_bytes(encoding: i32, bytes: &[u8]) -> SqlError {
    let (name, shown) = (names::name(encoding).unwrap_or_default(), shown(encoding, bytes));
    let message = format!("invalid byte sequence for encoding \"{name}\": {shown}");
    SqlError::new(states::CHARACTER_NOT_IN_REPERTOIRE, message)
}

/// The error of a character that another encoding does not have.
#[cold]
pub fn untranslatable(from: i32, to: i32, bytes: &[u8]) -> SqlError {
    let [source, target] = [from, to].map(|e| names::name(e).unwrap_or_default());
    let shown = shown(from, bytes);
    let message = format!(
        "character with byte sequence {shown} in encoding \"{source}\" has no equivalent in encoding \"{target}\""
    );
    SqlError::new(states::UNTRANSLATABLE_CHARACTER, message)
}

/// Checks that bytes are text in an encoding.
pub fn verify_text(encoding: i32, bytes: &[u8]) -> SqlResult<()> {
    match verify::verify_text(encoding, bytes) {
        valid if valid == bytes.len() => Ok(()),
        valid => Err(invalid_bytes(encoding, &bytes[valid..])),
    }
}

/// Checks that bytes are text in UTF-8 without a zero.
pub fn verify_utf8(bytes: &[u8]) -> SqlResult<&str> {
    let bad = |at: usize| invalid_bytes(names::UTF8, &bytes[at..]);
    let text = std::str::from_utf8(bytes);
    let end = text.map_or_else(|e| e.valid_up_to(), str::len);
    if let Some(zero) = bytes[..end].iter().position(|b| *b == 0) {
        return Err(bad(zero));
    }
    text.map_err(|e| bad(e.valid_up_to()))
}

/// The encoding of the client of a session.
pub fn of_client(s: &Session) -> i32 {
    s.guc.get("client_encoding").and_then(names::by_name).unwrap_or(names::UTF8)
}

/// Finds the function that goes from an encoding to another. Without this, the one of the initial catalogs; who makes the
/// session leaves here the one that looks in the path, where users can have others.
#[derive(Clone, Copy, Debug)]
pub struct FindConversion(pub fn(&mut Session, i32, i32) -> SqlResult<Oid>);

impl Default for FindConversion {
    fn default() -> FindConversion {
        FindConversion(|s, from, to| {
            let schema = Oid(pg_namespace::PG_CATALOG_NAMESPACE as u32);
            let keys = [schema.into(), from.into(), to.into()];
            for row in s.catalog().list(s, CacheId::Condefault, &keys)? {
                if row.bool(pg_conversion::CONDEFAULT)? {
                    return row.oid(pg_conversion::CONPROC);
                }
            }
            Ok(Oid::INVALID)
        })
    }
}

/// Runs the default conversion between two encodings: the text and how many bytes it is of, which are all but when
/// `no_error` stops it before a character that it cannot convert.
pub fn run_conversion(
    s: &mut Session,
    bytes: &[u8],
    from: i32,
    to: i32,
    no_error: bool,
) -> SqlResult<(Vec<u8>, usize)> {
    let find = s.slot::<FindConversion>().0;
    let function = find(s, from, to)?;
    if !function.is_valid() {
        let [from, to] = [from, to].map(|e| names::name(e).unwrap_or_default());
        return Err(SqlError::new(
            states::UNDEFINED_FUNCTION,
            format!(
                "default conversion function for encoding \"{from}\" to \"{to}\" does not exist"
            ),
        ));
    }
    let length = i32::try_from(bytes.len()).map_err(|_| too_long(bytes))?;
    let args = [
        Some(from.into()),
        Some(to.into()),
        Some(Datum::bytes(bytes)),
        Some(Datum::bytes([])),
        Some(length.into()),
        Some(no_error.into()),
    ];
    let info = s.function(function)?;
    let mut state = FnState::default();
    let read = s.invoke(&mut FnCall {
        args: &args,
        collation: Oid::INVALID,
        info: &info,
        state: &mut state,
    })?;
    let read = read.and_then(|r| r.as_i32().ok()).and_then(|r| usize::try_from(r).ok());
    let text = state.extra.and_then(|e| e.downcast::<Converted>().ok());
    let (Some(read), Some(text)) = (read, text) else {
        return Err(SqlError::internal("an encoding conversion gave no text"));
    };
    if text.0.len() >= MAX_ALLOC {
        return Err(too_long(bytes));
    }
    Ok((text.0, read))
}

#[cold]
fn too_long(bytes: &[u8]) -> SqlError {
    let length = bytes.len();
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "out of memory")
        .detail(format!("String of {length} bytes is too long for encoding conversion."))
}

/// Goes from an encoding to another with the default conversion. A text of `SQL_ASCII` only has to be valid in the other.
pub fn convert<'a>(
    s: &mut Session,
    bytes: &'a [u8],
    from: i32,
    to: i32,
) -> SqlResult<Cow<'a, [u8]>> {
    if bytes.is_empty() || from == to || to == names::SQL_ASCII {
        return Ok(Cow::Borrowed(bytes));
    }
    if from == names::SQL_ASCII {
        return verify_text(to, bytes).map(|()| Cow::Borrowed(bytes));
    }
    run_conversion(s, bytes, from, to, false).map(|(text, _)| Cow::Owned(text))
}

/// A text of a client in the encoding of the database.
pub fn client_to_server<'a>(s: &mut Session, bytes: &'a [u8]) -> SqlResult<Cow<'a, str>> {
    match of_client(s) {
        names::UTF8 | names::SQL_ASCII => verify_utf8(bytes).map(Cow::Borrowed),
        encoding => match convert(s, bytes, encoding, names::UTF8)? {
            Cow::Borrowed(bytes) => verify_utf8(bytes).map(Cow::Borrowed),
            Cow::Owned(text) => verify_utf8(&text).map(|t| Cow::Owned(t.to_owned())),
        },
    }
}

/// A text in the encoding of the client.
pub fn server_to_client(s: &mut Session, value: &Datum) -> SqlResult<Datum> {
    match of_client(s) {
        names::UTF8 | names::SQL_ASCII => Ok(value.clone()),
        encoding => match convert(s, value.as_bytes()?, names::UTF8, encoding)? {
            Cow::Borrowed(_) => Ok(value.clone()),
            Cow::Owned(text) => Ok(Datum::bytes(text)),
        },
    }
}

/// The encoding of a name.
fn named(name: &str, noun: &str) -> SqlResult<i32> {
    names::by_name(name)
        .ok_or_else(|| bad_parameter(format!("invalid {noun}encoding name \"{name}\"")))
}

/// `convert`, whose text has to be valid in its encoding.
fn convert_named(s: &mut Session, value: &Datum, from: &str, to: &str) -> Ret {
    let (from, to) = (named(from, "source ")?, named(to, "destination ")?);
    let bytes = value.as_bytes()?;
    verify_text(from, bytes)?;
    match convert(s, bytes, from, to)? {
        Cow::Borrowed(_) => ok(value.clone()),
        Cow::Owned(text) => ok(Datum::bytes(text)),
    }
}

/// How many characters a text has.
fn length_in(bytes: &[u8], encoding: i32) -> SqlResult<i32> {
    if verify::max_length(encoding) == 1 {
        verify_text(encoding, bytes)?;
        return Ok(bytes.len() as i32);
    }
    let (mut at, mut count) = (0, 0);
    while at < bytes.len() {
        let rest = &bytes[at..];
        let length = verify::verify_char(encoding, rest).filter(|_| rest[0] != 0);
        at += length.ok_or_else(|| invalid_bytes(encoding, rest))?;
        count += 1;
    }
    Ok(count)
}

/// Receives a text.
pub fn receive(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(&*client_to_server(s, get(c.args, 0)?)?)
}

/// Sends a text.
pub fn send(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(server_to_client(s, get(c.args, 0)?)?)
}

// What each character from 160, or from 128 in the last one, is most like in ASCII.
const FROM_LATIN1: &[u8; 96] = br##"  cL Y  "Ca  -R     'u .,      ?AAAAAAACEEEEIIII NOOOOOxOUUUUYTBaaaaaaaceeeeiiii nooooo/ouuuuyty"##;
const FROM_LATIN2: &[u8; 96] = br##" A L LS "SSTZ-ZZ a,l'ls ,sstz"zzRAAAALCCCEEEEIIDDNNOOOOxRUUUUYTBraaaalccceeeeiiddnnoooo/ruuuuyt."##;
const FROM_LATIN9: &[u8; 96] = br##"  cL YS sCa  -R     Zu .z   EeY?AAAAAAACEEEEIIII NOOOOOxOUUUUYTBaaaaaaaceeeeiiii nooooo/ouuuuyty"##;
const FROM_WIN1250: &[u8; 128] = br##"  ' "    %S<STZZ `'"".--  s>stzz   L A  "CS  -RZ  ,l'u .,as L"lzRAAAALCCCEEEEIIDDNNOOOOxRUUUUYTBraaaalccceeeeiiddnnoooo/ruuuuyt "##;

fn to_ascii(text: &[u8], encoding: i32) -> SqlResult<Vec<u8>> {
    let table: &[u8] = match encoding {
        names::LATIN1 => FROM_LATIN1,
        names::LATIN2 => FROM_LATIN2,
        names::LATIN9 => FROM_LATIN9,
        names::WIN1250 => FROM_WIN1250,
        _ => {
            let name = names::name(encoding).unwrap_or_default();
            return Err(SqlError::unsupported(format!(
                "encoding conversion from {name} to ASCII not supported"
            )));
        }
    };
    let first = 256 - table.len();
    let like = |b: &u8| match usize::from(*b) {
        0..128 => *b,
        b => b.checked_sub(first).map_or(b' ', |at| table[at]),
    };
    Ok(text.iter().map(like).collect())
}

#[cold]
fn unknown_name(message: String) -> SqlError {
    SqlError::new(states::UNDEFINED_OBJECT, message)
}

pub(crate) fn register(table: &mut FnTable) {
    convert::register(table);
    table.add(&[
        ("to_ascii_default", f!(|v: &[u8]| to_ascii(v, names::UTF8)?)),
        (
            "to_ascii_enc",
            f!(|v: &[u8], encoding: i32| {
                let known = names::name(encoding);
                known.ok_or_else(|| {
                    unknown_name(format!("{encoding} is not a valid encoding code"))
                })?;
                to_ascii(v, encoding)?
            }),
        ),
        (
            "to_ascii_encname",
            f!(|v: &[u8], name: &str| {
                let encoding = names::by_name(name);
                to_ascii(
                    v,
                    encoding.ok_or_else(|| {
                        unknown_name(format!("{name} is not a valid encoding name"))
                    })?,
                )?
            }),
        ),
        ("pg_convert", |s, c| convert_named(s, get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?)),
        ("pg_convert_to", |s, c| convert_named(s, get(c.args, 0)?, "UTF8", get(c.args, 1)?)),
        ("pg_convert_from", |s, c| convert_named(s, get(c.args, 0)?, get(c.args, 1)?, "UTF8")),
        ("length_in_encoding", f!(|v: &[u8], name: &str| length_in(v, named(name, "")?)?)),
        ("pg_encoding_max_length_sql", |_, c| {
            let encoding: i32 = get(c.args, 0)?;
            Ok(names::name(encoding).map(|_| verify::max_length(encoding).into()))
        }),
        ("getdatabaseencoding", |_, _| ok("UTF8")),
        ("pg_client_encoding", |s, _| ok(names::name(of_client(s)).unwrap_or_default())),
        ("PG_char_to_encoding", f!(|name: &str| names::by_name(name).unwrap_or(-1))),
        ("PG_encoding_to_char", f!(|encoding: i32| names::name(encoding).unwrap_or_default())),
    ]);
}
