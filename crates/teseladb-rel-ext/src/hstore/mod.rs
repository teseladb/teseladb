//! `hstore`: sets of keys with a text or a null for each one.

mod gin;
mod gist;
mod json;
mod record;
mod text;
mod value;

use std::cmp::Ordering;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::index_support::PLACEHOLDER;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::subscript::SubscriptCall;
use teseladb_rel_core::{
    Datum, Extension, FnCall, PgFn, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_data::composite::row::anonymous;
use teseladb_rel_data::support::next_of;
use teseladb_rel_types::hash::{hash_bytes, hash_bytes_extended};
use teseladb_rel_types::wire::Message;

use crate::signature;
use value::{Pair, Pairs, check_count, make, order, write};

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "hstore",
    control: include_str!("../../sql/hstore/hstore.control"),
    scripts: &[
        ("1.4", include_str!("../../sql/hstore/hstore--1.4.sql")),
        ("1.1--1.2", include_str!("../../sql/hstore/hstore--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../../sql/hstore/hstore--1.2--1.3.sql")),
        ("1.3--1.4", include_str!("../../sql/hstore/hstore--1.3--1.4.sql")),
        ("1.4--1.5", include_str!("../../sql/hstore/hstore--1.4--1.5.sql")),
        ("1.5--1.6", include_str!("../../sql/hstore/hstore--1.5--1.6.sql")),
        ("1.6--1.7", include_str!("../../sql/hstore/hstore--1.6--1.7.sql")),
        ("1.7--1.8", include_str!("../../sql/hstore/hstore--1.7--1.8.sql")),
    ],
    library: "hstore",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("hstore_in", |_, c| match text::parse(c.arg_str(0)?) {
        Ok(pairs) => make(pairs.iter().map(|(k, v)| (&k[..], v.as_deref())).collect()).map(Some),
        Err(error) => c.soft_fail(error),
    }),
    ("hstore_out", |_, c| Ok(Some(text::write(pairs(c, 0)?.iter()).into()))),
    ("hstore_recv", receive),
    ("hstore_send", send),
    // The first digit is of the old format, which no value has here.
    ("hstore_version_diag", |_, c| pairs(c, 0).map(|_| Some(2.into()))),
    ("hstore_from_text", from_text),
    ("hstore_from_arrays", from_arrays),
    ("hstore_from_array", from_array),
    ("hstore_from_record", record::from_record),
    ("hstore_populate_record", record::populate_record),
    ("hstore_to_json", |_, c| json::to_json(c, false)),
    ("hstore_to_json_loose", |_, c| json::to_json(c, true)),
    ("hstore_to_jsonb", |_, c| json::to_jsonb(c, false)),
    ("hstore_to_jsonb_loose", |_, c| json::to_jsonb(c, true)),
    ("hstore_fetchval", |_, c| Ok(get(c)?.flatten().map(Datum::bytes))),
    ("hstore_exists", |_, c| Ok(Some(get(c)?.is_some().into()))),
    ("hstore_defined", |_, c| Ok(Some(get(c)?.flatten().is_some().into()))),
    ("hstore_exists_any", |_, c| {
        let (pairs, keys) = (pairs(c, 0)?, keys(c.arg(1)?)?);
        Ok(Some(present(&keys)?.iter().any(|k| pairs.get(k).is_some()).into()))
    }),
    ("hstore_exists_all", |_, c| {
        let (pairs, keys) = (pairs(c, 0)?, keys(c.arg(1)?)?);
        Ok(Some(present(&keys)?.iter().all(|k| pairs.get(k).is_some()).into()))
    }),
    ("hstore_delete", |_, c| {
        let key = c.arg_bytes(1)?;
        write(pairs(c, 0)?.iter().filter(|(k, _)| *k != key)).map(Some)
    }),
    ("hstore_delete_array", |_, c| {
        let array = keys(c.arg(1)?)?;
        let keys = present(&array)?;
        let stays = |(key, _): &Pair<'_>| keys.binary_search_by(|k| order(k, key)).is_err();
        write(pairs(c, 0)?.iter().filter(stays)).map(Some)
    }),
    ("hstore_delete_hstore", |_, c| {
        let out = pairs(c, 1)?;
        write(pairs(c, 0)?.iter().filter(|(key, value)| out.get(key) != Some(*value))).map(Some)
    }),
    ("hstore_concat", |_, c| join(pairs(c, 0)?, pairs(c, 1)?.iter()).map(Some)),
    ("hstore_slice_to_array", |_, c| {
        let (pairs, mut array) = (pairs(c, 0)?, keys(c.arg(1)?)?);
        for value in &mut array.values {
            let key = value.as_ref().map(Datum::as_bytes).transpose()?;
            *value = key.and_then(|key| pairs.get(key).flatten()).map(Datum::bytes);
        }
        texts(&array)
    }),
    ("hstore_slice_to_hstore", |_, c| {
        let (pairs, array) = (pairs(c, 0)?, keys(c.arg(1)?)?);
        let keys = present(&array)?;
        write(keys.iter().filter_map(|key| Some((*key, pairs.get(key)?)))).map(Some)
    }),
    ("hstore_akeys", |_, c| {
        texts(&Array::vector(TEXTOID, pairs(c, 0)?.iter().map(|(k, _)| text_of(k)).collect()))
    }),
    ("hstore_avals", |_, c| {
        let values = pairs(c, 0)?.iter().map(|(_, v)| v.map(Datum::bytes)).collect();
        texts(&Array::vector(TEXTOID, values))
    }),
    ("hstore_to_array", |_, c| texts(&Array::vector(TEXTOID, flat(pairs(c, 0)?)))),
    ("hstore_to_matrix", |_, c| {
        let pairs = pairs(c, 0)?;
        let mut array = Array::vector(TEXTOID, flat(pairs));
        if pairs.len() > 0 {
            (array.lengths, array.lower) = (vec![pairs.len() as i32, 2], vec![1, 1]);
        }
        texts(&array)
    }),
    ("hstore_skeys", |_, c| {
        next_of(c, |c| {
            let keys: Vec<_> = pairs(c, 0)?.iter().map(|(k, _)| Ok(text_of(k))).collect();
            Ok(keys.into_iter())
        })
    }),
    ("hstore_svals", |_, c| {
        next_of(c, |c| {
            let values: Vec<_> =
                pairs(c, 0)?.iter().map(|(_, v)| Ok(v.map(Datum::bytes))).collect();
            Ok(values.into_iter())
        })
    }),
    ("hstore_each", |s, c| next_of(c, |c| each(s, c))),
    ("hstore_contains", |_, c| Ok(Some(pairs(c, 0)?.contains(pairs(c, 1)?).into()))),
    ("hstore_contained", |_, c| Ok(Some(pairs(c, 1)?.contains(pairs(c, 0)?).into()))),
    ("hstore_cmp", |_, c| Ok(Some((compare(c)? as i32).into()))),
    ("hstore_eq", |_, c| Ok(Some(compare(c)?.is_eq().into()))),
    ("hstore_ne", |_, c| Ok(Some(compare(c)?.is_ne().into()))),
    ("hstore_gt", |_, c| Ok(Some(compare(c)?.is_gt().into()))),
    ("hstore_ge", |_, c| Ok(Some(compare(c)?.is_ge().into()))),
    ("hstore_lt", |_, c| Ok(Some(compare(c)?.is_lt().into()))),
    ("hstore_le", |_, c| Ok(Some(compare(c)?.is_le().into()))),
    ("hstore_hash", |_, c| Ok(Some((hash_bytes(c.arg_bytes(0)?) as i32).into()))),
    ("hstore_hash_extended", |_, c| {
        let hash = hash_bytes_extended(c.arg_bytes(0)?, c.arg_i64(1)? as u64);
        Ok(Some((hash as i64).into()))
    }),
    ("hstore_subscript_handler", subscript),
    ("gin_extract_hstore", gin::extract_value),
    ("gin_extract_hstore_query", gin::extract_query),
    ("gin_consistent_hstore", gin::consistent),
    ("ghstore_in", |_, _| Err(SqlError::unsupported("cannot accept a value of type ghstore"))),
    ("ghstore_out", |_, _| Err(SqlError::unsupported("cannot display a value of type ghstore"))),
    ("ghstore_consistent", gist::consistent),
    ("ghstore_compress", gist::compress),
    ("ghstore_decompress", |_, _| Ok(Some(PLACEHOLDER))),
    ("ghstore_penalty", |_, c| gist::CLASS.penalty(c)),
    ("ghstore_picksplit", |_, c| gist::CLASS.pick_split(c)),
    ("ghstore_union", |_, c| gist::CLASS.union(c)),
    ("ghstore_same", |_, c| signature::same(c)),
    ("ghstore_options", |_, c| gist::CLASS.options(c)),
];

