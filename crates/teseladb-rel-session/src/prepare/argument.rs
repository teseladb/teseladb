//! Translated from `EvaluateParams` of commands/prepare.c of the reference (see NOTICE): the analysis of a value given to
//! `EXECUTE`.

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::{Oid, Session, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{CoercionContext, Node, expr_location};
use teseladb_rel_parse::analyze::coerce::{Coercion, coerce_to_target_type};
use teseladb_rel_parse::analyze::collate::assign_expr_collations;
use teseladb_rel_parse::analyze::expr::transform_expr;
use teseladb_rel_parse::analyze::kind::ExprKind;
use teseladb_rel_parse::analyze::state::ParseState;

/// The value given for the parameter of a number, as an expression of its type.
pub(crate) fn argument(
    s: &mut Session,
    number: usize,
    given: &Node,
    to: Oid,
    text: &str,
) -> SqlResult<Node> {
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    let expr = transform_expr(s, &mut p, given.clone(), ExprKind::ExecuteParameter)?;
    let from = expr_type(s, &expr)?;
    let how = Coercion::unwritten(CoercionContext::CoercionAssignment, -1);
    let Some(mut expr) = coerce_to_target_type(s, &mut p, expr, from, to, how)? else {
        let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
        let message = format!(
            "parameter ${number} of type {from} cannot be coerced to the expected type {to}"
        );
        let error = p.error(states::DATATYPE_MISMATCH, message, expr_location(given));
        return Err(error.hint("You will need to rewrite or cast the expression."));
    };
    assign_expr_collations(s, &p, &mut expr)?;
    Ok(expr)
}
