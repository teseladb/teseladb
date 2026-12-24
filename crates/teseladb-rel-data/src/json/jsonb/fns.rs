//! The functions of `jsonb` that read it, write it, make it from other values and compare it.

use std::cmp::Ordering;

use teseladb_rel_core::{
    Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, functions as f, states,
};

use super::build::Builder;
use super::compare::{compare, contains, equal_items, hash_item, hash_item_extended};
use super::container::{ARRAY, Container, Item, OBJECT, Token, Walk};
use super::convert::{datum, typed};
use super::text::{from_text, to_text, type_name};
use crate::array::elements;
use crate::json::category::Categorized;
use crate::json::text::{
    Args, Pairs, arg_type, null_key, odd_arguments, pairs_of_one, pairs_of_two, variadic_args,
    worker_args,
};
use crate::support::wire::Message;
use crate::support::{Read, finish};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("jsonb_in", |s, call| {
            let value = call.arg_bytes(0).map_err(Into::into).and_then(|text| read(s, text, false));
            finish(call, value.map(Some))
        }),
        ("jsonb_recv", |s, call| {
            let mut m = Message::new(call.arg_bytes(0)?);
            let version = m.u8()?;
            if version != 1 {
                let message = format!("unsupported jsonb version number {version}");
                return Err(SqlError::internal(message));
            }
            Ok(Some(read(s, m.rest, false)?))
        }),
        ("jsonb_out", |_, call| Ok(Some(to_text(Container::new(call.arg(0)?)?)?.into()))),
        ("jsonb_send", |_, call| {
            let mut out = vec![1];
            out.extend(to_text(Container::new(call.arg(0)?)?)?);
            Ok(Some(out.into()))
        }),
        ("jsonb_typeof", |_, call| {
            Ok(Some(type_name(&Container::new(call.arg(0)?)?.as_item()).into()))
        }),
        ("to_jsonb", |s, call| {
            let how = Categorized::of_argument(s, arg_type(call, 0), true)?;
            one(|out| datum(s, call.arg_opt(0), &how, false, out))
        }),
        ("jsonb_build_object", |s, call| {
            let Some(args) = variadic_args(s, call)? else { return Ok(None) };
            build_object(s, &args, false, false)
        }),
        ("jsonb_build_object_noargs", |s, _| build_object(s, &vec![], false, false)),
        ("jsonb_build_array", |s, call| {
            let Some(args) = variadic_args(s, call)? else { return Ok(None) };
            build_array(s, &args, false)
        }),
        ("jsonb_build_array_noargs", |s, _| build_array(s, &vec![], false)),
        ("jsonb_object", |s, call| of_pairs(&pairs_of_one(s, call.arg(0)?)?)),
        ("jsonb_object_two_arg", |s, call| of_pairs(&pairs_of_two(s, call.arg(0)?, call.arg(1)?)?)),
        ("jsonb_bool", |_, call| match scalar(call, "boolean")? {
            Found::Item(Item::Bool(v)) => Ok(Some(v.into())),
            other => other.fail(call, "boolean"),
        }),
        ("jsonb_numeric", |s, call| cast(s, call, "numeric", None)),
        ("jsonb_int2", |s, call| cast(s, call, "smallint", Some(f::F_INT2_NUMERIC))),
        ("jsonb_int4", |s, call| cast(s, call, "integer", Some(f::F_INT4_NUMERIC))),
        ("jsonb_int8", |s, call| cast(s, call, "bigint", Some(f::F_INT8_NUMERIC))),
        ("jsonb_float4", |s, call| cast(s, call, "real", Some(f::F_FLOAT4_NUMERIC))),
        ("jsonb_float8", |s, call| cast(s, call, "double precision", Some(f::F_FLOAT8_NUMERIC))),
        ("jsonb_exists", |_, call| {
            Ok(Some(exists(Container::new(call.arg(0)?)?, call.arg_bytes(1)?)?.into()))
        }),
        ("jsonb_exists_any", |s, call| exists_of(s, call, true)),
        ("jsonb_exists_all", |s, call| exists_of(s, call, false)),
        ("jsonb_contains", |s, call| {
            let (a, b) = (Container::new(call.arg(0)?)?, Container::new(call.arg(1)?)?);
            Ok(Some(contains(s, a, b)?.into()))
        }),
        ("jsonb_contained", |s, call| {
            let (a, b) = (Container::new(call.arg(0)?)?, Container::new(call.arg(1)?)?);
            Ok(Some(contains(s, b, a)?.into()))
        }),
        ("jsonb_ne", |s, call| Ok(Some(order(s, call)?.is_ne().into()))),
        ("jsonb_eq", |s, call| Ok(Some(order(s, call)?.is_eq().into()))),
        ("jsonb_lt", |s, call| Ok(Some(order(s, call)?.is_lt().into()))),
        ("jsonb_gt", |s, call| Ok(Some(order(s, call)?.is_gt().into()))),
        ("jsonb_le", |s, call| Ok(Some(order(s, call)?.is_le().into()))),
        ("jsonb_ge", |s, call| Ok(Some(order(s, call)?.is_ge().into()))),
        ("jsonb_cmp", |s, call| Ok(Some((order(s, call)? as i32).into()))),
        ("jsonb_hash", jsonb_hash),
        ("jsonb_hash_extended", jsonb_hash_extended),
        // What the evaluator of expressions asks for by name.
        ("jsonb_build_object_worker", |s, call| {
            let (absent, unique, args) = worker_args(call)?;
            build_object(s, &args, absent, unique)
        }),
        ("jsonb_build_array_worker", |s, call| {
            let (absent, _, args) = worker_args(call)?;
            build_array(s, &args, absent)
        }),
        ("datum_to_jsonb", |s, call| {
            let (_, _, args) = worker_args(call)?;
            let Some((type_oid, value @ Some(_))) = args.first() else { return Ok(None) };
            one(|out| typed(s, value.as_ref(), *type_oid, false, out))
        }),
        ("jsonb_from_text", |s, call| {
            let (_, unique, args) = worker_args(call)?;
            let Some((_, Some(value))) = args.first() else { return Ok(None) };
            Ok(Some(read(s, value.as_bytes()?, unique)?))
        }),
    ]);
}

