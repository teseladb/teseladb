//! The subscripts of a `jsonb`: each one is a key or a place.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::build::{Builder, Tree};
use super::container::Container;
use super::edit::{get_element, set_element};
use crate::array::subscript::request;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[("jsonb_subscript_handler", jsonb_subscript_handler)]);
}

fn jsonb_subscript_handler(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let request = request(call)?;
    let path = request.subscripts.iter().map(|subscript| subscript.upper.as_ref()?.as_ref());
    let Some(path) = path_of(path, request.assign)? else { return Ok(None) };
    if request.assign {
        return assign(call.arg_opt(0), call.arg_opt(1), &path).map(Some);
    }
    fetch(call.arg_opt(0), &path)
}

/// The subscripts: places, or keys as text. `None` when one of those of a fetch is null.
pub(super) fn path_of<'a>(
    subscripts: impl Iterator<Item = Option<&'a Datum>>,
    assign: bool,
) -> SqlResult<Option<Vec<Datum>>> {
    let path: Option<Vec<Datum>> = subscripts.map(|subscript| subscript.cloned()).collect();
    if path.is_none() && assign {
        return Err(SqlError::new(
            states::NULL_VALUE_NOT_ALLOWED,
            "jsonb subscript in assignment must not be null",
        ));
    }
    Ok(path)
}

fn steps(path: &[Datum]) -> SqlResult<Vec<Vec<u8>>> {
    let step = |subscript: &Datum| match subscript {
        Datum::Int4(at) => Ok(at.to_string().into_bytes()),
        key => key.as_bytes().map(<[u8]>::to_vec),
    };
    path.iter().map(step).collect()
}

/// What the subscripts lead to.
pub(super) fn fetch(container: Option<&Datum>, path: &[Datum]) -> SqlResult<Option<Datum>> {
    let Some(container) = container else { return Ok(None) };
    get_element(container, &steps(path)?, false)
}

/// The document with a new value where the subscripts lead.
pub(super) fn assign(
    container: Option<&Datum>,
    new: Option<&Datum>,
    path: &[Datum],
) -> SqlResult<Datum> {
    let new = match new {
        Some(value) => Tree::from(Container::new(value)?.as_item()),
        None => Tree::Null,
    };
    let made;
    let container = match container {
        Some(container) => container,
        None => {
            // The first subscript says what a null becomes.
            let mut empty = Builder::default();
            if matches!(path.first(), Some(Datum::Int4(_))) {
                empty.begin_array();
            } else {
                empty.begin_object();
            }
            empty.end()?;
            made = empty.finish()?;
            &made
        }
    };
    set_element(container, &steps(path)?, new)
}
