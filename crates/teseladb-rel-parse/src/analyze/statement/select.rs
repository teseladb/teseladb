//! Translated from transformSelectStmt, transformReturnStmt and transformPLAssignStmt of parser/analyze.c of the reference
//! (see NOTICE).

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    CmdType, CoercionContext, ColumnRef, IntoClause, Node, PLAssignStmt, Query, ReturnStmt,
    SelectStmt, TargetEntry, expr_location,
};

use super::locking::lock_rows;
use super::{columns, finish, found, nodes, start};
use crate::analyze::agg::check_aggregates;
use crate::analyze::clause::{
    transform_condition, transform_distinct, transform_distinct_on, transform_from,
    transform_group, transform_limit, transform_sort, transform_windows,
};
use crate::analyze::coerce::{Coercion, coerce_to_target_type, is_complex};
use crate::analyze::collate::assign_query_collations;
use crate::analyze::expr::{needed, transform_expr};
use crate::analyze::kind::ExprKind;
use crate::analyze::state::ParseState;
use crate::analyze::target_list::{
    Place, mark_origins, resolve_unknowns, transform_assignment_indirection, transform_target_list,
};

/// The variable of a language a `SELECT` gives its value to.
pub(super) struct Variable {
    name: String,
    target: Node,
    indirection: Vec<Node>,
}

/// Fails for an `INTO` where it cannot be.
pub(super) fn refuse_into(
    p: &ParseState<'_>,
    into: Option<&IntoClause>,
    message: &str,
) -> SqlResult<()> {
    let Some(into) = into else { return Ok(()) };
    let location = into.rel.as_ref().map_or(-1, |rel| rel.location);
    Err(p.error(states::SYNTAX_ERROR, message, location))
}

pub(super) fn transform_select(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: SelectStmt,
    variable: Option<Variable>,
) -> SqlResult<Query> {
    let mut query = start(s, p, CmdType::CmdSelect, stmt.with_clause)?;
    refuse_into(p, stmt.into_clause.as_deref(), "SELECT ... INTO is not allowed here")?;
    for clause in stmt.locking_clause {
        let Node::LockingClause(clause) = clause else {
            return Err(SqlError::internal("a clause that locks rows is not one"));
        };
        p.top.locking.push(*clause);
    }
    for window in stmt.window_clause {
        let Node::WindowDef(window) = window else {
            return Err(SqlError::internal("a window is not one"));
        };
        p.top.windows.push(*window);
    }
    transform_from(s, p, stmt.from_clause)?;
    let mut list = transform_target_list(s, p, stmt.target_list, ExprKind::SelectTarget)?;
    match variable {
        Some(variable) => assign(s, p, &mut list, variable)?,
        None => mark_origins(p, &mut list)?,
    }
    let quals = transform_condition(s, p, stmt.where_clause, ExprKind::Where, "WHERE")?;
    query.having_qual = transform_condition(s, p, stmt.having_clause, ExprKind::Having, "HAVING")?;
    // What is ordered or grouped by goes to the row, so the order of these is that of its columns.
    let sort = transform_sort(s, p, stmt.sort_clause, &mut list, ExprKind::OrderBy, false)?;
    let kind = ExprKind::GroupBy;
    let (group, sets) = transform_group(s, p, stmt.group_clause, &mut list, &sort, kind, false)?;
    query.group_distinct = stmt.group_distinct;
    let distinct = match stmt.distinct_clause.first() {
        None => Vec::new(),
        Some(Node::Null) => transform_distinct(s, p, &mut list, &sort, false)?,
        Some(_) => {
            query.has_distinct_on = true;
            transform_distinct_on(s, p, stmt.distinct_clause, &mut list, &sort)?
        }
    };
    let option = stmt.limit_option;
    query.limit_offset =
        transform_limit(s, p, stmt.limit_offset, ExprKind::Offset, "OFFSET", option)?;
    query.limit_count = transform_limit(s, p, stmt.limit_count, ExprKind::Limit, "LIMIT", option)?;
    query.limit_option = option;
    // The windows go after the row, where they are used.
    let windows = std::mem::take(&mut p.top.windows);
    query.window_clause = nodes(transform_windows(s, p, windows, &mut list)?);
    if p.top.resolve_unknowns {
        resolve_unknowns(s, p, &mut list)?;
    }
    query.target_list = columns(list);
    query.sort_clause = nodes(sort);
    query.group_clause = nodes(group);
    query.grouping_sets = sets;
    query.distinct_clause = nodes(distinct);
    found(p, &mut query, quals);
    lock_rows(p, &mut query)?;
    assign_query_collations(s, p, &mut query)?;
    let has_groups = !query.group_clause.is_empty() || !query.grouping_sets.is_empty();
    if p.top.has_aggs || has_groups || query.having_qual.is_some() {
        check_aggregates(s, p, &mut query)?;
    }
    finish(p, &mut query);
    Ok(query)
}

