//! Translated from `recheck_cast_function_args` of optimizer/util/clauses.c of the reference (see NOTICE): the arguments of a call with the types its function works with.

use teseladb_rel_catalog::coercion::enforce_generic_type_consistency;
use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CoercionContext, Node};
use teseladb_rel_parse::analyze::coerce::{Coercion, coerce_type};
use teseladb_rel_parse::analyze::state::ParseState;

use super::catalog::function_row;
use super::expr::expr_type;

/// The arguments, once the defaults are among them, converted to what they stand for.
pub(super) fn recheck_cast_function_args(
    s: &mut Session,
    function: Oid,
    result: Oid,
    args: Vec<Node>,
) -> SqlResult<Vec<Node>> {
    let mut declared = s.function(function)?.arg_types.clone();
    declared.truncate(args.len());
    let actual: Vec<_> = args.iter().map(|a| expr_type(s, a)).collect::<SqlResult<_>>()?;
    let returns = function_row(s, function)?.oid(pg_proc::PRORETTYPE)?;
    let found = enforce_generic_type_consistency(s, &actual, &mut declared, returns, false)?;
    // Another type would be another call.
    if found != result {
        return Err(SqlError::internal("function's resolved result type changed during planning"));
    }
    let pairs = args.into_iter().zip(actual.into_iter().zip(declared));
    pairs.map(|(arg, (from, to))| convert(s, arg, from, to)).collect()
}

/// What `make_fn_arguments` does with each one.
fn convert(s: &mut Session, node: Node, from: Oid, to: Oid) -> SqlResult<Node> {
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
    coerce_type(s, &mut ParseState::default(), node, from, to, how)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::constant;
    use teseladb_rel_core::ids::pg_type::{self, INT4ARRAYOID, INT4OID, INT8ARRAYOID, INT8OID};
    use teseladb_rel_nodes::CaseTestExpr;
    use teseladb_rel_testkit::Kit;

    fn test(type_id: Oid) -> Node {
        CaseTestExpr { type_id, type_mod: -1, collation: Oid::INVALID }.into()
    }

    #[test]
    fn the_arguments_of_a_polymorphic_function_are_made_of_their_common_type() {
        let s = &mut Kit::new(&[]).session;
        // `array_append(anycompatiblearray, anycompatible)`.
        let append = teseladb_rel_core::functions::F_ARRAY_APPEND;
        let args = vec![test(INT4ARRAYOID), test(INT8OID)];
        let made = recheck_cast_function_args(s, append, INT8ARRAYOID, args).unwrap();
        let types: Vec<_> = made.iter().map(|n| expr_type(s, n).unwrap()).collect();
        assert_eq!(types, [INT8ARRAYOID, INT8OID]);
        assert!(matches!(&made[0], Node::ArrayCoerceExpr(e)
            if matches!(&e.elemexpr, Some(Node::FuncExpr(_)))));
        assert_eq!(made[1], test(INT8OID));
        // The result the call had is the one it has to keep.
        let args = vec![test(INT4ARRAYOID), test(INT8OID)];
        let error = recheck_cast_function_args(s, append, INT4ARRAYOID, args).unwrap_err();
        assert_eq!(error.message, "function's resolved result type changed during planning");
        assert_eq!(convert(s, test(INT4OID), INT4OID, pg_type::ANYOID), Ok(test(INT4OID)));
    }

    #[test]
    fn a_default_without_a_type_is_read_as_the_type_the_others_give() {
        let s = &mut Kit::new(&[]).session;
        // `array_append(anycompatiblearray, anycompatible)` with a null whose type is not known.
        let append = teseladb_rel_core::functions::F_ARRAY_APPEND;
        let null =
            |s: &mut Session, of| Node::from(constant(s, of, -1, Oid::INVALID, None).unwrap());
        let args = vec![test(INT4ARRAYOID), null(s, pg_type::UNKNOWNOID)];
        let made = recheck_cast_function_args(s, append, INT4ARRAYOID, args).unwrap();
        assert_eq!(made[1], null(s, INT4OID));
    }
}
