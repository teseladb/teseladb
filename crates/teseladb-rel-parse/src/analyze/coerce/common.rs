//! Translated from the choice of a common type in parser/parse_coerce.c of the reference (see NOTICE).

use teseladb_rel_catalog::coercion::{
    can_coerce_type, choose_common_type, unmatched_types, verify_common_type_from_oids,
};
use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{CoercionContext, CoercionForm, Node, expr_location};

use super::{Coercion, coerce_type};
use crate::analyze::state::ParseState;

const IMPLICIT: CoercionContext = CoercionContext::CoercionImplicit;

fn types_of(s: &mut Session, exprs: &[Node]) -> SqlResult<Vec<Oid>> {
    exprs.iter().map(|e| expr_type(s, e)).collect()
}

/// The type of a `CASE`, a `UNION` and the like from their expressions, and which of these it was taken from. That it is
/// found does not say that all can be converted to it.
pub fn select_common_type(
    s: &mut Session,
    p: &ParseState<'_>,
    exprs: &[Node],
    context: &str,
) -> SqlResult<(Oid, usize)> {
    let types = types_of(s, exprs)?;
    match choose_common_type(s, &types)? {
        Ok(chosen) => Ok((chosen.oid, chosen.from)),
        Err(pair) => Err(p.at(unmatched_types(s, context, &pair)?, expr_location(&exprs[pair.2]))),
    }
}

/// The same when it is no error that there is none.
pub fn find_common_type(s: &mut Session, exprs: &[Node]) -> SqlResult<Option<Oid>> {
    let types = types_of(s, exprs)?;
    Ok(choose_common_type(s, &types)?.ok().map(|chosen| chosen.oid))
}

/// Converts an expression to the common type.
pub fn coerce_to_common_type(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    to: Oid,
    context: &str,
) -> SqlResult<Node> {
    let from = expr_type(s, &node)?;
    if from == to {
        return Ok(node);
    }
    if can_coerce_type(s, from, to, IMPLICIT)? {
        let how = Coercion {
            typmod: -1,
            context: IMPLICIT,
            form: CoercionForm::CoerceImplicitCast,
            location: -1,
        };
        return coerce_type(s, p, node, from, to, how);
    }
    let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
    let message = format!("{context} could not convert type {from} to {to}");
    Err(p.at(SqlError::new(states::CANNOT_COERCE, message), expr_location(&node)))
}

/// Whether some expressions can be converted to a type.
pub fn verify_common_type(s: &mut Session, common: Oid, exprs: &[Node]) -> SqlResult<bool> {
    let types = types_of(s, exprs)?;
    verify_common_type_from_oids(s, common, &types)
}

/// The modifier of the common type: that of the expressions if all have it, or -1.
pub fn select_common_typmod(s: &mut Session, exprs: &[Node], common: Oid) -> SqlResult<i32> {
    let mut found = None;
    for expr in exprs {
        let expr = describe(s, expr)?;
        if expr.oid != common || found.is_some_and(|typmod| typmod != expr.modifier) {
            return Ok(-1);
        }
        found = Some(expr.modifier);
    }
    Ok(found.unwrap_or(-1))
}
