//! Translated from transformRangeTableSample of parser/parse_clause.c of the reference (see NOTICE), and what the handlers
//! of access/tablesample/ and of the extensions say of each method.

use teseladb_rel_catalog::lsyscache::{get_func_rettype, get_function};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, RangeTableSample, TableSampleClause};

use crate::analyze::coerce::coerce_to_specific_type;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::expr::transform_expr;
use crate::analyze::func::lookup_function;
use crate::analyze::kind::ExprKind;
use crate::analyze::state::ParseState;

/// What a method of `TABLESAMPLE` takes.
#[derive(Clone, Copy)]
struct Method {
    /// The types of its arguments.
    args: &'static [Oid],
    /// Whether a seed gives the same rows in another query.
    repeatable: bool,
}

/// The methods, by the symbol of their handler.
const METHODS: [(&str, Method); 4] = [
    ("tsm_bernoulli_handler", Method { args: &[t::FLOAT4OID], repeatable: true }),
    ("tsm_system_handler", Method { args: &[t::FLOAT4OID], repeatable: true }),
    ("tsm_system_rows_handler", Method { args: &[t::INT8OID], repeatable: false }),
    ("tsm_system_time_handler", Method { args: &[t::FLOAT8OID], repeatable: false }),
];

fn method_of(s: &mut Session, handler: Oid) -> SqlResult<Method> {
    let function = get_function(s, handler)?;
    let found = METHODS.iter().find(|(symbol, _)| *symbol == function.prosrc);
    found.map(|(_, method)| *method).ok_or_else(|| {
        SqlError::internal(format!(
            "tablesample handler function {handler} did not return a TsmRoutine struct"
        ))
    })
}

fn argument(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    to: Oid,
    construct: &str,
) -> SqlResult<Node> {
    let node = transform_expr(s, p, node, ExprKind::FromFunction)?;
    let mut node = coerce_to_specific_type(s, p, node, to, construct)?;
    assign_expr_collations(s, p, &mut node)?;
    Ok(node)
}

pub(super) fn transform_sample(
    s: &mut Session,
    p: &mut ParseState<'_>,
    sample: RangeTableSample,
) -> SqlResult<TableSampleClause> {
    let name = name_list_to_string(&sample.method);
    let location = sample.location;
    let handler = lookup_function(s, &sample.method, Some(&[t::INTERNALOID]), true)?;
    if !handler.is_valid() {
        let message = format!("tablesample method {name} does not exist");
        return Err(p.error(states::UNDEFINED_OBJECT, message, location));
    }
    if get_func_rettype(s, handler)? != t::TSM_HANDLEROID {
        let message = format!("function {name} must return type tsm_handler");
        return Err(p.error(states::WRONG_OBJECT_TYPE, message, location));
    }
    let method = method_of(s, handler)?;
    let (needed, given) = (method.args.len(), sample.args.len());
    if needed != given {
        let what = if needed == 1 { "argument" } else { "arguments" };
        let message = format!("tablesample method {name} requires {needed} {what}, not {given}");
        return Err(p.error(states::INVALID_TABLESAMPLE_ARGUMENT, message, location));
    }
    let mut args = Vec::with_capacity(given);
    for (arg, to) in sample.args.into_iter().zip(method.args) {
        args.push(argument(s, p, arg, *to, "TABLESAMPLE")?);
    }
    let repeatable = match sample.repeatable {
        Some(_) if !method.repeatable => {
            let message = format!("tablesample method {name} does not support REPEATABLE");
            return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
        }
        Some(seed) => Some(argument(s, p, seed, t::FLOAT8OID, "REPEATABLE")?),
        None => None,
    };
    Ok(TableSampleClause { tsmhandler: handler, args, repeatable })
}