/// The analysis of the `RETURN` of a function.
pub(super) fn transform_return(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: ReturnStmt,
) -> SqlResult<Query> {
    let mut query = Query { command_type: CmdType::CmdSelect, is_return: true, ..Query::default() };
    let value = transform_expr(s, p, needed(stmt.returnval)?, ExprKind::SelectTarget)?;
    let mut list = [TargetEntry { expr: Some(value), resno: 1, ..TargetEntry::default() }];
    if p.top.resolve_unknowns {
        resolve_unknowns(s, p, &mut list)?;
    }
    query.target_list = columns(list.into());
    found(p, &mut query, None);
    assign_query_collations(s, p, &mut query)?;
    finish(p, &mut query);
    Ok(query)
}

/// The analysis of an assignment of a language: a `SELECT` whose only column has the type of the variable.
pub(super) fn transform_assignment(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: PLAssignStmt,
) -> SqlResult<Query> {
    let name = stmt.name.unwrap_or_default();
    // The first names can be of the variable: those of the block and of the record.
    let count = (stmt.nnames.max(1) as usize - 1).min(stmt.indirection.len());
    let mut names = stmt.indirection;
    let indirection = names.split_off(count);
    if names.iter().any(|n| !matches!(n, Node::String(_))) {
        return Err(SqlError::internal("invalid name count in PLAssignStmt"));
    }
    let mut fields = vec![Node::string(&*name)];
    fields.extend(names);
    let column = ColumnRef { fields, location: stmt.location };
    let target = transform_expr(s, p, column.into(), ExprKind::UpdateTarget)?;
    let val = stmt.val.ok_or_else(|| SqlError::internal("an assignment has no value"))?;
    let before = std::mem::replace(&mut p.top.resolve_unknowns, false);
    let query = transform_select(s, p, *val, Some(Variable { name, target, indirection }))?;
    p.top.resolve_unknowns = before;
    Ok(query)
}

fn is_row(s: &mut Session, of: Oid) -> SqlResult<bool> {
    Ok(of == t::RECORDOID || is_complex(s, of)?)
}

/// Gives the only column of the row the type of a variable.
fn assign(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: &mut [TargetEntry],
    variable: Variable,
) -> SqlResult<()> {
    let Variable { name, target, indirection } = variable;
    let is = describe(s, &target)?;
    let count = list.len();
    let [column] = list else {
        let what = if count == 1 { "column" } else { "columns" };
        let message = format!("assignment source returned {count} {what}");
        return Err(SqlError::new(states::SYNTAX_ERROR, message));
    };
    let expr = needed(column.expr.take())?;
    let from = expr_type(s, &expr)?;
    p.top.expr_kind = ExprKind::UpdateTarget;
    column.expr = Some(if !indirection.is_empty() {
        let location = expr_location(&target);
        let place = Place {
            name: &name,
            subscript: false,
            oid: is.oid,
            typmod: is.modifier,
            collation: is.collation,
        };
        transform_assignment_indirection(s, p, target, place, indirection, expr, location)?
    } else if is.oid != from && is_row(s, is.oid)? && is_row(s, from)? {
        // The language converts a row to another.
        expr
    } else {
        let location = expr_location(&expr);
        let how = Coercion::unwritten(CoercionContext::CoercionPlpgsql, is.modifier);
        match coerce_to_target_type(s, p, expr, from, is.oid, how)? {
            Some(expr) => expr,
            None => {
                let (to, from) = (format_type_be(s, is.oid)?, format_type_be(s, from)?);
                let message =
                    format!("variable \"{name}\" is of type {to} but expression is of type {from}");
                let error = p.error(states::DATATYPE_MISMATCH, message, location);
                return Err(error.hint("You will need to rewrite or cast the expression."));
            }
        }
    });
    p.top.expr_kind = ExprKind::None;
    Ok(())
}
