//! The functions of `json` that read it, write it and make it from other values.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::category::{Categorized, Category};
use super::lexer::{Lexer, Token};
use super::parse::{Nothing, parse};
use super::unique::{Keys, validate};
use super::write::{array, composite, datum, escape, typed};
use crate::array::take_apart;
use crate::support::{Fail, Read, finish};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("json_in", |s, call| {
            let value = check(s, call.arg(0)?);
            finish(call, value.map(Some))
        }),
        ("json_out", |_, call| Ok(call.arg_opt(0).cloned())),
        ("json_recv", |s, call| Ok(Some(check(s, call.arg(0)?)?))),
        ("json_send", |_, call| Ok(call.arg_opt(0).cloned())),
        ("array_to_json", |s, call| with(|out| array(s, call.arg(0)?, false, out))),
        ("array_to_json_pretty", |s, call| {
            with(|out| array(s, call.arg(0)?, call.arg_bool(1)?, out))
        }),
        ("row_to_json", |s, call| with(|out| composite(s, call.arg(0)?, false, out))),
        ("row_to_json_pretty", |s, call| {
            with(|out| composite(s, call.arg(0)?, call.arg_bool(1)?, out))
        }),
        ("to_json", |s, call| {
            with(|out| {
                let how = Categorized::of_argument(s, arg_type(call, 0), false)?;
                datum(s, call.arg_opt(0), &how, false, out)
            })
        }),
        ("json_build_object", |s, call| {
            let Some(args) = variadic_args(s, call)? else { return Ok(None) };
            build_object(s, &args, false, false).map(Some)
        }),
        ("json_build_object_noargs", |_, _| Ok(Some("{}".into()))),
        ("json_build_array", |s, call| {
            let Some(args) = variadic_args(s, call)? else { return Ok(None) };
            build_array(s, &args, false).map(Some)
        }),
        ("json_build_array_noargs", |_, _| Ok(Some("[]".into()))),
        ("json_object", |s, call| {
            let pairs = pairs_of_one(s, call.arg(0)?)?;
            Ok(Some(write_pairs(&pairs)?.into()))
        }),
        ("json_object_two_arg", |s, call| {
            let pairs = pairs_of_two(s, call.arg(0)?, call.arg(1)?)?;
            Ok(Some(write_pairs(&pairs)?.into()))
        }),
        ("json_typeof", |_, call| {
            let mut lex = Lexer::new(call.arg_bytes(0)?, false);
            lex.advance().map_err(|wrong| lex.error(wrong))?;
            Ok(Some(
                match lex.token {
                    Token::ObjectStart => "object",
                    Token::ArrayStart => "array",
                    Token::String => "string",
                    Token::Number => "number",
                    Token::True | Token::False => "boolean",
                    Token::Null => "null",
                    token => {
                        return Err(SqlError::internal(format!(
                            "unexpected json token: {token:?}"
                        )));
                    }
                }
                .into(),
            ))
        }),
        // What the evaluator of expressions asks for by name.
        ("json_build_object_worker", |s, call| {
            let (absent, unique, args) = worker_args(call)?;
            build_object(s, &args, absent, unique).map(Some)
        }),
        ("json_build_array_worker", |s, call| {
            let (absent, _, args) = worker_args(call)?;
            build_array(s, &args, absent).map(Some)
        }),
        ("datum_to_json", |s, call| {
            let (_, _, args) = worker_args(call)?;
            let Some((type_oid, value @ Some(_))) = args.first() else { return Ok(None) };
            with(|out| typed(s, value.as_ref(), *type_oid, false, out))
        }),
        ("json_parse_unique", |s, call| {
            let (_, unique, args) = worker_args(call)?;
            let Some((_, Some(value))) = args.first() else { return Ok(None) };
            validate(s, value.as_bytes()?, unique)?;
            Ok(Some(value.clone()))
        }),
        ("json_is_predicate", is_json),
    ]);
}

