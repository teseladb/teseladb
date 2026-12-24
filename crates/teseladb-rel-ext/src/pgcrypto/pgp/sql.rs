//! The functions. Translated from contrib/pgcrypto/pgp-pgsql.c of the reference (see NOTICE).

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_data::composite::row::anonymous;
use teseladb_rel_data::support::next_of;
use teseladb_rel_types::encoding::verify_utf8;

use super::super::error::{Px, PxResult};
use super::key::Key;
use super::{Context, armor, decrypt, encrypt, info, options};

/// What a function takes besides the message.
#[derive(Clone, Copy)]
struct Shape {
    text: bool,
    /// Whether the key is of a pair, and not a password.
    public: bool,
}

fn start(s: &Session, text: bool, given: Option<&str>) -> SqlResult<(Context, options::Watch)> {
    let mut ctx = Context::new(s.env());
    let watch = options::read(&mut ctx, given.unwrap_or("")).map_err(Px::thrown)?;
    ctx.text = text;
    ctx.notes = watch.debug.then(Vec::new);
    Ok((ctx, watch))
}

/// Says what was noted, before the error if there is one.
fn finish<T>(s: &Session, ctx: &mut Context, result: PxResult<T>) -> SqlResult<T> {
    for note in ctx.notes.take().into_iter().flatten() {
        s.notice(SqlError::notice(format!("dbg: {note}")));
    }
    result.map_err(Px::thrown)
}

fn set_password(ctx: &mut Context, password: &[u8]) -> PxResult<()> {
    if password.is_empty() {
        return Err(Px::Argument);
    }
    ctx.password = password.to_vec();
    Ok(())
}

fn encrypt_by(s: &mut Session, c: &FnCall<'_>, shape: Shape) -> SqlResult<Option<Datum>> {
    let given = if c.args.len() > 2 { Some(c.arg_str(2)?) } else { None };
    let (mut ctx, _) = start(s, shape.text, given)?;
    let (data, key) = (c.arg_bytes(0)?, c.arg_bytes(1)?);
    let made = if shape.public {
        Key::find(&mut ctx, key, false, None).map(|key| ctx.key = Some(key))
    } else {
        set_password(&mut ctx, key)
    };
    let made = made.and_then(|()| encrypt::encrypt(&mut ctx, data));
    finish(s, &mut ctx, made).map(|made| Some(Datum::bytes(&made)))
}

fn decrypt_by(s: &mut Session, c: &FnCall<'_>, shape: Shape) -> SqlResult<Option<Datum>> {
    let options = if shape.public { 3 } else { 2 };
    let given = if c.args.len() > options { Some(c.arg_str(options)?) } else { None };
    let (mut ctx, watch) = start(s, shape.text, given)?;
    let (data, key) = (c.arg_bytes(0)?, c.arg_bytes(1)?);
    let ready = if shape.public {
        let password = if c.args.len() > 2 { Some(c.arg_bytes(2)?) } else { None };
        Key::find(&mut ctx, key, true, password).map(|key| ctx.key = Some(key))
    } else {
        set_password(&mut ctx, key)
    };
    let mut unexpected = Vec::new();
    let made = ready.and_then(|()| {
        let made = decrypt::decrypt(&mut ctx, data);
        unexpected = watch.unexpected(&ctx);
        made
    });
    let made = finish(s, &mut ctx, Ok(made))?;
    unexpected.into_iter().for_each(|text| s.notice(SqlError::notice(text)));
    let made = made.map_err(Px::thrown)?;
    if shape.text {
        verify_utf8(&made)?;
    }
    Ok(Some(Datum::bytes(&made)))
}

