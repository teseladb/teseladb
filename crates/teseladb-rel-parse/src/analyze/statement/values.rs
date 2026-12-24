//! Translated from transformValuesClause of parser/analyze.c of the reference (see NOTICE): `VALUES` as a query.

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::Typed;
use teseladb_rel_nodes::{CmdType, Node, Query, SelectStmt, TargetEntry, list_location};

use super::{columns, finish, found, lock_name, nodes, start};
use crate::analyze::clause::{transform_limit, transform_sort};
use crate::analyze::coerce::{coerce_to_common_type, select_common_type, select_common_typmod};
use crate::analyze::collate::{assign_query_collations, select_common_collation};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{add_item, add_values, expand_item};
use crate::analyze::state::ParseState;
use crate::analyze::target_list::transform_expression_list;
use crate::analyze::walk::contain_vars_of_level;

/// The expressions of a row of `VALUES`.
pub(super) fn row_items(row: Node) -> SqlResult<Vec<Node>> {
    match row {
        Node::List(items) => Ok(items),
        _ => Err(SqlError::internal("a row of VALUES is not a list")),
    }
}

/// Fails for a row with another number of values than the first one.
pub(super) fn check_length(
    p: &ParseState<'_>,
    row: &[Node],
    length: &mut Option<usize>,
) -> SqlResult<()> {
    if *length.get_or_insert(row.len()) == row.len() {
        return Ok(());
    }
    let message = "VALUES lists must all be the same length";
    Err(p.error(states::SYNTAX_ERROR, message, list_location(row)))
}

pub(super) fn transform_values(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: SelectStmt,
) -> SqlResult<Query> {
    let mut query = start(s, p, CmdType::CmdSelect, stmt.with_clause)?;
    // By columns, because all the values of one are of the same type.
    let mut by_column: Vec<Vec<Node>> = Vec::new();
    let count = stmt.values_lists.len();
    let mut length = None;
    for row in stmt.values_lists {
        let row = transform_expression_list(s, p, row_items(row)?, ExprKind::Values, false)?;
        check_length(p, &row, &mut length)?;
        by_column.resize_with(row.len(), || Vec::with_capacity(count));
        for (column, value) in by_column.iter_mut().zip(row) {
            column.push(value);
        }
    }
    let mut types = Vec::with_capacity(by_column.len());
    let mut rows: Vec<Vec<Node>> = vec![Vec::with_capacity(by_column.len()); count];
    for column in by_column {
        let (oid, _) = select_common_type(s, p, &column, "VALUES")?;
        let mut values = Vec::with_capacity(count);
        for value in column {
            values.push(coerce_to_common_type(s, p, value, oid, "VALUES")?);
        }
        let modifier = select_common_typmod(s, &values, oid)?;
        let collation = select_common_collation(s, p, &mut values, true)?;
        types.push(Typed { oid, modifier, collation });
        for (row, value) in rows.iter_mut().zip(values) {
            row.push(value);
        }
    }
    let rows: Vec<Node> = rows.into_iter().map(Node::List).collect();
    // In a rule they can use the old and the new row.
    let lateral = !p.top.rtable.is_empty() && contain_vars_of_level(&rows, 0);
    let item = add_values(p, rows, &types, None, lateral, true)?;
    add_item(p, &item, true, true, true);
    let mut list = Vec::with_capacity(types.len());
    for (name, var) in expand_item(p, &item, 0, -1)? {
        let resno = p.take_resno();
        let (expr, resname) = (Some(var.into()), Some(name));
        list.push(TargetEntry { expr, resno, resname, ..TargetEntry::default() });
    }
    let sort = transform_sort(s, p, stmt.sort_clause, &mut list, ExprKind::OrderBy, false)?;
    let option = stmt.limit_option;
    query.limit_offset =
        transform_limit(s, p, stmt.limit_offset, ExprKind::Offset, "OFFSET", option)?;
    query.limit_count = transform_limit(s, p, stmt.limit_count, ExprKind::Limit, "LIMIT", option)?;
    query.limit_option = option;
    if let Some(Node::LockingClause(clause)) = stmt.locking_clause.first() {
        let message = format!("{} cannot be applied to VALUES", lock_name(clause.strength));
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
    }
    query.target_list = columns(list);
    query.sort_clause = nodes(sort);
    let has_sub_links = p.top.has_sub_links;
    found(p, &mut query, None);
    query.has_sub_links = has_sub_links;
    (query.has_aggs, query.has_window_funcs, query.has_target_sr_fs) = (false, false, false);
    assign_query_collations(s, p, &mut query)?;
    finish(p, &mut query);
    Ok(query)
}
