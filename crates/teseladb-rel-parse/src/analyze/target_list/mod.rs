//! Translated from parser/parse_target.c of the reference (see NOTICE): the columns of the row of a query.

mod assign;
mod name;
mod record;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::typing::{expr_type, need};
use teseladb_rel_nodes::{
    CmdType, CoercionContext, CommonTableExpr, Node, Query, RTEKind, TargetEntry,
};

use super::coerce::{Coercion, coerce_type};
use super::expr::{expand_star, needed, transform_expr};
use super::kind::ExprKind;
use super::relation::cte_of_entry;
use super::state::ParseState;

pub use assign::{
    Assignment, Place, check_insert_targets, transform_assigned, transform_assignment_indirection,
    update_target,
};
pub use name::{figure_index_name, figure_name};
pub(crate) use record::field;
pub use record::{expand_row, record_desc};

/// A column of the row of a query, with the next number.
pub fn target_entry(
    p: &mut ParseState<'_>,
    expr: Node,
    resname: Option<String>,
    resjunk: bool,
) -> TargetEntry {
    let resno = p.take_resno();
    TargetEntry { expr: Some(expr), resno, resname, resjunk, ..TargetEntry::default() }
}

/// The analysis of one expression of a row, whose name comes from it unless it is given or not needed.
pub fn transform_target(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    kind: ExprKind,
    name: Option<String>,
    resjunk: bool,
) -> SqlResult<TargetEntry> {
    let source = (name.is_none() && !resjunk).then(|| node.clone());
    let expr = match node {
        // A `DEFAULT` of an `UPDATE` waits until its column is known.
        node @ Node::SetToDefault(_) if kind == ExprKind::UpdateSource => node,
        node => transform_expr(s, p, node, kind)?,
    };
    let name = name.or_else(|| source.map(|node| figure_name(p, &node)));
    Ok(target_entry(p, expr, name, resjunk))
}

/// Whether a node is `table.*` or `(value).*`.
fn ends_in_star(node: &Node) -> bool {
    let last = match node {
        Node::ColumnRef(column) => column.fields.last(),
        Node::A_Indirection(i) => i.indirection.last(),
        _ => None,
    };
    matches!(last, Some(Node::A_Star(_)))
}

/// The columns a `*` stands for.
fn expand(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    kind: ExprKind,
) -> SqlResult<Vec<(String, Node)>> {
    match node {
        Node::ColumnRef(column) => expand_star(s, p, *column),
        Node::A_Indirection(mut i) => {
            i.indirection.pop();
            let row = transform_expr(s, p, Node::A_Indirection(i), kind)?;
            expand_row(s, p, row)
        }
        _ => needed(None).map(|_| Vec::new()),
    }
}

/// The analysis of the columns of a query.
pub fn transform_target_list(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: Vec<Node>,
    kind: ExprKind,
) -> SqlResult<Vec<TargetEntry>> {
    let mut found = Vec::with_capacity(list.len());
    for node in list {
        let Node::ResTarget(target) = node else {
            return Err(SqlError::internal("a column of a query is not one"));
        };
        let value = needed(target.val)?;
        // In an `UPDATE` it is of the row, and not of its columns.
        if kind != ExprKind::UpdateSource && ends_in_star(&value) {
            for (name, expr) in expand(s, p, value, kind)? {
                found.push(target_entry(p, expr, Some(name), false));
            }
            continue;
        }
        found.push(transform_target(s, p, value, kind, target.name, false)?);
    }
    // The queries of the assignments to several columns go at the end.
    found.append(&mut p.top.multiassign);
    Ok(found)
}

/// The analysis of a list of expressions, such as a row or one of the rows of `VALUES`.
pub fn transform_expression_list(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: Vec<Node>,
    kind: ExprKind,
    allow_default: bool,
) -> SqlResult<Vec<Node>> {
    let mut found = Vec::with_capacity(list.len());
    for node in list {
        if ends_in_star(&node) {
            found.extend(expand(s, p, node, kind)?.into_iter().map(|(_, expr)| expr));
        } else if allow_default && matches!(node, Node::SetToDefault(_)) {
            found.push(node);
        } else {
            found.push(transform_expr(s, p, node, kind)?);
        }
    }
    Ok(found)
}

/// Makes a text of each column whose type nothing has said.
pub fn resolve_unknowns(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: &mut [TargetEntry],
) -> SqlResult<()> {
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
    for column in list {
        if expr_type(s, need(column.expr.as_ref())?)? == t::UNKNOWNOID {
            let expr = needed(column.expr.take())?;
            column.expr = Some(coerce_type(s, p, expr, t::UNKNOWNOID, t::TEXTOID, how)?);
        }
    }
    Ok(())
}

/// The rows a query of `WITH` gives.
pub(crate) fn cte_columns(cte: &CommonTableExpr) -> SqlResult<&[Node]> {
    match &cte.ctequery {
        Some(Node::Query(query)) => Ok(result_columns(query)),
        _ => Err(SqlError::internal("a query of WITH is not analysed yet")),
    }
}

/// The columns of the rows a query gives.
pub(crate) fn result_columns(query: &Query) -> &[Node] {
    match query.command_type {
        CmdType::CmdSelect => &query.target_list,
        _ => &query.returning_list,
    }
}

/// A column of a list by its number, if it is of the row.
fn column_by_number(
    list: &[Node],
    number: i16,
    of: impl FnOnce() -> String,
) -> SqlResult<&TargetEntry> {
    let found = list.iter().find_map(|n| match n {
        Node::TargetEntry(column) if column.resno == number => Some(&**column),
        _ => None,
    });
    found
        .filter(|c| !c.resjunk)
        .ok_or_else(|| SqlError::internal(format!("{} does not have attribute {number}", of())))
}

/// Says of each column that is one of a table which table and column it is, for the client.
pub fn mark_origins(p: &ParseState<'_>, list: &mut [TargetEntry]) -> SqlResult<()> {
    for column in list {
        let Some(Node::Var(var)) = &column.expr else { continue };
        let entry = p.entry(var.varno, var.varlevelsup)?;
        let number = var.varattno;
        let name = || entry.eref.as_deref().and_then(|a| a.aliasname.clone()).unwrap_or_default();
        let from: (Oid, i16) = match entry.rtekind {
            RTEKind::RteRelation => (entry.relid, number),
            RTEKind::RteSubquery if number != 0 => {
                let list = entry.subquery.as_deref().map_or(&[][..], |q| &q.target_list);
                let of = column_by_number(list, number, || format!("subquery {}", name()))?;
                (of.resorigtbl, of.resorigcol)
            }
            RTEKind::RteCte if number != 0 && !entry.self_reference => {
                let cte = cte_of_entry(p, entry, var.varlevelsup)?;
                let list = cte_columns(cte)?;
                let extra = usize::from(cte.search_clause.is_some())
                    + 2 * usize::from(cte.cycle_clause.is_some());
                // The columns of `SEARCH` and `CYCLE` are not in the query yet.
                let place = number as usize;
                if extra > 0 && place > list.len() && place <= list.len() + extra {
                    continue;
                }
                let of = column_by_number(list, number, || format!("CTE {}", name()))?;
                (of.resorigtbl, of.resorigcol)
            }
            _ => continue,
        };
        (column.resorigtbl, column.resorigcol) = from;
    }
    Ok(())
}
