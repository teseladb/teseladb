//! Translated from parseCheckAggregates of parser/parse_agg.c, flatten_join_alias_for_parser of optimizer/util/var.c and
//! check_functional_grouping of catalog/pg_constraint.c of the reference (see NOTICE): the columns of a query with groups
//! are those it is grouped by, or are inside an aggregate.

use teseladb_rel_catalog::relcache::constraints;
use teseladb_rel_core::ids::pg_constraint;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    Node, Query, RTEKind, RangeTblEntry, RowExpr, TargetEntry, Visit, list_location,
};

use super::sets::expand_grouping_sets;
use super::substitute::{Groups, Substitute, finalize_grouping};
use crate::analyze::relation::add_group;
use crate::analyze::state::ParseState;
use crate::analyze::walk::{Step, change, locate_agg_of_level};
use crate::rewrite::increment_levels;

/// The most grouping sets of a query.
const MAX_GROUPING_SETS: usize = 4096;

/// Puts in the place of the columns of the joins of a query what they are of. `level` says how many queries are between the
/// expression and the one with the joins.
pub(super) fn flatten_joins(
    rtable: &[RangeTblEntry],
    tree: &mut impl Visit,
    level: u32,
) -> SqlResult<()> {
    let mut error = None;
    change(tree, &mut |node, inner| {
        let up = level + inner;
        let var = match node {
            Node::Var(var) if var.varlevelsup == up => var,
            Node::Var(_) => return Step::Over,
            // Those of the queries inside it are left as they are.
            Node::RangeTblEntry(e) if inner > 0 && e.rtekind == RTEKind::RteJoin => {
                return Step::Over;
            }
            _ => return Step::Into,
        };
        let entry = usize::try_from(var.varno - 1).ok().and_then(|n| rtable.get(n));
        let Some(entry) = entry.filter(|e| e.rtekind == RTEKind::RteJoin) else {
            return Step::Over;
        };
        let location = var.location;
        let mut expand = |column: &Node| {
            let mut column = column.clone();
            if up != 0
                && let Err(e) = increment_levels(&mut column, up, 0)
            {
                error = Some(e);
            }
            if let Node::Var(var) = &mut column {
                var.location = location;
            }
            // A side of the join can be another.
            if let Err(e) = flatten_joins(rtable, &mut column, up) {
                error = Some(e);
            }
            column
        };
        let made = if var.varattno == 0 {
            if !var.varnullingrels.is_empty() {
                return Step::Over;
            }
            let names = entry.eref.iter().flat_map(|a| &a.colnames);
            let columns = entry.joinaliasvars.iter().zip(names);
            let columns = columns.filter(|(column, _)| !matches!(column, Node::Null));
            let (args, colnames) = columns.map(|(c, name)| (expand(c), name.clone())).unzip();
            let row_format = teseladb_rel_nodes::CoercionForm::CoerceImplicitCast;
            RowExpr { args, row_typeid: var.vartype, row_format, colnames, location }.into()
        } else {
            match entry.joinaliasvars.get(var.varattno as usize - 1) {
                Some(column) => expand(column),
                None => {
                    error = Some(SqlError::internal("a join lacks a column"));
                    return Step::Stop;
                }
            }
        };
        *node = made;
        if error.is_some() { Step::Stop } else { Step::Over }
    });
    error.map_or(Ok(()), Err)
}

/// The primary key that makes all the columns of a table depend on those grouped by.
pub(super) fn functional_key(
    s: &mut Session,
    relation: Oid,
    varno: i32,
    grouped: &[Node],
) -> SqlResult<Option<Oid>> {
    let keys = constraints(s, relation)?;
    let primary = keys.iter().find(|c| c.contype == pg_constraint::CONSTRAINT_PRIMARY);
    let Some(key) = primary.filter(|c| !c.condeferrable) else {
        return Ok(None);
    };
    let has = |number: i16| {
        let is = |n: &Node| matches!(n, Node::Var(v) if v.varno == varno && v.varlevelsup == 0 && v.varattno == number);
        grouped.iter().any(is)
    };
    let columns = key.conkey.as_deref().unwrap_or_default();
    Ok((!columns.is_empty() && columns.iter().all(|n| has(*n))).then_some(key.oid))
}

