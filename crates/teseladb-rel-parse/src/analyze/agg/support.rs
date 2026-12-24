//! Translated from the end of parser/parse_agg.c of the reference (see NOTICE): what the plan and the execution of an
//! aggregate ask of its arguments, and the calls its support functions see.

use teseladb_rel_catalog::coercion::{enforce_generic_type_consistency, is_polymorphic};
use teseladb_rel_catalog::describe::regtypes::FUNC_MAX_ARGS;
use teseladb_rel_catalog::lsyscache::{get_func_signature, get_type};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{expr_type, need, target};
use teseladb_rel_nodes::{Aggref, CoercionForm, FuncExpr, Node, Param, ParamKind};

use crate::analyze::build::func_expr;

/// The types of the arguments of an aggregate, the direct ones first.
pub fn get_aggregate_argtypes(aggref: &Aggref) -> SqlResult<Vec<Oid>> {
    let most = FUNC_MAX_ARGS - 1;
    if aggref.aggargtypes.len() > most {
        let message = format!("aggregates cannot have more than {most} arguments");
        return Err(SqlError::new(states::TOO_MANY_ARGUMENTS, message));
    }
    let oid = |node: &Node| match node {
        Node::OidItem(oid) => Ok(*oid),
        _ => Err(SqlError::internal("a type of an argument is not one")),
    };
    aggref.aggargtypes.iter().map(oid).collect()
}

/// The type of the state of an aggregate for the types of its arguments.
pub fn resolve_aggregate_transtype(
    s: &mut Session,
    function: Oid,
    state: Oid,
    inputs: &[Oid],
) -> SqlResult<Oid> {
    if !is_polymorphic(state) {
        return Ok(state);
    }
    let (_, mut declared) = get_func_signature(s, function)?;
    let actual = inputs.get(..declared.len());
    let actual = actual.ok_or_else(|| SqlError::internal("an aggregate lacks arguments"))?;
    enforce_generic_type_consistency(s, actual, &mut declared, state, false)
}

