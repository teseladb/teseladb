//! Translated from parser/parse_merge.c of the reference (see NOTICE).

use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_DELETE, ACL_INSERT, ACL_SELECT, ACL_UPDATE, CmdType, MergeAction, MergeMatchKind,
    MergeStmt, MergeWhenClause, Node, Query,
};

use super::insert::{target_columns, transform_row};
use super::returning::transform_returning;
use super::update::transform_update_list;
use super::{columns, finish, found, start};
use crate::analyze::clause::{set_target_table, transform_condition, transform_from};
use crate::analyze::collate::assign_query_collations;
use crate::analyze::expr::{needed, transform_expr};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::add_item;
use crate::analyze::state::ParseState;
use crate::analyze::target_list::{check_insert_targets, transform_expression_list};

fn unknown_action() -> SqlError {
    SqlError::internal("unknown action in MERGE WHEN clause")
}

/// The privileges the actions need, after checking that all of them can be reached.
fn check_actions(clauses: &[MergeWhenClause]) -> SqlResult<u64> {
    let mut privileges = 0;
    let mut ended: Vec<MergeMatchKind> = Vec::new();
    for clause in clauses {
        privileges |= match clause.command_type {
            CmdType::CmdInsert => ACL_INSERT,
            CmdType::CmdUpdate => ACL_UPDATE,
            CmdType::CmdDelete => ACL_DELETE,
            CmdType::CmdNothing => ACL_SELECT,
            _ => return Err(unknown_action()),
        };
        if ended.contains(&clause.match_kind) {
            let message = "unreachable WHEN clause specified after unconditional WHEN clause";
            return Err(SqlError::new(states::SYNTAX_ERROR, message));
        }
        if clause.condition.is_none() {
            ended.push(clause.match_kind);
        }
    }
    Ok(privileges)
}

/// Lets the names of an entry be used or not.
fn set_visible(p: &mut ParseState<'_>, rtindex: i32, visible: bool) {
    if let Some(item) = p.top.namespace.iter_mut().find(|item| item.rtindex == rtindex) {
        item.rel_visible = visible;
        item.cols_visible = visible;
    }
}

pub(super) fn transform_merge(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: MergeStmt,
) -> SqlResult<Query> {
    if stmt.with_clause.as_ref().is_some_and(|with| with.recursive) {
        let message = "WITH RECURSIVE is not supported for MERGE statement";
        return Err(SqlError::new(states::SYNTAX_ERROR, message));
    }
    let mut query = start(s, p, CmdType::CmdMerge, stmt.with_clause)?;
    let mut clauses = Vec::with_capacity(stmt.merge_when_clauses.len());
    for clause in stmt.merge_when_clauses {
        let Node::MergeWhenClause(clause) = clause else { return Err(unknown_action()) };
        clauses.push(*clause);
    }
    let privileges = check_actions(&clauses)?;
    let relation = stmt.relation.ok_or_else(|| SqlError::internal("a MERGE has no table"))?;
    let target = set_target_table(s, p, &relation, relation.inh, false, privileges)?;
    query.result_relation = target;
    query.merge_target_relation = target;
    if let Some(relation) = &p.top.target_relation
        && !matches!(
            relation.kind,
            pg_class::RELKIND_RELATION
                | pg_class::RELKIND_PARTITIONED_TABLE
                | pg_class::RELKIND_VIEW
        )
    {
        let message = format!("cannot execute MERGE on relation \"{}\"", relation.name);
        let error = SqlError::new(states::FEATURE_NOT_SUPPORTED, message);
        return Err(error.detail(relkind_not_supported(relation.kind)));
    }
    transform_from(s, p, vec![needed(stmt.source_relation)?])?;
    let source = p.top.rtable.len() as i32;
    let item = p.top.target_item.clone().unwrap_or_default();
    let name = item.names.aliasname.as_deref().unwrap_or_default();
    let is_same = |i: &crate::analyze::state::NsItem| i.names.aliasname.as_deref() == Some(name);
    if p.top.namespace.iter().find(|i| i.rtindex == source).is_some_and(is_same) {
        let message = format!("name \"{name}\" specified more than once");
        let error = SqlError::new(states::DUPLICATE_ALIAS, message);
        return Err(error.detail("The name is used both as MERGE target table and data source."));
    }
    add_item(p, &item, false, true, true);
    let condition = needed(stmt.join_condition)?;
    query.merge_join_condition = Some(transform_expr(s, p, condition, ExprKind::JoinOn)?);
    let kind = ExprKind::MergeReturning;
    transform_returning(s, p, &mut query, stmt.returning_clause, kind)?;
    for clause in clauses {
        // A row without a match in one of the tables cannot use its columns.
        let kind = clause.match_kind;
        set_visible(p, target, kind != MergeMatchKind::MergeWhenNotMatchedByTarget);
        set_visible(p, source, kind != MergeMatchKind::MergeWhenNotMatchedBySource);
        let action = transform_action(s, p, clause)?;
        query.merge_action_list.push(action.into());
    }
    found(p, &mut query, None);
    (query.has_aggs, query.has_window_funcs, query.has_target_sr_fs) = (false, false, false);
    assign_query_collations(s, p, &mut query)?;
    finish(p, &mut query);
    Ok(query)
}

fn transform_action(
    s: &mut Session,
    p: &mut ParseState<'_>,
    clause: MergeWhenClause,
) -> SqlResult<MergeAction> {
    let mut action = MergeAction {
        match_kind: clause.match_kind,
        command_type: clause.command_type,
        qual: transform_condition(s, p, clause.condition, ExprKind::MergeWhen, "WHEN")?,
        ..MergeAction::default()
    };
    match action.command_type {
        CmdType::CmdInsert => {
            let written = !clause.target_list.is_empty();
            let targets = check_insert_targets(p, clause.target_list)?;
            action.override_ = clause.override_;
            let mut exprs = Vec::new();
            if !clause.values.is_empty() {
                let kind = ExprKind::ValuesSingle;
                exprs = transform_expression_list(s, p, clause.values, kind, true)?;
                exprs = transform_row(s, p, exprs, written, &targets, false)?;
            }
            action.target_list = columns(target_columns(p, exprs, &targets)?);
        }
        CmdType::CmdUpdate => {
            action.target_list = columns(transform_update_list(s, p, clause.target_list)?);
        }
        CmdType::CmdDelete | CmdType::CmdNothing => {}
        _ => return Err(unknown_action()),
    }
    Ok(action)
}