/// Checks a text and gives it back.
fn check(s: &mut Session, value: &Datum) -> Read<Datum> {
    parse(s, &mut Lexer::new(value.as_bytes()?, false), &mut Nothing)?;
    Ok(value.clone())
}

fn with(write: impl FnOnce(&mut Vec<u8>) -> SqlResult<()>) -> SqlResult<Option<Datum>> {
    let mut out = Vec::new();
    write(&mut out)?;
    Ok(Some(out.into()))
}

/// The type of an argument of the call, 0 if it is not known.
pub(super) fn arg_type(call: &FnCall<'_>, n: usize) -> Oid {
    call.info.arg_types.get(n).copied().unwrap_or(Oid::INVALID)
}

/// Values with their types.
pub(super) type Args = Vec<(Oid, Option<Datum>)>;

/// The arguments of a function that takes any number of them: those written, or the elements of the array written as
/// `VARIADIC`; nothing if that array is null.
pub(super) fn variadic_args(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Option<Args>> {
    if !call.info.variadic {
        let typed = call.args.iter().enumerate();
        return Ok(Some(typed.map(|(n, v)| (arg_type(call, n), v.clone())).collect()));
    }
    let Some(array) = call.arg_opt(0) else { return Ok(None) };
    let (array, _) = take_apart(s, array)?;
    Ok(Some(array.values.into_iter().map(|v| (array.element, v)).collect()))
}

/// The arguments of the functions the evaluator asks for by name: whether the nulls are left out, whether the keys have
/// to be different, and the values.
pub(super) fn worker_args(call: &FnCall<'_>) -> SqlResult<(bool, bool, Args)> {
    let rest = call.args.iter().enumerate().skip(2);
    let args = rest.map(|(n, v)| (arg_type(call, n), v.clone())).collect();
    Ok((call.arg_i32(0)? != 0, call.arg_i32(1)? != 0, args))
}

/// The error of an odd number of arguments.
pub(super) fn odd_arguments(function: &str) -> SqlError {
    SqlError::new(
        states::INVALID_PARAMETER_VALUE,
        "argument list must have even number of elements",
    )
    .hint(format!("The arguments of {function} must consist of alternating keys and values."))
}

/// The error of a null key.
pub(super) fn null_key() -> SqlError {
    SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "null value not allowed for object key")
}

fn build_object(s: &mut Session, args: &Args, absent: bool, unique: bool) -> SqlResult<Datum> {
    if !args.len().is_multiple_of(2) {
        return Err(odd_arguments("json_build_object()"));
    }
    let mut out = vec![b'{'];
    let mut keys = Keys::default();
    for pair in args.as_chunks().0 {
        let [(key_type, key), (value_type, value)] = pair;
        let skip = absent && value.is_none();
        if skip && !unique {
            continue;
        }
        if !skip && out.len() > 1 {
            out.extend_from_slice(b", ");
        }
        let Some(key) = key else { return Err(null_key()) };
        let start = out.len();
        typed(s, Some(key), *key_type, true, &mut out)?;
        if unique {
            keys.add(&out[start..])?;
        }
        if skip {
            out.truncate(start);
            continue;
        }
        out.extend_from_slice(b" : ");
        typed(s, value.as_ref(), *value_type, false, &mut out)?;
    }
    out.push(b'}');
    Ok(out.into())
}

fn build_array(s: &mut Session, args: &Args, absent: bool) -> SqlResult<Datum> {
    let mut out = vec![b'['];
    for (type_oid, value) in args {
        if absent && value.is_none() {
            continue;
        }
        if out.len() > 1 {
            out.extend_from_slice(b", ");
        }
        typed(s, value.as_ref(), *type_oid, false, &mut out)?;
    }
    out.push(b']');
    Ok(out.into())
}

/// Keys and values.
pub(super) type Pairs = Vec<(Option<Datum>, Option<Datum>)>;

fn subscript_error(message: &str) -> SqlError {
    SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message)
}