/// The operators that the classes for GIN and GiST have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strategy {
    /// `@>`
    Contains,
    /// `?`
    Exists,
    /// `?|`
    ExistsAny,
    /// `?&`
    ExistsAll,
}

impl Strategy {
    fn of(number: i16) -> Option<Strategy> {
        Some(match number {
            7 => Strategy::Contains,
            9 => Strategy::Exists,
            10 => Strategy::ExistsAny,
            11 => Strategy::ExistsAll,
            _ => return None,
        })
    }
}

fn text_of(text: &[u8]) -> Option<Datum> {
    Some(Datum::bytes(text))
}

fn pairs<'a>(c: &'a FnCall<'_>, n: usize) -> SqlResult<Pairs<'a>> {
    Pairs::new(c.arg(n)?)
}

fn compare(c: &FnCall<'_>) -> SqlResult<Ordering> {
    Ok(pairs(c, 0)?.compare(pairs(c, 1)?))
}

/// The value of the key that is the second argument.
fn get<'a>(c: &'a FnCall<'_>) -> SqlResult<Option<Option<&'a [u8]>>> {
    Ok(pairs(c, 0)?.get(c.arg_bytes(1)?))
}

fn text_layout() -> SqlResult<ElementLayout> {
    ElementLayout::builtin(TEXTOID)
        .ok_or_else(|| SqlError::internal("the layout of text is missing"))
}

