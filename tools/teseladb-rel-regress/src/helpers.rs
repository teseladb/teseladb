//! The functions that help the planner with another one.

use std::rc::Rc;

use teseladb_rel_core::fmgr::PgFn;
use teseladb_rel_core::functions::{F_EQJOINSEL, F_EQSEL};
use teseladb_rel_core::ids::{CacheId, pg_operator, pg_type};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{FnCall, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_lang::sql_fn::compile;
use teseladb_rel_lang::sql_fn::names::ParseInfo;
use teseladb_rel_nodes::hooks::ParseContext;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{Node, Query, RangeTblFunction};
use teseladb_rel_plan::info::Planner;
use teseladb_rel_plan::selfuncs::{EstimateArgs, call_estimator};
use teseladb_rel_plan::util::cost::{QualCost, cpu_operator_cost};
use teseladb_rel_plan::util::helper::{Answer, Request, answer};

use crate::Given;

pub(crate) const FUNCTIONS: &[(&str, PgFn)] =
    &[("test_support_func", support), ("test_inline_in_from_support_func", inline)];

/// For a function that is the equality of `int4` or `generate_series` of them.
fn support(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    answer(s, call, |s, st, request| {
        Ok(match request {
            Request::Selectivity { args, is_join, .. } => {
                let operator = Oid(pg_operator::INT4_EQUAL_OPERATOR as u32);
                let args = EstimateArgs { operator, ..args.clone() };
                let (estimator, kind) =
                    if *is_join { (F_EQJOINSEL, "join") } else { (F_EQSEL, "restriction") };
                let selec = call_estimator(&mut Planner { s, st }, estimator, args, kind)?;
                Some(Answer::Selectivity(selec))
            }
            Request::Cost { .. } => {
                let per_tuple = 2.0 * cpu_operator_cost(s);
                Some(Answer::Cost(QualCost { startup: 0.0, per_tuple }))
            }
            Request::Rows { node: Node::FuncExpr(call), .. } => match &call.args[..] {
                [Node::Const(first), Node::Const(last), ..] => {
                    match (&first.constvalue, &last.constvalue) {
                        (Some(first), Some(last)) => {
                            let rows = last.as_i32()?.wrapping_sub(first.as_i32()?);
                            Some(Answer::Rows(rows.wrapping_add(1).into()))
                        }
                        _ => None,
                    }
                }
                _ => None,
            },
            _ => None,
        })
    })
}

/// For a function that gives a column of a table by their names, and of the rows where it is a value if there is one.
fn inline(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    answer(s, call, |s, _, request| match request {
        Request::InlineInFrom(function) => {
            Ok(table_query(s, function)?.map(|query| Answer::Query(query.into())))
        }
        _ => Ok(None),
    })
}

fn warn(s: &mut Session, what: &str) {
    let message = format!("test_inline_in_from_support_func {what}");
    s.notice(SqlError::message(Severity::Warning, states::WARNING, message));
}

/// A text written in the call.
fn name(s: &mut Session, node: &Node) -> SqlResult<Option<String>> {
    let Node::Const(c) = node else {
        warn(s, "called with non-Const parameters");
        return Ok(None);
    };
    match &c.constvalue {
        Some(value) if c.consttype == pg_type::TEXTOID => {
            Ok(Some(quote_identifier(s, value.as_str()?)))
        }
        _ => {
            warn(s, "called with non-TEXT parameters");
            Ok(None)
        }
    }
}

fn table_query(s: &mut Session, function: &RangeTblFunction) -> SqlResult<Option<Query>> {
    let Some(Node::FuncExpr(call)) = &function.funcexpr else { return Ok(None) };
    let [column, table, filter] = &call.args[..] else {
        warn(s, &format!("called with {} args but expected 3", call.args.len()));
        return Ok(None);
    };
    let Some(column) = name(s, column)? else { return Ok(None) };
    let Some(table) = name(s, table)? else { return Ok(None) };
    let mut sql = format!("SELECT {column}::text FROM {table}");
    if !matches!(filter, Node::Const(c) if c.constvalue.is_none()) {
        sql.push_str(&format!(" WHERE {column}::text = $3"));
    }
    let row = s.need(CacheId::Procoid, &[call.funcid.into()])?;
    let types = call.args.iter().map(|arg| expr_type(s, arg)).collect::<SqlResult<Vec<_>>>()?;
    let mut info = ParseInfo::new(s, &row, &types, call.inputcollid)?;
    info.text = sql.as_str().into();
    let info = Rc::new(info);
    let parse = s.slot::<Pipeline>().parse;
    let raw = ParseContext::default().scope(s, |s| parse(s, &sql))?;
    let [raw] = &raw[..] else {
        warn(s, "parsed to more than one node");
        return Ok(None);
    };
    let mut queries = compile::analyze_and_rewrite(s, &info, raw)?;
    if queries.len() != 1 {
        warn(s, "rewrote to more than one node");
        return Ok(None);
    }
    Ok(queries.pop())
}