/// Whether the arguments of an aggregate can go from one process to another in binary.
pub fn agg_args_support_sendreceive(s: &mut Session, aggref: &Aggref) -> SqlResult<bool> {
    for argument in &aggref.args {
        let oid = expr_type(s, need(target(argument)?.expr.as_ref())?)?;
        // Its columns are not known until it is received.
        if oid == t::RECORDOID {
            return Ok(false);
        }
        let form = get_type(s, oid)?;
        if !form.typbyval && !(form.typsend.is_valid() && form.typreceive.is_valid()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An argument whose value is not in the tree.
fn argument(paramtype: Oid, paramcollid: Oid) -> Node {
    Param {
        paramkind: ParamKind::ParamExec,
        paramid: -1,
        paramtype,
        paramtypmod: -1,
        paramcollid,
        location: -1,
    }
    .into()
}

fn call(function: Oid, result: Oid, args: Vec<Node>, collation: Oid) -> FuncExpr {
    let made = func_expr(function, result, args, CoercionForm::CoerceExplicitCall);
    FuncExpr { inputcollid: collation, ..made }
}

/// The call to the function that adds a row to the state, or to the one that takes it away. `inputs` are the types of
/// the arguments that are not direct.
pub fn build_aggregate_transfn_expr(
    function: Oid,
    state: Oid,
    inputs: &[Oid],
    variadic: bool,
    collation: Oid,
) -> FuncExpr {
    let types = std::iter::once(&state).chain(inputs);
    let args = types.map(|oid| argument(*oid, collation)).collect();
    FuncExpr { funcvariadic: variadic, ..call(function, state, args, collation) }
}

/// The call to the function that writes a state as bytes.
pub fn build_aggregate_serialfn_expr(function: Oid) -> FuncExpr {
    let args = vec![argument(t::INTERNALOID, Oid::INVALID)];
    call(function, t::BYTEAOID, args, Oid::INVALID)
}

/// The call to the function that reads a state from its bytes.
pub fn build_aggregate_deserialfn_expr(function: Oid) -> FuncExpr {
    let args = vec![argument(t::BYTEAOID, Oid::INVALID), argument(t::INTERNALOID, Oid::INVALID)];
    call(function, t::INTERNALOID, args, Oid::INVALID)
}

/// The call to the function that gives the result. `inputs` are the types it gets after the state.
pub fn build_aggregate_finalfn_expr(
    function: Oid,
    state: Oid,
    inputs: &[Oid],
    result: Oid,
    collation: Oid,
) -> FuncExpr {
    let types = std::iter::once(&state).chain(inputs);
    let args = types.map(|oid| argument(*oid, collation)).collect();
    call(function, result, args, collation)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::functions::{F_ANY_VALUE, F_FLOAT8_AVG};
    use teseladb_rel_nodes::{Const, TargetEntry};

    use super::*;
    use crate::analyze::testing::kit;

    fn aggregate(oid: Oid) -> Aggref {
        let value = Const { consttype: oid, ..Const::default() };
        let entry = TargetEntry { expr: Some(value.into()), ..TargetEntry::default() };
        Aggref {
            args: vec![entry.into()],
            aggargtypes: vec![Node::OidItem(oid)],
            ..Aggref::default()
        }
    }

    #[test]
    fn a_polymorphic_state_takes_the_type_of_the_argument() {
        let mut kit = kit();
        let s = &mut kit.session;
        let inputs = get_aggregate_argtypes(&aggregate(t::TEXTOID)).unwrap();
        let mut state = |of| resolve_aggregate_transtype(s, F_ANY_VALUE, of, &inputs).unwrap();
        assert_eq!(state(t::ANYELEMENTOID), t::TEXTOID);
        assert_eq!(state(t::INTERNALOID), t::INTERNALOID);
    }

    #[test]
    fn an_aggregate_has_a_limit_of_arguments() {
        let many = Aggref {
            aggargtypes: vec![Node::OidItem(t::INT4OID); FUNC_MAX_ARGS],
            ..Aggref::default()
        };
        let error = get_aggregate_argtypes(&many).unwrap_err();
        assert_eq!(error.code, states::TOO_MANY_ARGUMENTS);
        assert_eq!(error.message, "aggregates cannot have more than 99 arguments");
    }

    #[test]
    fn a_value_goes_to_another_process_if_its_type_is_sent_and_received() {
        let mut kit = kit();
        let mut can =
            |oid| agg_args_support_sendreceive(&mut kit.session, &aggregate(oid)).unwrap();
        assert!(can(t::INT4OID) && can(t::NUMERICOID));
        assert!(!can(t::RECORDOID) && !can(t::ACLITEMOID));
    }

    #[test]
    fn the_calls_have_arguments_of_the_right_types() {
        let types = |call: &FuncExpr| -> Vec<Oid> {
            let of = |arg: &Node| match arg {
                Node::Param(p) => p.paramtype,
                other => panic!("{other:?}"),
            };
            call.args.iter().map(of).collect()
        };
        let state = t::FLOAT8ARRAYOID;
        let call = build_aggregate_transfn_expr(Oid(1), state, &[t::TEXTOID], true, Oid(100));
        assert_eq!((types(&call), call.funcresulttype), (vec![state, t::TEXTOID], state));
        assert!(call.funcvariadic && call.inputcollid == Oid(100));
        let call = build_aggregate_serialfn_expr(Oid(1));
        assert_eq!((types(&call), call.funcresulttype), (vec![t::INTERNALOID], t::BYTEAOID));
        let call = build_aggregate_deserialfn_expr(Oid(1));
        let expected = vec![t::BYTEAOID, t::INTERNALOID];
        assert_eq!((types(&call), call.funcresulttype), (expected, t::INTERNALOID));
        let call = build_aggregate_finalfn_expr(F_FLOAT8_AVG, state, &[], t::FLOAT8OID, Oid(0));
        assert_eq!((types(&call), call.funcresulttype), (vec![state], t::FLOAT8OID));
    }
}