fn texts(array: &Array) -> SqlResult<Option<Datum>> {
    array.to_datum(text_layout()?).map(Some)
}

/// An array of texts, such as one of keys.
fn keys(array: &Datum) -> SqlResult<Array> {
    let array = Array::from_datum(array, text_layout()?)?;
    check_count(array.values.len() as i64)?;
    Ok(array)
}

/// The keys of an array that are not null, in order and once each.
fn present(array: &Array) -> SqlResult<Vec<&[u8]>> {
    let mut keys =
        array.values.iter().flatten().map(Datum::as_bytes).collect::<SqlResult<Vec<_>>>()?;
    keys.sort_by(|a, b| order(a, b));
    keys.dedup();
    Ok(keys)
}

/// The pairs with others in the place of those with the same keys.
fn join<'a>(pairs: Pairs<'a>, others: impl Iterator<Item = Pair<'a>>) -> SqlResult<Datum> {
    make(others.chain(pairs.iter()).collect())
}

/// Each key and its value, one after another.
fn flat(pairs: Pairs<'_>) -> Vec<Option<Datum>> {
    pairs.iter().flat_map(|(key, value)| [text_of(key), value.map(Datum::bytes)]).collect()
}

fn null_key() -> SqlError {
    SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "null value not allowed for hstore key")
}

fn bad_array(message: &str) -> SqlError {
    SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message)
}

fn pair<'a>(key: Option<&'a Datum>, value: Option<&'a Datum>) -> SqlResult<Pair<'a>> {
    Ok((key.ok_or_else(null_key)?.as_bytes()?, value.map(Datum::as_bytes).transpose()?))
}

fn from_text(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(key) = c.arg_opt(0) else { return Ok(None) };
    make(vec![pair(Some(key), c.arg_opt(1))?]).map(Some)
}