/// The keys and the values of an array where they alternate or go in two columns.
pub(super) fn pairs_of_one(s: &mut Session, value: &Datum) -> SqlResult<Pairs> {
    let (array, _) = take_apart(s, value)?;
    match array.lengths[..] {
        [] => {}
        [n] if n % 2 != 0 => {
            return Err(subscript_error("array must have even number of elements"));
        }
        [_] | [_, 2] => {}
        [_, _] => return Err(subscript_error("array must have two columns")),
        _ => return Err(subscript_error("wrong number of array subscripts")),
    }
    Ok(array.values.as_chunks().0.iter().map(|[k, v]| (k.clone(), v.clone())).collect())
}

/// The keys of an array and the values of another.
pub(super) fn pairs_of_two(s: &mut Session, keys: &Datum, values: &Datum) -> SqlResult<Pairs> {
    let (keys, values): (Array, Array) = (take_apart(s, keys)?.0, take_apart(s, values)?.0);
    if keys.lengths.len() > 1 || keys.lengths.len() != values.lengths.len() {
        return Err(subscript_error("wrong number of array subscripts"));
    }
    if keys.values.len() != values.values.len() {
        return Err(subscript_error("mismatched array dimensions"));
    }
    Ok(keys.values.into_iter().zip(values.values).collect())
}

fn write_pairs(pairs: &Pairs) -> SqlResult<Vec<u8>> {
    let mut out = vec![b'{'];
    for (key, value) in pairs {
        let Some(key) = key else { return Err(null_key()) };
        if out.len() > 1 {
            out.extend_from_slice(b", ");
        }
        escape(key.as_bytes()?, &mut out);
        out.extend_from_slice(b" : ");
        match value {
            Some(value) => escape(value.as_bytes()?, &mut out),
            None => out.extend_from_slice(b"null"),
        }
    }
    out.push(b'}');
    Ok(out)
}

/// The kinds `IS JSON` asks for, as `JsonValueType` numbers them.
const JS_TYPE_ANY: i32 = 0;
const JS_TYPE_OBJECT: i32 = 1;
const JS_TYPE_ARRAY: i32 = 2;
const JS_TYPE_SCALAR: i32 = 3;

/// `IS JSON`: the value, the kind, whether the keys have to be different, and the type of the value without domains.
fn is_json(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(value) = call.arg_opt(0) else { return Ok(None) };
    let (kind, unique, base) = (call.arg_i32(1)?, call.arg_i32(2)? != 0, call.arg_i32(3)?);
    let how = Categorized::new(s, Oid(base as u32), true)?;
    if how.category == Category::Jsonb {
        let root = super::jsonb::Container::new(value)?;
        return Ok(Some(
            match kind {
                JS_TYPE_OBJECT => root.is_object(),
                JS_TYPE_ARRAY => root.is_array() && !root.is_scalar(),
                JS_TYPE_SCALAR => root.is_scalar(),
                _ => true,
            }
            .into(),
        ));
    }
    let text = value.as_bytes()?;
    if kind != JS_TYPE_ANY {
        let mut lex = Lexer::new(text, false);
        let first = lex.advance().map_or(Token::Invalid, |()| lex.token);
        let fits = match first {
            Token::ObjectStart => kind == JS_TYPE_OBJECT,
            Token::ArrayStart => kind == JS_TYPE_ARRAY,
            Token::String | Token::Number | Token::True | Token::False | Token::Null => {
                kind == JS_TYPE_SCALAR
            }
            _ => false,
        };
        if !fits {
            return Ok(Some(false.into()));
        }
    }
    // A value of type `json` was checked when it was read, but not its keys.
    if how.category == Category::Json && !unique {
        return Ok(Some(true.into()));
    }
    match validate(s, text, unique) {
        Ok(()) => Ok(Some(true.into())),
        Err(Fail::Soft(_)) => Ok(Some(false.into())),
        Err(Fail::Hard(e)) => Err(e),
    }
}
