//! Translated from transformUpdateStmt and transformDeleteStmt of parser/analyze.c of the reference (see NOTICE).

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_DELETE, ACL_UPDATE, CmdType, DeleteStmt, Node, Query, RangeVar, TargetEntry, UpdateStmt,
};

use super::returning::transform_returning;
use super::{columns, finish, found, start};
use crate::analyze::agg::check_aggregates;
use crate::analyze::clause::{set_target_table, transform_condition, transform_from};
use crate::analyze::collate::assign_query_collations;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{column_member, column_number};
use crate::analyze::state::ParseState;
use crate::analyze::target_list::{Assignment, transform_target_list, update_target};

/// Opens the table of an `UPDATE` or a `DELETE` and adds the other tables, which cannot see it.
fn read_tables(
    s: &mut Session,
    p: &mut ParseState<'_>,
    relation: Option<Box<RangeVar>>,
    others: Vec<Node>,
    condition: Option<&Node>,
    privileges: u64,
) -> SqlResult<i32> {
    let relation = relation.ok_or_else(|| SqlError::internal("a statement has no table"))?;
    let place = set_target_table(s, p, &relation, relation.inh, true, privileges)?;
    let is_view = p.top.target_relation.as_ref().is_some_and(|r| r.kind == pg_class::RELKIND_VIEW);
    if is_view && matches!(condition, Some(Node::CurrentOfExpr(_))) {
        let message = "WHERE CURRENT OF on a view is not implemented";
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
    }
    for item in p.top.namespace.iter_mut().filter(|item| item.rtindex == place) {
        item.lateral_only = true;
        item.lateral_ok = false;
    }
    transform_from(s, p, others)?;
    Ok(place)
}

pub(super) fn transform_delete(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: DeleteStmt,
) -> SqlResult<Query> {
    let mut query = start(s, p, CmdType::CmdDelete, stmt.with_clause)?;
    let condition = stmt.where_clause.as_ref();
    query.result_relation =
        read_tables(s, p, stmt.relation, stmt.using_clause, condition, ACL_DELETE)?;
    let quals = transform_condition(s, p, stmt.where_clause, ExprKind::Where, "WHERE")?;
    transform_returning(s, p, &mut query, stmt.returning_clause, ExprKind::Returning)?;
    found(p, &mut query, quals);
    assign_query_collations(s, p, &mut query)?;
    // An aggregate of a query around can be here.
    if p.top.has_aggs {
        check_aggregates(s, p, &mut query)?;
    }
    finish(p, &mut query);
    Ok(query)
}

pub(super) fn transform_update(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: UpdateStmt,
) -> SqlResult<Query> {
    let mut query = start(s, p, CmdType::CmdUpdate, stmt.with_clause)?;
    let condition = stmt.where_clause.as_ref();
    query.result_relation =
        read_tables(s, p, stmt.relation, stmt.from_clause, condition, ACL_UPDATE)?;
    let quals = transform_condition(s, p, stmt.where_clause, ExprKind::Where, "WHERE")?;
    transform_returning(s, p, &mut query, stmt.returning_clause, ExprKind::Returning)?;
    query.target_list = columns(transform_update_list(s, p, stmt.target_list)?);
    found(p, &mut query, quals);
    (query.has_aggs, query.has_window_funcs) = (false, false);
    assign_query_collations(s, p, &mut query)?;
    finish(p, &mut query);
    Ok(query)
}

/// The analysis of the `SET` of an `UPDATE`.
pub(super) fn transform_update_list(
    s: &mut Session,
    p: &mut ParseState<'_>,
    written: Vec<Node>,
) -> SqlResult<Vec<TargetEntry>> {
    let mut assignments = Vec::with_capacity(written.len());
    for node in &written {
        let Node::ResTarget(target) = node else {
            return Err(SqlError::internal("a column of SET is not one"));
        };
        assignments.push((target.name.clone(), target.indirection.clone(), target.location));
    }
    let mut list = transform_target_list(s, p, written, ExprKind::UpdateSource)?;
    let relation = p.top.target_relation.clone();
    let relation = relation.ok_or_else(|| SqlError::internal("an UPDATE has no table"))?;
    // The columns that are not of the table go after all of its own.
    p.top.next_resno = p.top.next_resno.max(relation.desc.len() as i32 + 1);
    let target = p.top.target_item.clone().unwrap_or_default();
    let miscounted = || SqlError::internal("UPDATE target count mismatch --- internal error");
    let mut assignments = assignments.into_iter();
    for column in &mut list {
        if column.resjunk {
            column.resno = p.take_resno();
            column.resname = None;
            continue;
        }
        let (name, indirection, location) = assignments.next().ok_or_else(miscounted)?;
        let name = name.unwrap_or_default();
        let Some(number) = column_number(&relation, &name, true) else {
            let message =
                format!("column \"{name}\" of relation \"{}\" does not exist", relation.name);
            let error = p.error(states::UNDEFINED_COLUMN, message, location);
            let is_table = target.names.aliasname.as_deref() == Some(&name);
            return Err(match !indirection.is_empty() && is_table {
                true => {
                    error.hint("SET target columns cannot be qualified with the relation name.")
                }
                false => error,
            });
        };
        update_target(s, p, column, Assignment { name, number, indirection, location })?;
        p.top.permission(target.rtindex)?.updated_cols.insert(column_member(number));
    }
    assignments.next().map_or(Ok(list), |_| Err(miscounted()))
}
