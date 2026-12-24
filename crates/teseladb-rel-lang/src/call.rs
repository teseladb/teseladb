//! Translated from src/backend/commands/functioncmds.c of the reference (see NOTICE): `CALL`.

use std::rc::Rc;

use teseladb_rel_catalog::acl;
use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::result_type::output_columns;
use teseladb_rel_core::{
    Attribute, CacheId, FnCall, Oid, Row, Session, SqlError, SqlResult, TupleDesc, record, states,
};
use teseladb_rel_nodes::pipeline::{Dest, Params, Pipeline};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{ACL_EXECUTE, CallStmt, FuncExpr, ObjectType};

use crate::language::at_level;
use crate::plpgsql::expr::by_column;

/// `FUNC_MAX_ARGS`
const MAX_ARGUMENTS: usize = 100;

fn function(call: &CallStmt) -> SqlResult<&FuncExpr> {
    call.funcexpr.as_deref().ok_or_else(|| SqlError::internal("a CALL has not been analyzed"))
}

/// Runs a `CALL`. One that is `atomic` cannot end the transaction.
pub fn execute(
    s: &mut Session,
    call: &CallStmt,
    params: &Params,
    atomic: bool,
    dest: &mut dyn Dest,
) -> SqlResult<()> {
    let of = function(call)?;
    let row = s.need(CacheId::Procoid, &[of.funcid.into()])?;
    let (catalog, user) = (pg_proc::PROCEDURE_RELATION_ID, s.user);
    let allowed = acl::object_check(s, catalog, of.funcid, user, ACL_EXECUTE)?;
    acl::require(allowed, ObjectType::ObjectProcedure, row.str(pg_proc::PRONAME)?)?;
    // What a new transaction would have to set again keeps it in this one.
    let atomic = atomic || row.get(pg_proc::PROCONFIG).is_some() || row.bool(pg_proc::PROSECDEF)?;
    if of.args.len() > MAX_ARGUMENTS {
        let message = format!("cannot pass more than {MAX_ARGUMENTS} arguments to a procedure");
        return Err(SqlError::new(states::TOO_MANY_ARGUMENTS, message));
    }
    let info = s.function(of.funcid)?;
    let args = if atomic {
        arguments(s, of, params)?
    } else {
        let snapshot = s.txn().statement_snapshot(s)?;
        s.txn().push_snapshot(s, snapshot);
        let args = arguments(s, of, params);
        s.txn().pop_snapshot(s);
        args?
    };
    let info = teseladb_rel_core::FnInfo {
        arg_types: of.args.iter().map(|a| expr_type(s, a)).collect::<SqlResult<_>>()?,
        result_type: of.funcresulttype,
        ..(*info).clone()
    };
    let collation = of.inputcollid;
    let value = at_level(s, atomic, |s| {
        let mut state = FnState::default();
        s.invoke(&mut FnCall { args: &args, collation, info: &info, state: &mut state })
    })?;
    match of.funcresulttype {
        pg_type::VOIDOID => Ok(()),
        pg_type::RECORDOID => {
            let value =
                value.ok_or_else(|| SqlError::internal("procedure returned null record"))?;
            let (desc, row) = record::deform(s, &value)?;
            dest.start(s, &desc)?;
            dest.row(s, &row).map(|_| ())
        }
        other => {
            let message = format!("unexpected result type for procedure: {other}");
            Err(SqlError::internal(message))
        }
    }
}

fn arguments(
    s: &mut Session,
    of: &FuncExpr,
    params: &Params,
) -> SqlResult<Vec<Option<teseladb_rel_core::Datum>>> {
    let evaluate = s.slot::<Pipeline>().evaluate;
    let used: Vec<_> = (0..params.len()).collect();
    let row = Row(params.iter().map(|p| p.1.clone()).collect());
    let mut values = Vec::with_capacity(of.args.len());
    for arg in &of.args {
        let mut arg = arg.clone();
        if by_column(&mut arg, &used).is_none() {
            let message = "a parameter of CALL has no value";
            return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
        }
        values.push(evaluate(s, &arg, &row)?);
    }
    Ok(values)
}

/// `CallStmtResultDesc`: the columns of the row a `CALL` gives, or `None` when it gives none.
pub fn result_desc(s: &mut Session, call: &CallStmt) -> SqlResult<Option<Rc<TupleDesc>>> {
    let row = s.need(CacheId::Procoid, &[function(call)?.funcid.into()])?;
    let Some(desc) = output_columns(s, &row)? else { return Ok(None) };
    // A polymorphic one is of the type of its argument.
    let mut columns = Vec::with_capacity(desc.len());
    for (column, argument) in desc.attributes.iter().zip(&call.outargs) {
        columns.push(Attribute::new(&*column.name, expr_type(s, argument)?, -1, Oid::INVALID));
    }
    Ok(Some(Rc::new(TupleDesc::new(columns))))
}
