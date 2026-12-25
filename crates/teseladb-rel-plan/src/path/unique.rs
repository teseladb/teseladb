//! Translated from the parts of optimizer/plan/analyzejoins.c, optimizer/path/indxpath.c and optimizer/plan/planner.c of the
//! reference (see NOTICE) about the relations without equal rows: how to know it and how to take the others out.

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::{
    collations_agree_on_equality, equality_ops_are_compatible, get_equality_op_for_ordering_op,
    get_ordering_op_for_equality_op,
};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    AggStrategy, JoinType, Node, Query, RTEKind, SortGroupClause, TargetEntry,
};
use teseladb_rel_parse::analyze::agg::expand_grouping_sets;

use super::cost_join::is_outer_join;
use super::group::{Grouping, aggregate, unique};
use super::index_match::match_operand;
use super::keys::{group_clause, pathkeys_count_contained_in, pathkeys_for_sortclauses};
use super::make::{incremental_sort, offer, set_cheapest, sort};
use crate::distributed::gather::{generate_useful, projection};
use crate::distributed::partial::{self, is_safe};
use crate::info::clause::{PathKey, SpecialJoinInfo};
use crate::info::rel::{IndexOptInfo, RelKind, RelOptInfo, UniqueRelInfo};
use crate::info::target::{PathTarget, entry, make_entry};
use crate::info::{Planner, RelId, Relids, RinfoId, RootId};
use crate::plan::deconstruct::two_args;
use crate::prep::agg::AggCosts;
use crate::selfuncs::groups::estimate_num_groups;
use crate::util::appendinfo::adjust_attrs_multilevel;
use crate::util::expr::expr_collation;
use crate::util::opfamily::compatible_hash_operators;
use crate::util::restrict::sides_match;
use crate::util::width::set_target_cost_width;

/// `rel_supports_distinctness`: whether it is worth looking.
pub fn supports_distinctness(p: &Planner<'_>, root: RootId, rel: RelId) -> SqlResult<bool> {
    let r = &p.st[rel];
    if r.kind != RelKind::Base {
        return Ok(false);
    }
    Ok(match r.rtekind {
        RTEKind::RteRelation => {
            r.indexlist.iter().any(|i| i.unique && i.immediate && i.indpred.is_empty())
        }
        RTEKind::RteSubquery => {
            let subquery = p.st[root].rte(r.relid)?.subquery.as_deref();
            subquery.is_some_and(query_supports_distinctness)
        }
        _ => false,
    })
}

/// `query_supports_distinctness`.
fn query_supports_distinctness(query: &Query) -> bool {
    if query.has_target_sr_fs && (query.distinct_clause.is_empty() || query.has_distinct_on) {
        return false;
    }
    !query.distinct_clause.is_empty()
        || !query.group_clause.is_empty()
        || !query.grouping_sets.is_empty()
        || query.has_aggs
        || query.having_qual.is_some()
        || query.set_operations.is_some()
}

/// A column of a subquery that is compared, with what operator and collation: `DistinctColInfo`.
struct ComparedColumn {
    column: i16,
    operator: Oid,
    collation: Oid,
}

/// `rel_is_distinct_for`: whether a relation has at most one row for each value these conditions compare it with. It gives
/// the conditions of the relation alone that were needed for it.
pub fn is_distinct_for(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    clauses: &[RinfoId],
) -> SqlResult<Option<Vec<RinfoId>>> {
    if p.st[rel].kind != RelKind::Base {
        return Ok(None);
    }
    match p.st[rel].rtekind {
        RTEKind::RteRelation => Ok(unique_index_for(p, rel, clauses)?.map(|(_, own)| own)),
        RTEKind::RteSubquery => {
            let relid = p.st[rel].relid;
            let mut columns = Vec::new();
            for rinfo in clauses {
                let r = &p.st[*rinfo];
                let Some((op, left, right)) = two_args(&r.clause) else { continue };
                let mut side = if r.outer_is_left { right } else { left };
                if let Node::RelabelType(e) = side {
                    side = e.arg.as_ref().unwrap_or(side);
                }
                if let Node::Var(v) = side
                    && v.varno == relid
                    && v.varlevelsup == 0
                {
                    let (operator, collation) = (op.opno, op.inputcollid);
                    columns.push(ComparedColumn { column: v.varattno, operator, collation });
                }
            }
            let query = p.st[root].rte(relid)?.subquery.clone();
            let Some(query) = query else { return Ok(None) };
            Ok(query_is_distinct_for(p, &query, &columns)?.then(Vec::new))
        }
        _ => Ok(None),
    }
}

