//! Translated from parser/parse_param.c of the reference (see NOTICE). The types an analysis finds for the parameters are
//! set by `coerce_type`.

use teseladb_rel_catalog::lsyscache::get_typcollation;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::{Node, Param, ParamKind, ParamRef, Query};

use super::kind::ExprKind;
use super::state::ParseState;
use super::walk::{Step, look_query};

/// The number of a parameter has to fit in a list of the reference.
const MAX_PARAMETER: i32 = 0x3fff_ffff / 4;

fn missing(p: &ParseState<'_>, number: i32, location: i32) -> SqlError {
    let message = format!("there is no parameter ${number}");
    p.error(states::UNDEFINED_PARAMETER, message, location)
}

/// The expression of a `$n`.
pub fn transform_param_ref(
    s: &mut Session,
    p: &mut ParseState<'_>,
    param: &ParamRef,
) -> SqlResult<Node> {
    if let Some(hooks) = p.hooks.clone() {
        let found = hooks.param_ref(s, param)?;
        return found.ok_or_else(|| missing(p, param.number, param.location));
    }
    let call = p.top.expr_kind == ExprKind::CallArgument;
    let found = p.params.as_deref_mut().and_then(|params| type_of(params, param.number, call));
    let Some(paramtype) = found else { return Err(missing(p, param.number, param.location)) };
    Ok(Param {
        paramkind: ParamKind::ParamExtern,
        paramid: param.number,
        paramtype,
        paramtypmod: -1,
        paramcollid: get_typcollation(s, paramtype)?,
        location: param.location,
    }
    .into())
}

fn type_of(params: &mut ParamTypes, number: i32, call: bool) -> Option<Oid> {
    let place = usize::try_from(number).ok()?.checked_sub(1)?;
    if params.fixed {
        return params.types.get(place).copied().filter(|oid| oid.is_valid());
    }
    if number > MAX_PARAMETER {
        return None;
    }
    if params.types.len() <= place {
        params.types.resize(place + 1, Oid::INVALID);
    }
    let oid = &mut params.types[place];
    // An argument of output comes as `void` from a client that does not know its type.
    if !oid.is_valid() || (*oid == t::VOIDOID && call) {
        *oid = t::UNKNOWNOID;
    }
    Some(*oid)
}

/// Fails for a parameter that was used before its type was known and ended up with another.
pub fn check_variable_parameters(p: &ParseState<'_>, query: &Query) -> SqlResult<()> {
    let Some(params) = p.params.as_deref().filter(|p| !p.fixed && !p.types.is_empty()) else {
        return Ok(());
    };
    let mut wrong = None;
    look_query(query, &mut |node, _| {
        let Node::Param(param) = node else { return Step::Into };
        if param.paramkind != ParamKind::ParamExtern {
            return Step::Over;
        }
        let number = param.paramid;
        let found = usize::try_from(number - 1).ok().and_then(|n| params.types.get(n));
        wrong = match found {
            Some(oid) if *oid == param.paramtype => return Step::Over,
            Some(_) => {
                let message = format!("could not determine data type of parameter ${number}");
                Some(p.error(states::AMBIGUOUS_PARAMETER, message, param.location))
            }
            None => Some(missing(p, number, param.location)),
        };
        Step::Stop
    });
    wrong.map_or(Ok(()), Err)
}
