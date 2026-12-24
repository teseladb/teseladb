//! The aggregates that make a document from the values of the rows.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::category::{Categorized, Category};
use super::get::invalid;
use super::jsonb::{self, Builder};
use super::text::arg_type;
use super::unique::Keys;
use super::write;
use crate::support::agg::{set_state, state};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("json_agg_transfn", |s, call| array(s, call, false)),
        ("json_agg_strict_transfn", |s, call| array(s, call, true)),
        ("json_agg_finalfn", |_, call| finish(call, b"]")),
        ("json_object_agg_transfn", |s, call| object(s, call, false, false)),
        ("json_object_agg_strict_transfn", |s, call| object(s, call, true, false)),
        ("json_object_agg_unique_transfn", |s, call| object(s, call, false, true)),
        ("json_object_agg_unique_strict_transfn", |s, call| object(s, call, true, true)),
        ("json_object_agg_finalfn", |_, call| finish(call, b" }")),
        ("jsonb_agg_transfn", |s, call| array_b(s, call, false)),
        ("jsonb_agg_strict_transfn", |s, call| array_b(s, call, true)),
        ("jsonb_agg_finalfn", |_, call| finish_b(call)),
        ("jsonb_object_agg_transfn", |s, call| object_b(s, call, false, false)),
        ("jsonb_object_agg_strict_transfn", |s, call| object_b(s, call, true, false)),
        ("jsonb_object_agg_unique_transfn", |s, call| object_b(s, call, false, true)),
        ("jsonb_object_agg_unique_strict_transfn", |s, call| object_b(s, call, true, true)),
        ("jsonb_object_agg_finalfn", |_, call| finish_b(call)),
    ]);
}

/// What an aggregate of `json` keeps.
struct Text {
    out: Vec<u8>,
    key: Categorized,
    value: Categorized,
    keys: Keys,
}

/// What an aggregate of `jsonb` keeps.
struct Binary {
    out: Builder<'static>,
    key: Categorized,
    value: Categorized,
}

/// How the values of an argument are written.
fn argument(s: &mut Session, call: &FnCall<'_>, n: usize, binary: bool) -> SqlResult<Categorized> {
    let type_oid = arg_type(call, n);
    if !type_oid.is_valid() {
        return Err(invalid("could not determine input data type"));
    }
    Categorized::new(s, type_oid, binary)
}

fn array(s: &mut Session, call: &mut FnCall<'_>, absent: bool) -> SqlResult<Option<Datum>> {
    let value = call.arg_opt(1).cloned();
    if state::<Text>(call)?.is_none() {
        let how = argument(s, call, 1, false)?;
        let new =
            Text { out: b"[".to_vec(), key: Categorized::NULL, value: how, keys: Keys::default() };
        set_state(call, new)?;
    }
    let Some(Text { out, value: how, .. }) = state(call)? else { return Ok(None) };
    if absent && value.is_none() {
        return Ok(None);
    }
    if out.len() > 1 {
        out.extend_from_slice(b", ");
        if value.is_some() && matches!(how.category, Category::Array | Category::Composite) {
            out.extend_from_slice(b"\n ");
        }
    }
    write::datum(s, value.as_ref(), how, false, out)?;
    Ok(None)
}

fn object(
    s: &mut Session,
    call: &mut FnCall<'_>,
    absent: bool,
    unique: bool,
) -> SqlResult<Option<Datum>> {
    let (key, value) = (call.arg_opt(1).cloned(), call.arg_opt(2).cloned());
    if state::<Text>(call)?.is_none() {
        let mut how = [Categorized::NULL; 2];
        for (n, how) in how.iter_mut().enumerate() {
            if !arg_type(call, n + 1).is_valid() {
                let message = format!("could not determine data type for argument {}", n + 1);
                return Err(invalid(message));
            }
            *how = argument(s, call, n + 1, false)?;
        }
        let [key, value] = how;
        set_state(call, Text { out: b"{ ".to_vec(), key, value, keys: Keys::default() })?;
    }
    let Some(Text { out, key: key_how, value: how, keys }) = state(call)? else { return Ok(None) };
    let Some(key) = key else {
        let message = "null value not allowed for object key";
        return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message));
    };
    // The key of a null that is left out still counts for those that have to be different.
    let skip = absent && value.is_none();
    if skip && !unique {
        return Ok(None);
    }
    let mut text = Vec::new();
    write::datum(s, Some(&key), key_how, true, &mut text)?;
    if unique {
        keys.add(&text)?;
        if skip {
            return Ok(None);
        }
    }
    if out.len() > 2 {
        out.extend_from_slice(b", ");
    }
    out.extend_from_slice(&text);
    out.extend_from_slice(b" : ");
    write::datum(s, value.as_ref(), how, false, out)?;
    Ok(None)
}

fn finish(call: &mut FnCall<'_>, end: &[u8]) -> SqlResult<Option<Datum>> {
    Ok(state::<Text>(call)?.map(|state| [&state.out, end].concat().into()))
}

fn array_b(s: &mut Session, call: &mut FnCall<'_>, absent: bool) -> SqlResult<Option<Datum>> {
    let value = call.arg_opt(1).cloned();
    if state::<Binary>(call)?.is_none() {
        let how = argument(s, call, 1, true)?;
        let mut out = Builder::default();
        out.begin_array();
        set_state(call, Binary { out, key: Categorized::NULL, value: how })?;
    }
    let Some(Binary { out, value: how, .. }) = state(call)? else { return Ok(None) };
    if !(absent && value.is_none()) {
        jsonb::datum(s, value.as_ref(), how, false, out)?;
    }
    Ok(None)
}

fn object_b(
    s: &mut Session,
    call: &mut FnCall<'_>,
    absent: bool,
    unique: bool,
) -> SqlResult<Option<Datum>> {
    let (key, value) = (call.arg_opt(1).cloned(), call.arg_opt(2).cloned());
    if state::<Binary>(call)?.is_none() {
        let mut out = Builder::default();
        out.begin_object_with(unique, absent);
        let (key, value) = (argument(s, call, 1, true)?, argument(s, call, 2, true)?);
        set_state(call, Binary { out, key, value })?;
    }
    let Some(Binary { out, key: key_how, value: how }) = state(call)? else { return Ok(None) };
    if key.is_none() {
        return Err(invalid("field name must not be null"));
    }
    if absent && value.is_none() && !unique {
        return Ok(None);
    }
    jsonb::datum(s, key.as_ref(), key_how, true, out)?;
    jsonb::datum(s, value.as_ref(), how, false, out)?;
    Ok(None)
}

/// The state stays as it was: a window can ask for the result again.
fn finish_b(call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(state) = state::<Binary>(call)? else { return Ok(None) };
    let mut out = state.out.clone();
    out.end()?;
    out.finish().map(Some)
}