fn from_arrays(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let read = |array: &Datum| {
        let array = keys(array)?;
        if array.lengths.len() > 1 {
            return Err(bad_array("wrong number of array subscripts"));
        }
        Ok(array)
    };
    let Some(keys) = c.arg_opt(0).map(read).transpose()? else { return Ok(None) };
    let values = c.arg_opt(1).map(read).transpose()?;
    let bounds = |a: &Array| (a.lengths.clone(), a.lower.clone());
    if values.as_ref().is_some_and(|values| bounds(values) != bounds(&keys)) {
        return Err(bad_array("arrays must have same bounds"));
    }
    let value = |i: usize| values.as_ref().and_then(|v| v.values.get(i)?.as_ref());
    let pairs = keys.values.iter().enumerate().map(|(i, key)| pair(key.as_ref(), value(i)));
    make(pairs.collect::<SqlResult<_>>()?).map(Some)
}

fn from_array(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let array = Array::from_datum(c.arg(0)?, text_layout()?)?;
    match array.lengths[..] {
        [] | [_, 2] => {}
        [length] if length % 2 == 0 => {}
        [_] => return Err(bad_array("array must have even number of elements")),
        [_, _] => return Err(bad_array("array must have two columns")),
        _ => return Err(bad_array("wrong number of array subscripts")),
    }
    let (rows, _) = array.values.as_chunks();
    let pairs = rows.iter().map(|[key, value]| pair(key.as_ref(), value.as_ref()));
    make(pairs.collect::<SqlResult<_>>()?).map(Some)
}

fn receive(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Message::whole(c.arg_bytes(0)?, read_pairs)
}

fn read_pairs(message: &mut Message<'_>) -> SqlResult<Option<Datum>> {
    let count = message.i32()?;
    check_count(count.into())?;
    let mut read = Vec::new();
    for _ in 0..count {
        let key = usize::try_from(message.i32()?).map_err(|_| null_key())?;
        let key = Datum::bytes(message.take(key)?);
        key.as_str()?;
        let value = match usize::try_from(message.i32()?) {
            Ok(length) => Some(Datum::bytes(message.take(length)?)),
            Err(_) => None,
        };
        value.as_ref().map(Datum::as_str).transpose()?;
        read.push((key, value));
    }
    let pairs = read.iter().map(|(key, value)| pair(Some(key), value.as_ref()));
    make(pairs.collect::<SqlResult<_>>()?).map(Some)
}

fn send(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let pairs = pairs(c, 0)?;
    let mut out = (pairs.len() as i32).to_be_bytes().to_vec();
    for text in pairs.iter().flat_map(|(key, value)| [Some(key), value]) {
        let length = text.map_or(-1, |t| t.len() as i32);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(text.unwrap_or_default());
    }
    Ok(Some(out.into()))
}

type Rows = std::vec::IntoIter<SqlResult<Option<Datum>>>;

fn each(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Rows> {
    let column = |name| Attribute::new(name, TEXTOID, -1, DEFAULT_COLLATION_OID);
    let desc = TupleDesc::new(vec![column("key"), column("value")]);
    let mut rows = Vec::new();
    for (key, value) in pairs(c, 0)?.iter() {
        let row = Row(vec![text_of(key), value.map(Datum::bytes)]);
        rows.push(anonymous(s, &desc, row).map(Some));
    }
    Ok(rows.into_iter())
}

/// Reads the value of a key, or changes it.
fn subscript(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let request = c.state.context.as_ref().and_then(|r| r.downcast_ref::<SubscriptCall>());
    let request = request.ok_or_else(|| {
        SqlError::internal(format!("function {} called without its subscripts", c.info.name))
    })?;
    let key = request.subscripts.first().and_then(|s| s.upper.as_ref()?.as_ref());
    if !request.assign {
        let (Some(key), Some(value)) = (key, c.arg_opt(0)) else { return Ok(None) };
        return Ok(Pairs::new(value)?.get(key.as_bytes()?).flatten().map(Datum::bytes));
    }
    let key = key.ok_or_else(|| {
        let message = "hstore subscript in assignment must not be null";
        SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message)
    })?;
    let new = pair(Some(key), c.arg_opt(1))?;
    let made = match c.arg_opt(0) {
        Some(value) => join(Pairs::new(value)?, [new].into_iter()),
        None => make(vec![new]),
    };
    made.map(Some)
}