type Rows = std::vec::IntoIter<SqlResult<Option<Datum>>>;
type Function = fn(&mut Session, &mut FnCall<'_>) -> SqlResult<Option<Datum>>;

const BYTES: Shape = Shape { text: false, public: false };
const TEXT: Shape = Shape { text: true, public: false };
const PUBLIC_BYTES: Shape = Shape { text: false, public: true };
const PUBLIC_TEXT: Shape = Shape { text: true, public: true };

pub(in super::super) const SYM_ENCRYPT_BYTEA: Function = |s, c| encrypt_by(s, c, BYTES);
pub(in super::super) const SYM_ENCRYPT_TEXT: Function = |s, c| encrypt_by(s, c, TEXT);
pub(in super::super) const SYM_DECRYPT_BYTEA: Function = |s, c| decrypt_by(s, c, BYTES);
pub(in super::super) const SYM_DECRYPT_TEXT: Function = |s, c| decrypt_by(s, c, TEXT);
pub(in super::super) const PUB_ENCRYPT_BYTEA: Function = |s, c| encrypt_by(s, c, PUBLIC_BYTES);
pub(in super::super) const PUB_ENCRYPT_TEXT: Function = |s, c| encrypt_by(s, c, PUBLIC_TEXT);
pub(in super::super) const PUB_DECRYPT_BYTEA: Function = |s, c| decrypt_by(s, c, PUBLIC_BYTES);
pub(in super::super) const PUB_DECRYPT_TEXT: Function = |s, c| decrypt_by(s, c, PUBLIC_TEXT);

/// A part of a header, which has to be plain.
fn header_part(value: Option<&Datum>, part: &str) -> SqlResult<String> {
    let value = value.ok_or_else(|| {
        let message = format!("null value not allowed for header {part}");
        SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message)
    })?;
    let text = value.as_str()?;
    let wrong = if !text.is_ascii() {
        "non-ASCII characters"
    } else if part == "key" && text.contains(": ") {
        "\": \""
    } else if text.contains('\n') {
        "newlines"
    } else {
        return Ok(text.to_owned());
    };
    let message = format!("header {part} must not contain {wrong}");
    Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message))
}

fn read_headers(keys: &Datum, values: &Datum) -> SqlResult<Vec<(String, String)>> {
    let wrong = |message| Err(SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message));
    let layout = ElementLayout::builtin(TEXTOID)
        .ok_or_else(|| SqlError::internal("the layout of text is missing"))?;
    let (keys, values) = (Array::from_datum(keys, layout)?, Array::from_datum(values, layout)?);
    if keys.lengths.len() > 1 || keys.lengths.len() != values.lengths.len() {
        return wrong("wrong number of array subscripts");
    }
    if keys.values.len() != values.values.len() {
        return wrong("mismatched array dimensions");
    }
    let pairs = keys.values.iter().zip(&values.values);
    pairs
        .map(|(key, value)| {
            Ok((header_part(key.as_ref(), "key")?, header_part(value.as_ref(), "value")?))
        })
        .collect()
}

pub(in super::super) fn armor(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let headers = if c.args.len() == 3 { read_headers(c.arg(1)?, c.arg(2)?)? } else { Vec::new() };
    Ok(Some(Datum::bytes(armor::armor(c.arg_bytes(0)?, &headers))))
}

pub(in super::super) fn dearmor(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let data = armor::dearmor(c.arg_bytes(0)?).map_err(Px::thrown)?;
    Ok(Some(Datum::bytes(&data)))
}

fn header_rows(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Rows> {
    let headers = armor::headers(c.arg_bytes(0)?).map_err(Px::thrown)?;
    let column = |name| Attribute::new(name, TEXTOID, -1, DEFAULT_COLLATION_OID);
    let desc = TupleDesc::new(vec![column("key"), column("value")]);
    let rows: Vec<_> = headers
        .iter()
        .map(|(key, value)| {
            let row = Row(vec![Some(Datum::bytes(key)), Some(Datum::bytes(value))]);
            anonymous(s, &desc, row).map(Some)
        })
        .collect();
    Ok(rows.into_iter())
}

pub(in super::super) fn armor_headers(
    s: &mut Session,
    c: &mut FnCall<'_>,
) -> SqlResult<Option<Datum>> {
    next_of(c, |c| header_rows(s, c))
}

pub(in super::super) fn key_id(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let id = info::key_id(s.env(), c.arg_bytes(0)?).map_err(Px::thrown)?;
    Ok(Some(Datum::bytes(id.as_bytes())))
}