/// The sets of columns all the rows of a query are grouped by.
fn common_columns(p: &ParseState<'_>, query: &mut Query) -> SqlResult<Vec<i32>> {
    let limit = Some(MAX_GROUPING_SETS);
    let Some(sets) = expand_grouping_sets(&query.grouping_sets, query.group_distinct, limit)?
    else {
        let written =
            if query.group_clause.is_empty() { &query.grouping_sets } else { &query.group_clause };
        let message = format!("too many grouping sets present (maximum {MAX_GROUPING_SETS})");
        return Err(p.error(states::STATEMENT_TOO_COMPLEX, message, list_location(written)));
    };
    let mut common = sets.first().cloned().unwrap_or_default();
    for set in sets.iter().skip(1) {
        common.retain(|n| set.contains(n));
    }
    // One set is the same as no sets.
    if sets.len() == 1 && !query.group_clause.is_empty() {
        query.grouping_sets.clear();
    }
    Ok(common)
}

/// Checks the columns of a query with aggregates or groups, and makes those it is grouped by come from their own entry.
/// The range table is still in the state.
pub fn check_aggregates(
    s: &mut Session,
    p: &mut ParseState<'_>,
    query: &mut Query,
) -> SqlResult<()> {
    let common =
        if query.grouping_sets.is_empty() { Vec::new() } else { common_columns(p, query)? };
    let has_joins = p.top.rtable.iter().any(|e| e.rtekind == RTEKind::RteJoin);
    let has_self = p.top.rtable.iter().any(|e| e.rtekind == RTEKind::RteCte && e.self_reference);
    let mut columns: Vec<TargetEntry> = Vec::new();
    for clause in &query.group_clause {
        let Node::SortGroupClause(clause) = clause else { continue };
        let found = query.target_list.iter().find_map(|n| match n {
            Node::TargetEntry(c) if c.ressortgroupref == clause.tle_sort_group_ref => Some(c),
            _ => None,
        });
        columns.push(found.map(|c| (**c).clone()).ok_or_else(|| {
            SqlError::internal("ORDER/GROUP BY expression not found in targetlist")
        })?);
    }
    if !columns.is_empty() {
        p.top.grouping_item = Some(add_group(s, p, &columns)?);
        query.has_group_rte = true;
    }
    let rtable = if has_joins { p.top.rtable.clone() } else { Vec::new() };
    if has_joins {
        for column in &mut columns {
            flatten_joins(&rtable, &mut column.expr, 0)?;
        }
    }
    let is_var = |c: &TargetEntry| matches!(c.expr, Some(Node::Var(_)));
    let always = |c: &&TargetEntry| {
        is_var(c)
            && (query.grouping_sets.is_empty() || common.contains(&(c.ressortgroupref as i32)))
    };
    let groups = Groups {
        common_vars: columns.iter().filter(always).filter_map(|c| c.expr.clone()).collect(),
        has_expressions: !columns.iter().all(is_var),
        has_sets: !query.grouping_sets.is_empty(),
        columns,
        common,
        rtable,
    };
    let mut substitute = Substitute::new(&groups);
    finalize_grouping(p, &groups, &mut query.target_list)?;
    if has_joins {
        flatten_joins(&groups.rtable, &mut query.target_list, 0)?;
    }
    substitute.run(s, p, &mut query.target_list)?;
    finalize_grouping(p, &groups, &mut query.having_qual)?;
    if has_joins {
        flatten_joins(&groups.rtable, &mut query.having_qual, 0)?;
    }
    substitute.run(s, p, &mut query.having_qual)?;
    query.constraint_deps.extend(substitute.keys.into_iter().map(Node::OidItem));
    if p.top.has_aggs && has_self {
        let message = "aggregate functions are not allowed in a recursive query's recursive term";
        let mut location = locate_agg_of_level(&query.target_list, 0);
        if location < 0 {
            location = locate_agg_of_level(&query.having_qual, 0);
        }
        return Err(p.error(states::INVALID_RECURSION, message, location));
    }
    Ok(())
}
