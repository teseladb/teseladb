//! The functions written in SQL (037 FR-001). Translated from src/backend/executor/functions.c,
//! src/backend/catalog/pg_proc.c and src/backend/optimizer/util/clauses.c of the reference (see NOTICE).

pub mod compile;
pub mod exec;
pub mod names;
pub mod retval;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_catalog::acl::{self, AclResult};
use teseladb_rel_core::fmgr::FnCall;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::result_type::{self, CallTypes, is_polymorphic, result_type};
use teseladb_rel_core::{
    Attribute, CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::hooks::ParseContext;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{ACL_EXECUTE, CmdType, FuncExpr, Node, Query, RangeTblFunction};

use self::names::ParseInfo;
use self::retval::{Expected, check_retval, check_statement};
use crate::language::Language;
use crate::transpose::transpose;
use crate::types::format_type;

/// The language `sql`.
pub struct SqlLanguage;

/// The types a function cannot have. Says whether one of its arguments is polymorphic.
fn check_types(s: &mut Session, row: &Row) -> SqlResult<bool> {
    let refused = |s: &mut Session, what: &str, oid: Oid| {
        let message = format!("SQL functions cannot {what} type {}", format_type(s, oid)?);
        SqlResult::Err(SqlError::new(states::INVALID_FUNCTION_DEFINITION, message))
    };
    let result = row.oid(pg_proc::PRORETTYPE)?;
    if s.type_info(result)?.kind == pg_type::TYPTYPE_PSEUDO
        && !matches!(result, pg_type::RECORDOID | pg_type::VOIDOID)
        && !is_polymorphic(result)
    {
        return refused(s, "return", result);
    }
    let arguments = result_type::arguments(row)?;
    let mut polymorphic = false;
    for (i, oid) in arguments.types.iter().enumerate() {
        if s.type_info(*oid)?.kind != pg_type::TYPTYPE_PSEUDO {
            continue;
        }
        if is_polymorphic(*oid) {
            polymorphic = true;
            continue;
        }
        let mode = arguments.modes.as_ref().map_or(pg_proc::PROARGMODE_IN, |m| m[i]);
        let is_record = matches!(*oid, pg_type::RECORDOID | pg_type::RECORDARRAYOID);
        if !is_record || !matches!(mode, pg_proc::PROARGMODE_OUT | pg_proc::PROARGMODE_TABLE) {
            return refused(s, "have arguments of", *oid);
        }
    }
    Ok(polymorphic)
}

/// Checks the statements of a function. With polymorphic arguments, only that they can be read.
fn check_body(s: &mut Session, function: Oid, row: &Row, polymorphic: bool) -> SqlResult<()> {
    let mut statements = Vec::new();
    if let Some(queries) = compile::stored_body(row)? {
        for query in queries {
            statements.push(compile::rewrite_stored(s, query)?);
        }
    } else {
        let parse = s.slot::<Pipeline>().parse;
        let text = row.str(pg_proc::PROSRC)?;
        let raw = ParseContext::default().scope(s, |s| parse(s, text))?;
        if !polymorphic {
            let info = Rc::new(ParseInfo::new(s, row, &[], Oid::INVALID)?);
            for raw in &raw {
                statements.push(compile::analyze_and_rewrite(s, &info, raw)?);
            }
        }
    }
    if polymorphic {
        return Ok(());
    }
    for queries in &statements {
        check_statement(queries)?;
    }
    let result = result_type(s, function, None, None)?;
    let kind = row.char(pg_proc::PROKIND)?;
    let expected = Expected { oid: result.oid, desc: result.desc, kind };
    check_retval(s, statements.last_mut().map_or(&mut [], |q| q), &expected, false).map(|_| ())
}

impl Language for SqlLanguage {
    fn validate(&self, s: &mut Session, function: Oid) -> SqlResult<()> {
        let row = s.need(CacheId::Procoid, &[function.into()])?;
        let polymorphic = check_types(s, &row)?;
        if !s.guc.on("check_function_bodies", true) {
            return Ok(());
        }
        let Err(error) = check_body(s, function, &row, polymorphic) else { return Ok(()) };
        Err(match transpose(s, error, row.str(pg_proc::PROSRC)?) {
            Ok(placed) => placed,
            Err(error) => error.within(format!("SQL function \"{}\"", row.str(pg_proc::PRONAME)?)),
        })
    }

    fn call(&self, s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        exec::call(s, call)
    }

    fn inline(&self, _: &mut Session, _: &str) -> SqlResult<()> {
        let message = "language \"sql\" does not support inline code execution";
        Err(SqlError::unsupported(message))
    }
}

/// [`SqlBody`](teseladb_rel_nodes::hooks::SqlBody): the only query of a function, for the planner to put it in the place of
/// a call.
pub fn body(s: &mut Session, call: &FuncExpr) -> SqlResult<Option<Query>> {
    let user = s.user;
    let catalog = pg_proc::PROCEDURE_RELATION_ID;
    let allowed = acl::object_check(s, catalog, call.funcid, user, ACL_EXECUTE)?;
    if allowed != AclResult::Ok {
        return Ok(None);
    }
    let row = s.need(CacheId::Procoid, &[call.funcid.into()])?;
    let args = arg_types(s, call)?;
    let Some(query) = only_query(s, call, &row, &args)? else { return Ok(None) };
    let expected = given(s, call, &row, &args)?;
    let mut queries = vec![query];
    if check_retval(s, &mut queries, &expected, false)? {
        return Ok(None);
    }
    Ok(queries.pop())
}

/// [`SqlTable`](teseladb_rel_nodes::hooks::SqlTable): the only query of a function that is called in the `FROM`, for the
/// planner to put it in the place of the call. Translated from `inline_sql_function_in_from`.
pub fn table(s: &mut Session, function: &RangeTblFunction) -> SqlResult<Option<Query>> {
    let Some(Node::FuncExpr(call)) = &function.funcexpr else { return Ok(None) };
    let row = s.need(CacheId::Procoid, &[call.funcid.into()])?;
    let args = arg_types(s, call)?;
    let Some(query) = only_query(s, call, &row, &args)? else { return Ok(None) };
    let mut queries = compile::rewrite_stored(s, query)?;
    if !matches!(&queries[..], [query] if query.command_type == CmdType::CmdSelect) {
        return Ok(None);
    }
    let mut expected = given(s, call, &row, &args)?;
    if !function.funccolnames.is_empty() {
        expected.desc = Some(Rc::new(listed_columns(function)));
    }
    // A row that comes in one column is not the columns of the table.
    let is_composite = expected.desc.is_some() || expected.oid == pg_type::RECORDOID;
    if !check_retval(s, &mut queries, &expected, true)? && is_composite {
        return Ok(None);
    }
    Ok(queries.pop())
}

/// `BuildDescFromLists`: the columns written with the call.
fn listed_columns(function: &RangeTblFunction) -> TupleDesc {
    let oid = |node: Option<&Node>| match node {
        Some(Node::OidItem(oid)) => *oid,
        _ => Oid::INVALID,
    };
    let column = |(i, name): (usize, &Node)| {
        let type_mod = match function.funccoltypmods.get(i) {
            Some(Node::IntItem(n)) => *n,
            _ => -1,
        };
        let collation = oid(function.funccolcollations.get(i));
        let name = name.as_string().unwrap_or_default();
        Attribute::new(name, oid(function.funccoltypes.get(i)), type_mod, collation)
    };
    TupleDesc::new(function.funccolnames.iter().enumerate().map(column).collect())
}

fn arg_types(s: &mut Session, call: &FuncExpr) -> SqlResult<Vec<Oid>> {
    call.args.iter().map(|a| expr_type(s, a)).collect()
}

/// What a call gives.
fn given(s: &mut Session, call: &FuncExpr, row: &Row, args: &[Oid]) -> SqlResult<Expected> {
    let types = CallTypes { args, result: call.funcresulttype, collation: call.inputcollid };
    let result = result_type(s, call.funcid, Some(types), None)?;
    let kind = row.char(pg_proc::PROKIND)?;
    Ok(Expected { oid: result.oid, desc: result.desc, kind })
}

/// The query of a body that has only one.
fn only_query(
    s: &mut Session,
    call: &FuncExpr,
    row: &Row,
    args: &[Oid],
) -> SqlResult<Option<Query>> {
    let text = row.str(pg_proc::PROSRC)?;
    if let Some(mut queries) = compile::stored_body(row)? {
        return Ok(if queries.len() == 1 { queries.pop() } else { None });
    }
    let info = Rc::new(ParseInfo::new(s, row, args, call.inputcollid)?);
    let parse = s.slot::<Pipeline>().parse;
    let raw = ParseContext::default().scope(s, |s| parse(s, text));
    let raw = raw.map_err(|e| compile::in_text(e, text))?;
    let [raw] = &raw[..] else { return Ok(None) };
    compile::analyze(s, &info, raw).map(Some).map_err(|e| compile::in_text(e, text))
}