fn read(s: &mut Session, text: &[u8], unique: bool) -> Read<Datum> {
    Ok(from_text(s, text, unique)?.to_datum()?)
}

fn one(add: impl FnOnce(&mut Builder<'static>) -> SqlResult<()>) -> SqlResult<Option<Datum>> {
    let mut out = Builder::default();
    add(&mut out)?;
    out.finish().map(Some)
}

fn build_object(
    s: &mut Session,
    args: &Args,
    absent: bool,
    unique: bool,
) -> SqlResult<Option<Datum>> {
    if !args.len().is_multiple_of(2) {
        return Err(odd_arguments("jsonb_build_object()"));
    }
    one(|out| {
        out.begin_object_with(unique, absent);
        for (i, pair) in args.as_chunks().0.iter().enumerate() {
            let [(key_type, key), (value_type, value)] = pair;
            let Some(key) = key else {
                return Err(SqlError::new(
                    states::INVALID_PARAMETER_VALUE,
                    format!("argument {}: key must not be null", i * 2 + 1),
                ));
            };
            // A null that is left out still counts for the keys that have to be different.
            if absent && value.is_none() && !unique {
                continue;
            }
            typed(s, Some(key), *key_type, true, out)?;
            typed(s, value.as_ref(), *value_type, false, out)?;
        }
        out.end()
    })
}

fn build_array(s: &mut Session, args: &Args, absent: bool) -> SqlResult<Option<Datum>> {
    one(|out| {
        out.begin_array();
        for (type_oid, value) in args {
            if !(absent && value.is_none()) {
                typed(s, value.as_ref(), *type_oid, false, out)?;
            }
        }
        out.end()
    })
}

fn of_pairs(pairs: &Pairs) -> SqlResult<Option<Datum>> {
    let mut out = Builder::default();
    out.begin_object();
    for (key, value) in pairs {
        let Some(key) = key else { return Err(null_key()) };
        out.key(key.as_bytes()?)?;
        match value {
            Some(value) => out.string(value.as_bytes()?)?,
            None => out.add(super::Tree::Null)?,
        }
    }
    out.end()?;
    out.finish().map(Some)
}

/// What a cast finds in a document.
enum Found<'a> {
    Item(Item<'a>),
    Array,
    Object,
}

impl Found<'_> {
    /// A null, or the error of a kind that does not go to the type.
    fn fail(&self, call: &mut FnCall<'_>, type_name: &str) -> SqlResult<Option<Datum>> {
        let kind = match self {
            Found::Item(Item::Null) => return Ok(None),
            Found::Item(Item::String(_)) => "string",
            Found::Item(Item::Numeric(_)) => "numeric",
            Found::Item(Item::Bool(_)) => "boolean",
            Found::Array => "array",
            Found::Object => "object",
            Found::Item(Item::Container(_)) => "array or object",
        };
        call.soft_fail(SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            format!("cannot cast jsonb {kind} to type {type_name}"),
        ))
    }
}

