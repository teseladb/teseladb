//! Translated from `recheck_cast_function_args` of optimizer/util/clauses.c and the parts of parser/parse_coerce.c it uses of
//! the reference (see NOTICE): the arguments of a call with the types its function works with.

use teseladb_rel_catalog::coercion::{
    CoercionPath, enforce_generic_type_consistency, find_coercion_pathway,
};
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    ArrayCoerceExpr, CaseTestExpr, CoerceViaIO, CoercionContext, CoercionForm, FuncExpr, Node,
    RelabelType,
};

use super::catalog::{format_type, function_row};
use super::expr::{expr_type, expr_typmod};
use super::make::{bool_const, constant};
use super::typcache::base_type;

const FORMAT: CoercionForm = CoercionForm::CoerceImplicitCast;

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

fn relabel(node: Node, resulttype: Oid) -> Node {
    RelabelType {
        arg: Some(node),
        resulttype,
        resulttypmod: -1,
        resultcollid: Oid::INVALID,
        relabelformat: FORMAT,
        location: -1,
    }
    .into()
}

/// `coerce_type`, for an expression whose type is known.
fn convert(s: &mut Session, node: Node, from: Oid, to: Oid) -> SqlResult<Node> {
    if from == to {
        return Ok(node);
    }
    match to {
        pg_type::ANYOID
        | pg_type::ANYELEMENTOID
        | pg_type::ANYNONARRAYOID
        | pg_type::ANYCOMPATIBLEOID
        | pg_type::ANYCOMPATIBLENONARRAYOID => return Ok(node),
        pg_type::ANYARRAYOID
        | pg_type::ANYENUMOID
        | pg_type::ANYRANGEOID
        | pg_type::ANYMULTIRANGEOID
        | pg_type::ANYCOMPATIBLEARRAYOID
        | pg_type::ANYCOMPATIBLERANGEOID
        | pg_type::ANYCOMPATIBLEMULTIRANGEOID => {
            // The functions look at the type itself and do not know the domains.
            let base = base_type(s, from)?.oid;
            return Ok(if base == from { node } else { relabel(node, base) });
        }
        _ => {}
    }
    let path = find_coercion_pathway(s, to, from, CoercionContext::CoercionImplicit)?;
    Ok(match path {
        Some(CoercionPath::Relabel) => relabel(node, to),
        Some(CoercionPath::ViaIo) => CoerceViaIO {
            arg: Some(node),
            resulttype: to,
            resultcollid: Oid::INVALID,
            coerceformat: FORMAT,
            location: -1,
        }
        .into(),
        Some(CoercionPath::Function(function)) => {
            let count = s.function(function)?.arg_types.len();
            let mut args: Vec<Node> = vec![node];
            // Some want the modifier and whether the conversion was written.
            if count >= 2 {
                let none = Some((-1i32).into());
                args.push(constant(s, pg_type::INT4OID, -1, Oid::INVALID, none)?.into());
            }
            if count == 3 {
                args.push(bool_const(Some(false)));
            }
            FuncExpr {
                funcid: function,
                funcresulttype: to,
                funcformat: FORMAT,
                args,
                location: -1,
                ..FuncExpr::default()
            }
            .into()
        }
        Some(CoercionPath::Array) => {
            let from = base_type(s, from)?.element;
            let element = base_type(s, to)?.element;
            let type_mod = expr_typmod(s, &node)?;
            let one = CaseTestExpr { type_id: from, type_mod, collation: Oid::INVALID };
            let one = convert(s, one.into(), from, element)?;
            ArrayCoerceExpr {
                arg: Some(node),
                resulttypmod: expr_typmod(s, &one)?,
                elemexpr: Some(one),
                resulttype: to,
                resultcollid: Oid::INVALID,
                coerceformat: FORMAT,
                location: -1,
            }
            .into()
        }
        // Any row is a `record`.
        None if matches!(to, pg_type::RECORDOID | pg_type::RECORDARRAYOID) => node,
        None => {
            let (from, to) = (format_type(s, from)?, format_type(s, to)?);
            let message = format!("failed to find conversion function from {from} to {to}");
            return Err(SqlError::internal(message));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::ids::pg_type::{INT4ARRAYOID, INT4OID, INT8ARRAYOID, INT8OID};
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
}