/// Whether each clause is of a column that is compared by an operator that agrees with it.
fn all_compared<'a>(
    p: &mut Planner<'_>,
    pairs: impl Iterator<Item = (&'a TargetEntry, Oid)>,
    columns: &[ComparedColumn],
) -> SqlResult<bool> {
    for (tle, eqop) in pairs {
        let Some(of) = columns.iter().find(|c| c.column == tle.resno) else { return Ok(false) };
        let collation = tle.expr.as_ref().map_or(Ok(Oid::INVALID), expr_collation)?;
        if !equality_ops_are_compatible(p.s, of.operator, eqop)?
            || !collations_agree_on_equality(p.s, of.collation, collation)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `query_is_distinct_for`: whether a query gives at most one row for each value of some of its columns.
fn query_is_distinct_for(
    p: &mut Planner<'_>,
    query: &Query,
    columns: &[ComparedColumn],
) -> SqlResult<bool> {
    let of = |clauses: &[Node]| -> SqlResult<Vec<(TargetEntry, Oid)>> {
        let entries = || query.target_list.iter().filter_map(entry);
        let one = |node| {
            let clause = group_clause(node)?;
            let tle = entries().find(|e| e.ressortgroupref == clause.tle_sort_group_ref);
            let missing = "ORDER/GROUP BY expression not found in targetlist";
            Ok((tle.cloned().ok_or_else(|| SqlError::internal(missing))?, clause.eqop))
        };
        clauses.iter().map(one).collect()
    };
    if !query.distinct_clause.is_empty() && !(query.has_target_sr_fs && query.has_distinct_on) {
        let pairs = of(&query.distinct_clause)?;
        if all_compared(p, pairs.iter().map(|(tle, op)| (tle, *op)), columns)? {
            return Ok(true);
        }
    }
    // What gives several rows for one does it after grouping.
    if query.has_target_sr_fs {
        return Ok(false);
    }
    if !query.grouping_sets.is_empty() {
        // They have no columns, so there is a row for each set: one if there is only one, or if equal ones count once.
        return Ok(query.group_clause.is_empty()
            && (query.group_distinct
                || expand_grouping_sets(&query.grouping_sets, false, None)?
                    .is_some_and(|sets| sets.len() == 1)));
    }
    if !query.group_clause.is_empty() {
        let pairs = of(&query.group_clause)?;
        if all_compared(p, pairs.iter().map(|(tle, op)| (tle, *op)), columns)? {
            return Ok(true);
        }
    } else if query.has_aggs || query.having_qual.is_some() {
        return Ok(true);
    }
    if let Some(Node::SetOperationStmt(top)) = &query.set_operations
        && !top.all
    {
        let entries = query.target_list.iter().filter_map(entry).filter(|e| !e.resjunk);
        let ops: SqlResult<Vec<Oid>> =
            top.group_clauses.iter().map(|c| group_clause(c).map(|c| c.eqop)).collect();
        return all_compared(p, entries.zip(ops?), columns);
    }
    Ok(false)
}

/// `relation_has_unique_index_for`: the unique index that has all its columns compared, if there is one, with the conditions
/// of the relation alone among those.
pub(crate) fn unique_index_for(
    p: &mut Planner<'_>,
    rel: RelId,
    clauses: &[RinfoId],
) -> SqlResult<Option<(Rc<IndexOptInfo>, Vec<RinfoId>)>> {
    if p.st[rel].indexlist.is_empty() {
        return Ok(None);
    }
    let mut clauses = clauses.to_vec();
    for rinfo in p.st[rel].baserestrictinfo.clone() {
        let r = &mut p.st[rinfo];
        // A column equal to one value.
        if r.mergeopfamilies.is_empty() {
            continue;
        }
        if r.left_relids.is_empty() {
            r.outer_is_left = true;
        } else if r.right_relids.is_empty() {
            r.outer_is_left = false;
        } else {
            continue;
        }
        clauses.push(rinfo);
    }
    if clauses.is_empty() {
        return Ok(None);
    }
    for index in p.st[rel].indexlist.clone() {
        if !index.unique || !index.immediate || !index.indpred.is_empty() {
            continue;
        }
        let mut own = Vec::new();
        let mut columns = 0;
        for column in 0..index.nkeycolumns {
            let mut found = None;
            for rinfo in clauses.iter().copied() {
                let r = &p.st[rinfo];
                if !r.mergeopfamilies.contains(&index.opfamily[column]) {
                    continue;
                }
                let Some((op, left, right)) = two_args(&r.clause) else { continue };
                let side = if r.outer_is_left { right } else { left };
                let matches = match_operand(p.st, rel, side, column, &index)?;
                let (of_index, collation) = (index.indexcollations[column], op.inputcollid);
                if matches && collations_agree_on_equality(p.s, of_index, collation)? {
                    found = Some(rinfo);
                    break;
                }
            }
            let Some(rinfo) = found else { break };
            if p.st[rinfo].clause_relids.single().is_some() {
                own.push(rinfo);
            }
            columns += 1;
        }
        if columns == index.nkeycolumns {
            return Ok(Some((index, own)));
        }
    }
    Ok(None)
}

/// `innerrel_is_unique`: whether every row of one side of a join finds at most one of the other.
pub fn is_inner_unique(
    p: &mut Planner<'_>,
    root: RootId,
    (joinrelids, outerrelids): (&Relids, &Relids),
    inner: RelId,
    jointype: JoinType,
    restrictlist: &[RinfoId],
    force_cache: bool,
) -> SqlResult<bool> {
    if restrictlist.is_empty() || !supports_distinctness(p, root, inner)? {
        return Ok(false);
    }
    let r = &p.st[inner];
    if r.unique_for_rels.iter().any(|u| u.outerrelids.is_subset(outerrelids)) {
        return Ok(true);
    }
    if r.non_unique_for_rels.iter().any(|n| outerrelids.is_subset(n)) {
        return Ok(false);
    }
    let found =
        inner_unique_for(p, root, (joinrelids, outerrelids), inner, jointype, restrictlist)?;
    if found.is_some() {
        p.st[inner].unique_for_rels.push(UniqueRelInfo {
            outerrelids: outerrelids.clone(),
            self_join: false,
            extra_clauses: Vec::new(),
        });
    } else if force_cache {
        // While the joins are looked for, a side is not asked twice for the same.
        p.st[inner].non_unique_for_rels.push(outerrelids.clone());
    }
    Ok(found.is_some())
}

/// `is_innerrel_unique_for`.
pub fn inner_unique_for(
    p: &mut Planner<'_>,
    root: RootId,
    (joinrelids, outerrelids): (&Relids, &Relids),
    inner: RelId,
    jointype: JoinType,
    restrictlist: &[RinfoId],
) -> SqlResult<Option<Vec<RinfoId>>> {
    let inner_relids = p.st[inner].relids.clone();
    let mut clauses = Vec::new();
    for rinfo in restrictlist.iter().copied() {
        let r = &mut p.st[rinfo];
        if (is_outer_join(jointype) && r.is_pushed_down_in(joinrelids))
            || !r.can_join
            || r.mergeopfamilies.is_empty()
            || !sides_match(r, outerrelids, &inner_relids)
        {
            continue;
        }
        clauses.push(rinfo);
    }
    is_distinct_for(p, root, inner, &clauses)
}

/// `create_unique_paths`: the relation of the right side of a semijoin without its equal rows, if they can be taken out.
pub fn create_unique_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    sj: &SpecialJoinInfo,
) -> SqlResult<Option<RelId>> {
    if p.st[rel].unique_rel.is_some() {
        return Ok(p.st[rel].unique_rel);
    }
    if !(sj.semi_can_btree || sj.semi_can_hash) {
        return Ok(None);
    }
    let (target, keys, groups) = if let Some(top) = p.st[rel].top_parent {
        // The same columns as those of the whole table.
        let Some(of) = p.st[top].unique_rel else { return Ok(None) };
        let mut target = (*p.st[of].reltarget).clone();
        for expr in &mut target.exprs {
            adjust_attrs_multilevel(p, root, expr, rel, top)?;
        }
        let of = &p.st[top];
        (Rc::new(target), of.unique_pathkeys.clone(), of.unique_groupclause.clone())
    } else {
        let Some(Columns { tlist, keys, groups }) = unique_columns(p, root, rel, sj)? else {
            return Ok(None);
        };
        (set_target_cost_width(p, root, PathTarget::from_tlist(&tlist))?, keys, groups)
    };
    let copy = RelOptInfo {
        reltarget: target,
        pathlist: Vec::new(),
        ppilist: Vec::new(),
        partial_pathlist: Vec::new(),
        cheapest_startup_path: None,
        cheapest_total_path: None,
        cheapest_parameterized_paths: Vec::new(),
        ..p.st[rel].clone()
    };
    let made = p.st.add_rel(copy.clone());
    add_paths(p, root, (rel, made), (&keys, &groups), sj, false)?;
    // `create_partial_unique_paths`: each worker takes out those of its part, and then those of several of them go.
    let divides = p.st[rel].consider_parallel && !p.st[rel].partial_pathlist.is_empty();
    if divides && is_safe(p, root, &copy.reltarget.exprs)? {
        let partial = p.st.add_rel(copy);
        add_paths(p, root, (rel, partial), (&keys, &groups), sj, true)?;
        if !p.st[partial].partial_pathlist.is_empty() {
            generate_useful(p, root, partial, true)?;
            set_cheapest(p.st, partial)?;
            add_paths(p, root, (partial, made), (&keys, &groups), sj, false)?;
        }
    }
    set_cheapest(p.st, made)?;
    let r = &mut p.st[rel];
    (r.unique_rel, r.unique_pathkeys, r.unique_groupclause) = (Some(made), keys, groups);
    Ok(Some(made))
}

/// How equal rows are found: by an order or by groups of a table of hashes.
struct Columns {
    tlist: Vec<Node>,
    keys: Vec<PathKey>,
    groups: Vec<Node>,
}

fn unique_columns(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    sj: &SpecialJoinInfo,
) -> SqlResult<Option<Columns>> {
    let mut tlist = p.st[rel].reltarget.to_tlist();
    let (mut sorts, mut groups, mut keys) = (Vec::new(), Vec::new(), Vec::new());
    for (expr, op) in sj.semi_rhs_exprs.iter().zip(sj.semi_operators.iter().copied()) {
        let same = |node: &Node| entry(node).and_then(|e| e.expr.as_ref()) == Some(expr);
        let known = tlist.iter().position(same);
        let at = known.unwrap_or(tlist.len());
        if known.is_none() {
            tlist.push(make_entry(expr.clone(), at + 1, None, false).into());
        }
        let sortop = get_ordering_op_for_equality_op(p.s, op, false)?;
        if sortop.is_valid() {
            let (eqop, _) = get_equality_op_for_ordering_op(p.s, sortop)?;
            if !eqop.is_valid() {
                return Err(SqlError::internal(format!(
                    "could not find equality operator for ordering operator {sortop}"
                )));
            }
            let tle_sort_group_ref = assign_sortref(&mut tlist, at);
            let clause =
                SortGroupClause { tle_sort_group_ref, eqop, sortop, ..SortGroupClause::default() };
            sorts.push(clause.into());
            keys = pathkeys_for_sortclauses(p, root, &sorts, &tlist)?;
            if keys.len() != sorts.len() {
                // It is a constant or equal to one before, so it adds nothing.
                sorts.pop();
                if known.is_none() {
                    tlist.pop();
                }
                continue;
            }
        } else if sj.semi_can_btree {
            return Err(SqlError::internal(format!(
                "could not find ordering operator for equality operator {op}"
            )));
        }
        if sj.semi_can_hash {
            let (_, eqop) = compatible_hash_operators(p.s, op)?.ok_or_else(|| {
                SqlError::internal(format!(
                    "could not find compatible hash operator for operator {op}"
                ))
            })?;
            let tle_sort_group_ref = assign_sortref(&mut tlist, at);
            let clause = SortGroupClause {
                tle_sort_group_ref,
                eqop,
                sortop,
                hashable: true,
                ..SortGroupClause::default()
            };
            groups.push(clause.into());
        }
    }
    if !sj.semi_can_btree {
        keys.clear();
    }
    if keys.is_empty() && groups.is_empty() {
        return Ok(None);
    }
    Ok(Some(Columns { tlist, keys, groups }))
}

/// `assignSortGroupRef`.
fn assign_sortref(tlist: &mut [Node], at: usize) -> u32 {
    let most = tlist.iter().filter_map(entry).map(|e| e.ressortgroupref).max().unwrap_or(0);
    match &mut tlist[at] {
        Node::TargetEntry(e) => {
            if e.ressortgroupref == 0 {
                e.ressortgroupref = most + 1;
            }
            e.ressortgroupref
        }
        _ => 0,
    }
}

/// `create_final_unique_paths`, or the same over the paths of a part of the rows.
fn add_paths(
    p: &mut Planner<'_>,
    root: RootId,
    (rel, made): (RelId, RelId),
    (keys, groups): (&[PathKey], &[Node]),
    sj: &SpecialJoinInfo,
    is_partial: bool,
) -> SqlResult<()> {
    let r = &p.st[rel];
    let (list, cheapest) = if is_partial {
        (r.partial_pathlist.clone(), r.partial_pathlist.first().copied())
    } else {
        (r.pathlist.clone(), r.cheapest_total_path)
    };
    let keep = if is_partial { partial::offer } else { offer };
    let Some(cheapest) = cheapest else {
        return Err(SqlError::internal("a relation without its best path"));
    };
    let target: Rc<PathTarget> = p.st[made].reltarget.clone();
    let rows = estimate_num_groups(p, root, &sj.semi_rhs_exprs, p.st[cheapest].rows)?;
    p.st[made].rows = rows;
    if sj.semi_can_btree {
        let by_parts = p.s.guc.on("enable_incremental_sort", true);
        for input in list {
            let path = &p.st[input];
            if path.param_info.is_some() && input != cheapest {
                continue;
            }
            let presorted = pathkeys_count_contained_in(keys, &path.pathkeys);
            let sorted = presorted == keys.len();
            if !sorted && input != cheapest && (presorted == 0 || !by_parts) {
                continue;
            }
            let mut id = projection(p, root, made, input, target.clone())?;
            if !sorted {
                let path = if presorted == 0 || !by_parts {
                    sort(p, made, id, keys.to_vec(), -1.0)
                } else {
                    incremental_sort(p, root, made, id, (keys.to_vec(), presorted), -1.0)?
                };
                id = p.st.add_path_node(path);
            }
            let path = unique(p, made, id, keys.len(), rows);
            keep(p.st, path);
        }
    }
    if sj.semi_can_hash {
        let id = projection(p, root, made, cheapest, target)?;
        let target = p.st[cheapest].target.clone();
        let grouping = Grouping {
            strategy: AggStrategy::AggHashed,
            clause: groups.to_vec(),
            qual: Vec::new(),
            groups: rows,
        };
        let path = aggregate(p, root, made, id, target, grouping, &AggCosts::default())?;
        keep(p.st, path);
    }
    Ok(())
}