fn scalar<'a>(call: &FnCall<'a>, _: &str) -> SqlResult<Found<'a>> {
    let args: &'a [Option<Datum>] = call.args;
    let Some(value) = args.first().and_then(Option::as_ref) else {
        return Ok(Found::Item(Item::Null));
    };
    let root = Container::new(value)?;
    Ok(match root.scalar() {
        Some(item) => Found::Item(item),
        None if root.is_array() => Found::Array,
        None => Found::Object,
    })
}

fn cast(
    s: &mut Session,
    call: &mut FnCall<'_>,
    type_name: &str,
    function: Option<Oid>,
) -> SqlResult<Option<Datum>> {
    match (scalar(call, type_name)?, function) {
        (Found::Item(Item::Numeric(bytes)), None) => Ok(Some(Datum::bytes(bytes))),
        (Found::Item(Item::Numeric(bytes)), Some(function)) => {
            s.call(function, Oid::INVALID, &[Some(Datum::bytes(bytes))])
        }
        (other, _) => other.fail(call, type_name),
    }
}

/// Whether a string is a key of an object or an element of an array.
fn exists(root: Container<'_>, key: &[u8]) -> SqlResult<bool> {
    if root.is_object() {
        return Ok(root.find(key).is_some());
    }
    for item in root.elements() {
        if equal_items(&item, &Item::String(key))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn exists_of(s: &mut Session, call: &FnCall<'_>, any: bool) -> SqlResult<Option<Datum>> {
    let root = Container::new(call.arg(0)?)?;
    for key in elements(s, call.arg(1)?)?.iter().flatten() {
        if exists(root, key.as_bytes()?)? == any {
            return Ok(Some(any.into()));
        }
    }
    Ok(Some((!any).into()))
}

fn order(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Ordering> {
    compare(s, Container::new(call.arg(0)?)?, Container::new(call.arg(1)?)?)
}

fn jsonb_hash(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let root = Container::new(call.arg(0)?)?;
    let mut hash = 0u32;
    if root.is_empty() {
        return Ok(Some(0i32.into()));
    }
    let mut walk = Walk::new(root);
    while let Some(token) = walk.next(false) {
        hash = match token {
            Token::ArrayStart(..) => hash ^ ARRAY,
            Token::ObjectStart(_) => hash ^ OBJECT,
            Token::Key(key) => hash_item(&Item::String(key), hash)?,
            Token::Item(item) => hash_item(&item, hash)?,
            Token::ArrayEnd | Token::ObjectEnd => hash,
        };
    }
    Ok(Some((hash as i32).into()))
}

fn jsonb_hash_extended(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let root = Container::new(call.arg(0)?)?;
    let seed = call.arg_i64(1)? as u64;
    let mut hash = 0u64;
    if root.is_empty() {
        return Ok(Some((seed as i64).into()));
    }
    let twice = |mark: u32| u64::from(mark) << 32 | u64::from(mark);
    let mut walk = Walk::new(root);
    while let Some(token) = walk.next(false) {
        hash = match token {
            Token::ArrayStart(..) => hash ^ twice(ARRAY),
            Token::ObjectStart(_) => hash ^ twice(OBJECT),
            Token::Key(key) => hash_item_extended(&Item::String(key), hash, seed)?,
            Token::Item(item) => hash_item_extended(&item, hash, seed)?,
            Token::ArrayEnd | Token::ObjectEnd => hash,
        };
    }
    Ok(Some((hash as i64).into()))
}
