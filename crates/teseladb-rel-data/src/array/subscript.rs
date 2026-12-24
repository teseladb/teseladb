//! Arrays read and changed by subscripts.

use teseladb_rel_core::subscript::{Subscript, SubscriptCall};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::access::{
    Bounds, get_element, get_fixed_element, get_slice, set_element, set_fixed_element, set_slice,
};
use super::{check_dimensions, empty, layout_of, take_apart, to_value};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("array_subscript_handler", array_subscript_handler),
        ("raw_array_subscript_handler", array_subscript_handler),
    ]);
}

/// What the caller asks for.
pub(crate) fn request<'a>(call: &'a FnCall<'_>) -> SqlResult<&'a SubscriptCall> {
    let context = call.state.context.as_ref();
    context.and_then(|c| c.downcast_ref()).ok_or_else(|| {
        SqlError::internal(format!("function {} called without its subscripts", call.info.name))
    })
}

/// The bounds as numbers, or `None` when one of them is null in a fetch.
fn numbers(request: &SubscriptCall) -> SqlResult<Option<Vec<Bounds>>> {
    let mut out = Vec::with_capacity(request.subscripts.len());
    let mut null = false;
    let mut number = |bound: &Option<Option<Datum>>| match bound {
        None => Ok(None),
        Some(Some(value)) => value.as_i32().map(Some),
        Some(None) if request.assign => Err(SqlError::new(
            states::NULL_VALUE_NOT_ALLOWED,
            "array subscript in assignment must not be null",
        )),
        Some(None) => {
            null = true;
            Ok(None)
        }
    };
    for Subscript { lower, upper } in &request.subscripts {
        let upper = number(upper)?;
        out.push((number(lower)?, upper));
    }
    Ok((!null).then_some(out))
}

fn array_subscript_handler(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let request = request(call)?;
    let container = call.arg_opt(0);
    check_dimensions(request.subscripts.len())?;
    let Some(bounds) = numbers(request)? else { return Ok(None) };
    let at: Vec<i32> = bounds.iter().map(|(_, upper)| upper.unwrap_or(0)).collect();
    let length = s.type_info(request.container)?.layout.length;
    let layout = layout_of(s, request.element)?;
    if !request.assign {
        let Some(container) = container else { return Ok(None) };
        if length > 0 {
            if request.slice {
                return Err(SqlError::unsupported("slices of fixed-length arrays not implemented"));
            }
            return get_fixed_element(container, length as usize, layout, &at);
        }
        let (array, layout) = take_apart(s, container)?;
        if request.slice {
            return to_value(&get_slice(&array, &bounds), layout).map(Some);
        }
        return Ok(get_element(&array, &at));
    }
    let new = call.arg_opt(1).cloned();
    if length > 0 {
        // A null container or a null value leave a value of fixed length as it was.
        let (Some(container), true) = (container, new.is_some()) else {
            return Ok(container.cloned());
        };
        if request.slice {
            return Err(SqlError::unsupported(
                "updates on slices of fixed-length arrays not implemented",
            ));
        }
        return set_fixed_element(container, length as usize, layout, &at, new).map(Some);
    }
    let array = match container {
        Some(container) => take_apart(s, container)?.0,
        None => empty(request.element),
    };
    let array = if !request.slice {
        set_element(array, &at, new)?
    } else if let Some(source) = new {
        set_slice(array, &bounds, &take_apart(s, &source)?.0)?
    } else {
        array
    };
    to_value(&array, layout).map(Some)
}
