//! Translated from expand_function_arguments of optimizer/util/clauses.c of the reference (see NOTICE): the arguments of a
//! call in the order they are declared, with the default values of those that are missing.

use teseladb_rel_catalog::describe::regtypes::FUNC_MAX_ARGS;
use teseladb_rel_catalog::forms::PgProc;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{Node, from_text};

use super::make_arguments;
use crate::analyze::coerce::enforce_generic_type_consistency;
use crate::analyze::state::ParseState;

/// All the arguments of a call. `include_out` counts those that are only results.
pub fn expand_arguments(
    s: &mut Session,
    args: Vec<Node>,
    include_out: bool,
    result: Oid,
    function: &PgProc,
) -> SqlResult<Vec<Node>> {
    let all = function.proallargtypes.as_ref().filter(|_| include_out);
    let mut declared = all.map_or_else(|| function.proargtypes.0.to_vec(), Clone::clone);
    let count = declared.len();
    let named = args.iter().any(|arg| matches!(arg, Node::NamedArgExpr(_)));
    let args = if named {
        reorder(args, count, function)?
    } else if args.len() < count {
        let defaults = defaults(function)?;
        let given = args.len() + defaults.len();
        let skip = given.checked_sub(count);
        let skip = skip.ok_or_else(|| SqlError::internal("not enough default arguments"))?;
        args.into_iter().chain(defaults.into_iter().skip(skip)).collect()
    } else {
        return Ok(args);
    };
    // A default value of a type of any kind may have to be converted to the one it has in this call.
    if args.len() > FUNC_MAX_ARGS {
        return Err(SqlError::internal("too many function arguments"));
    }
    let mut actual = Vec::with_capacity(args.len());
    for arg in &args {
        actual.push(expr_type(s, arg)?);
    }
    let found =
        enforce_generic_type_consistency(s, &actual, &mut declared, function.prorettype, false)?;
    if found != result {
        let message = "function's resolved result type changed during planning";
        return Err(SqlError::internal(message));
    }
    make_arguments(s, &mut ParseState::default(), args, &actual, &declared)
}

fn defaults(function: &PgProc) -> SqlResult<Vec<Node>> {
    let text = function.proargdefaults.as_deref();
    let text = text.ok_or_else(|| SqlError::internal("unexpected null value in proargdefaults"))?;
    match from_text(text) {
        Ok(Node::List(list)) => Ok(list),
        _ => Err(SqlError::internal("the default values of a function are not a list")),
    }
}

/// Puts each argument in its place.
fn reorder(args: Vec<Node>, count: usize, function: &PgProc) -> SqlResult<Vec<Node>> {
    if count > FUNC_MAX_ARGS {
        return Err(SqlError::internal("too many function arguments"));
    }
    let given = args.len();
    let mut places: Vec<Option<Node>> = vec![None; count];
    for (n, arg) in args.into_iter().enumerate() {
        let (place, arg) = match arg {
            Node::NamedArgExpr(named) => (named.argnumber as usize, named.arg),
            arg => (n, Some(arg)),
        };
        let place = places.get_mut(place);
        *place.ok_or_else(|| SqlError::internal("an argument has no place"))? = arg;
    }
    if given < count {
        let defaults = defaults(function)?;
        let first = count.saturating_sub(defaults.len());
        for (place, value) in places[first..].iter_mut().zip(defaults) {
            place.get_or_insert(value);
        }
    }
    let lost = || SqlError::internal("an argument of a function is missing");
    places.into_iter().map(|arg| arg.ok_or_else(lost)).collect()
}
