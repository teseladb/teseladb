//! Translated from the parts of optimizer/plan/planner.c of the reference (see NOTICE) about groups: `HAVING`, `GROUP BY`,
//! the aggregates and `DISTINCT`.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::INT8OID;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AggSplit, AggStrategy, LimitOption, Node, Query, SetOperationStmt};

use crate::distributed::{aggregate as parts, partial};
use crate::foreign::{self, UpperExtra};
use crate::info::clause::PathKey;
use crate::info::path::Path;
use crate::info::rel::UpperRel;
use crate::info::target::{PathTarget, entry};
use crate::info::{PathId, Planner, RelId, Relids, RootId};
use crate::path::append::{Parts, append};
use crate::path::group::{Grouping, aggregate, aggregate_part, group, unique};
use crate::path::keys::{
    compare_pathkeys, group_clause, pathkeys_contained_in, pathkeys_for_grouping,
    pathkeys_for_sortclauses, sortgroupref_expr,
};
use crate::path::make;
use crate::path::ordered::ordered;
use crate::plan::group_parts::{ByParts, Groups, make_grouping_rel, ordinary_grouping_paths};
use crate::plan::grouping_sets::{Wanted, choose_order, count_groups, hash_paths, sorted_paths};
use crate::plan::initsplan::ALL_VARS;
use crate::plan::presorted::sort_for_aggregates;
use crate::plan::windows::window_pathkeys;
use crate::prep::agg::{AggCosts, agg_costs, agg_costs_of};
use crate::selfuncs::groups::estimate_num_groups;
use crate::util::clauses::{contain_agg_clause, contain_subplans, contain_volatile_functions};
use crate::util::expr::expr_type;
use crate::util::make::constant;
use crate::util::manip::remove_nulling_relids;
use crate::util::relnode::fetch_upper_rel;
use crate::util::var::pull_var_clauses;
use crate::util::width::set_target_cost_width;

/// Whether the rows of a query are of groups.
pub fn has_grouping(p: &Planner<'_>, root: RootId) -> bool {
    let r = &p.st[root];
    let has_groups = !r.parse.group_clause.is_empty() || !r.parse.grouping_sets.is_empty();
    has_groups || r.parse.has_aggs || r.has_having_qual
}

/// Whether a condition of `HAVING` has to wait for the groups.
pub fn needs_groups(s: &mut Session, qual: &Node) -> SqlResult<bool> {
    Ok(contain_agg_clause(qual)? || contain_volatile_functions(s, qual)? || contain_subplans(qual)?)
}

/// `preprocess_groupclause`: the groups in the order of the `ORDER BY`, as far as it goes.
pub fn preprocess_group_clause(query: &Query) -> SqlResult<Vec<Node>> {
    let groups = &query.group_clause;
    let first: Vec<Node> =
        query.sort_clause.iter().take_while(|c| groups.contains(c)).cloned().collect();
    if first.is_empty() {
        return Ok(groups.clone());
    }
    let mut all = first.clone();
    for clause in groups.iter().filter(|c| !first.contains(c)) {
        if !group_clause(clause)?.sortop.is_valid() {
            return Ok(groups.clone());
        }
        all.push(clause.clone());
    }
    Ok(all)
}

/// `standard_qp_callback`: the orders the rest of the query would like.
pub fn choose_orders(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let tlist = p.st[root].processed_tlist.clone();
    let groups = p.st[root].processed_group_clause.clone();
    if p.st[root].grouping_sets.is_some() {
        choose_order(p, root, &tlist)?;
    } else {
        let (keys, kept) = pathkeys_for_grouping(p, root, &groups, &tlist, true)?;
        p.st[root].processed_group_clause = kept;
        if let Some(keys) = keys {
            p.st[root].num_groupby_pathkeys = keys.len();
            p.st[root].group_pathkeys = keys;
            if p.st[root].num_ordered_aggs > 0 {
                sort_for_aggregates(p, root)?;
            }
        }
    }
    if let Some(mut first) = p.st[root].active_windows.first().cloned() {
        p.st[root].window_pathkeys = window_pathkeys(p, root, &mut first)?;
        p.st[root].active_windows[0] = first;
    }
    let distinct = p.st[root].parse.distinct_clause.clone();
    let (keys, kept) = pathkeys_for_grouping(p, root, &distinct, &tlist, false)?;
    p.st[root].distinct_pathkeys = keys.unwrap_or_default();
    p.st[root].processed_distinct_clause = kept;
    let sort = p.st[root].parse.sort_clause.clone();
    p.st[root].sort_pathkeys = pathkeys_for_sortclauses(p, root, &sort, &tlist)?;
    if let Some(operation) = p.st[root].operation.clone() {
        let mut tlist = std::mem::take(&mut p.st[root].processed_tlist);
        let groups = operation_groups(p, &operation, &mut tlist)?;
        let (keys, _) = pathkeys_for_grouping(p, root, &groups, &tlist, false)?;
        p.st[root].processed_tlist = tlist;
        p.st[root].setop_pathkeys = keys.unwrap_or_default();
    }
    let r = &mut p.st[root];
    r.query_pathkeys = if !r.group_pathkeys.is_empty() {
        r.group_pathkeys.clone()
    } else if !r.window_pathkeys.is_empty() {
        r.window_pathkeys.clone()
    } else if r.distinct_pathkeys.len() > r.sort_pathkeys.len() {
        r.distinct_pathkeys.clone()
    } else if !r.sort_pathkeys.is_empty() {
        r.sort_pathkeys.clone()
    } else {
        r.setop_pathkeys.clone()
    };
    Ok(())
}

/// `generate_setop_child_grouplist`: the columns of a query as those the set operation around it groups by; none if one of
/// them is not of the type of the operation.
fn operation_groups(
    p: &mut Planner<'_>,
    operation: &SetOperationStmt,
    tlist: &mut [Node],
) -> SqlResult<Vec<Node>> {
    let mut groups = Vec::with_capacity(operation.group_clauses.len());
    let mut clauses = operation.group_clauses.iter().zip(&operation.col_types);
    let mut last = tlist.iter().filter_map(entry).map(|e| e.ressortgroupref).max().unwrap_or(0);
    for node in tlist {
        let Node::TargetEntry(column) = node else { continue };
        if column.resjunk {
            continue;
        }
        let few = || SqlError::internal("a set operation with fewer columns than its query");
        let (clause, of) = clauses.next().ok_or_else(few)?;
        let own = column.expr.as_ref().map_or(Ok(Oid::INVALID), |expr| expr_type(p.s, expr))?;
        if *of != Node::OidItem(own) {
            return Ok(Vec::new());
        }
        if column.ressortgroupref == 0 {
            last += 1;
            column.ressortgroupref = last;
        }
        let mut clause = group_clause(clause)?.clone();
        clause.tle_sort_group_ref = column.ressortgroupref;
        groups.push(clause.into());
    }
    Ok(groups)
}

/// `make_group_input_target`: what the groups are made of: the expressions to group by and the columns of the others.
pub fn group_input_target(
    p: &mut Planner<'_>,
    root: RootId,
    last: &PathTarget,
) -> SqlResult<Rc<PathTarget>> {
    let mut input = PathTarget::default();
    let mut others = Vec::new();
    let r = &p.st[root];
    let is_group = |sortref: u32| {
        let mut clauses = r.processed_group_clause.iter().filter_map(|c| group_clause(c).ok());
        sortref != 0 && clauses.any(|c| c.tle_sort_group_ref == sortref)
    };
    // What the sets make null is not null before them.
    let is_apart = r.parse.has_group_rte && !r.parse.grouping_sets.is_empty();
    let group = is_apart.then(|| Relids::singleton(r.group_rtindex as usize));
    let plain = |node: &mut Node| match &group {
        Some(group) => remove_nulling_relids(node, group, &Relids::new()),
        None => Ok(()),
    };
    for (i, expr) in last.exprs.iter().enumerate() {
        let sortref = last.sortgroupref(i);
        if is_group(sortref) {
            let mut expr = expr.clone();
            plain(&mut expr)?;
            input.add(expr, sortref);
        } else {
            others.push(expr.clone());
        }
    }
    others.extend(r.parse.having_qual.clone());
    let mut vars = pull_var_clauses(&others, ALL_VARS)?;
    vars.iter_mut().try_for_each(plain)?;
    input.add_new_all(vars);
    set_target_cost_width(p, root, input)
}

/// `grouping_is_sortable`.
pub fn is_sortable(clauses: &[Node]) -> SqlResult<bool> {
    all_clauses(clauses, |c| c.sortop.is_valid())
}

pub(crate) fn is_hashable(clauses: &[Node]) -> SqlResult<bool> {
    all_clauses(clauses, |c| c.hashable)
}

fn all_clauses(
    clauses: &[Node],
    test: impl Fn(&teseladb_rel_nodes::SortGroupClause) -> bool,
) -> SqlResult<bool> {
    for clause in clauses {
        if !test(group_clause(clause)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `get_sortgrouplist_exprs`.
pub fn exprs_of(clauses: &[Node], tlist: &[Node]) -> SqlResult<Vec<Node>> {
    let expr = |c: &Node| sortgroupref_expr(group_clause(c)?.tle_sort_group_ref, tlist).cloned();
    clauses.iter().map(expr).collect()
}

/// `get_useful_group_keys_orderings`: the orders the groups can come in: that of the query and one that starts as that of the
/// path.
fn group_orders(p: &Planner<'_>, root: RootId, path: PathId) -> Vec<(Vec<PathKey>, Vec<Node>)> {
    let r = &p.st[root];
    let wanted = (r.group_pathkeys.clone(), r.processed_group_clause.clone());
    let given = &p.st[path].pathkeys;
    let count = r.num_groupby_pathkeys;
    let mut orders = vec![wanted.clone()];
    if !p.s.guc.on("enable_group_by_reordering", true)
        || given.is_empty()
        || count == 0
        || !r.parse.grouping_sets.is_empty()
        || pathkeys_contained_in(given, &wanted.0)
    {
        return orders;
    }
    let mut keys = Vec::new();
    let mut clauses = Vec::new();
    for key in given.iter().take(count) {
        let sortref = p.st[key.ec].sortref;
        let clause = wanted.1.iter().find(|c| {
            sortref != 0 && group_clause(c).is_ok_and(|c| c.tle_sort_group_ref == sortref)
        });
        // The keys after those of the groups are of the arguments of the aggregates.
        let is_of_group = wanted.0.iter().take(count).any(|known| known == key);
        let Some(clause) = clause.filter(|_| is_of_group) else { break };
        keys.push(*key);
        clauses.push(clause.clone());
    }
    let found = keys.len();
    let by_parts = p.s.guc.on("enable_incremental_sort", true);
    let rest = wanted.0.iter().filter(|key| !keys.contains(key)).copied();
    keys.extend(rest.collect::<Vec<_>>());
    let rest = wanted.1.iter().filter(|clause| !clauses.contains(clause)).cloned();
    clauses.extend(rest.collect::<Vec<_>>());
    if found > 0
        && (by_parts || found == count)
        && compare_pathkeys(&keys, &wanted.0) != Some(std::cmp::Ordering::Equal)
    {
        orders.push((keys, clauses));
    }
    orders
}

/// `create_grouping_paths`.
pub fn grouping_paths(
    p: &mut Planner<'_>,
    root: RootId,
    input: RelId,
    (target, is_target_safe): (Rc<PathTarget>, bool),
) -> SqlResult<RelId> {
    let costs = agg_costs(p, root)?;
    let query = &p.st[root].parse;
    let having = match query.having_qual.clone() {
        Some(Node::List(quals)) => quals,
        other => other.into_iter().collect(),
    };
    let by_parts = p.s.guc.on("enable_partitionwise_aggregate", false);
    let groups = Groups {
        having,
        tlist: p.st[root].processed_tlist.clone(),
        by_parts: if by_parts && query.grouping_sets.is_empty() {
            ByParts::Whole
        } else {
            ByParts::No
        },
        is_target_safe,
        costs: &costs,
    };
    let rel = make_grouping_rel(p, root, input, target, &groups)?;
    let query = &p.st[root].parse;
    if !query.has_aggs && query.group_clause.is_empty() {
        // `HAVING` alone, or only empty sets: one group for each whatever the rows are.
        let count = query.grouping_sets.len().max(1);
        let target = p.st[rel].reltarget.clone();
        let path = make::group_result(p, root, rel, target, groups.having)?;
        if count == 1 {
            make::offer(p.st, path);
        } else {
            let parts = (0..count).map(|_| p.st.add_path_node(path.clone())).collect();
            let path = append(p, root, rel, Parts::of(parts), Vec::new(), &Relids::new())?;
            make::offer(p.st, path);
        }
    } else {
        ordinary_grouping_paths(p, root, (input, rel), &groups)?;
    }
    make::set_cheapest(p.st, rel)?;
    Ok(rel)
}

pub(super) fn not_implemented(what: &str) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, format!("could not implement {what}"))
        .detail("Some of the datatypes only support hashing, while others only support sorting.")
}

/// `add_paths_to_grouping_rel`. `again` is the relation of the first phase, if there is one.
pub(super) fn add_grouping_paths(
    p: &mut Planner<'_>,
    root: RootId,
    (input, rel): (RelId, RelId),
    again: Option<RelId>,
    extra: &Groups<'_>,
) -> SqlResult<()> {
    let r = &p.st[root];
    let has_groups = !r.parse.group_clause.is_empty();
    let clauses = r.processed_group_clause.clone();
    let has_ordered = r.num_ordered_aggs > 0;
    let cheapest = p.st[input].cheapest_total_path;
    let first = cheapest.ok_or_else(no_path)?;
    let rows = p.st[first].rows;
    let (having, costs) = (&extra.having[..], extra.costs);
    if p.st[root].grouping_sets.is_some() {
        let groups = count_groups(p, root, rows)?;
        let sets = p.st[root].grouping_sets.clone().unwrap_or_default();
        let can_hash = has_groups && !has_ordered && sets.any_hashable;
        let wanted = Wanted { having: having.to_vec(), costs, groups };
        let keys = p.st[root].group_pathkeys.clone();
        if !sets.rollups.is_empty() || is_sortable(&clauses)? {
            for path in p.st[input].pathlist.clone() {
                if let Some(path) = ordered(p, root, rel, (path, cheapest), &keys, -1.0)? {
                    sorted_paths(p, root, rel, path, can_hash, &wanted)?;
                }
            }
        }
        if can_hash {
            hash_paths(p, root, rel, first, &wanted)?;
        }
        return Ok(());
    }
    let groups = group_count(p, root, rows, &extra.tlist)?;
    let split = AggSplit::AggsplitSimple;
    let whole = Phase { split, partial: false, having, costs, groups };
    let final_costs;
    let mut last = None;
    if let Some(again) = again {
        let list = p.st[again].pathlist.clone();
        let best = p.st[again].cheapest_total_path.ok_or_else(no_path)?;
        let groups = group_count(p, root, p.st[best].rows, &extra.tlist)?;
        let split = AggSplit::AggsplitFinalDeserial;
        final_costs = agg_costs_of(p, root, split)?;
        let phase = Phase { split, partial: false, having, costs: &final_costs, groups };
        last = Some((list, best, phase));
    }
    sorted_groups(p, root, rel, (p.st[input].pathlist.clone(), cheapest), &whole)?;
    if let Some((list, best, phase)) = &last {
        sorted_groups(p, root, rel, (list.clone(), Some(*best)), phase)?;
    }
    hashed_groups(p, root, rel, first, &whole)?;
    if let Some((_, best, phase)) = &last {
        hashed_groups(p, root, rel, *best, phase)?;
    }
    // Each partition was grouped by some workers.
    if !p.st[rel].partial_pathlist.is_empty() {
        parts::gather_groups(p, root, rel)?;
    }
    Ok(())
}

fn no_path() -> SqlError {
    SqlError::internal("a relation without a path")
}

/// One of the phases of the groups, or the only one.
pub(crate) struct Phase<'a> {
    /// What it reads and gives.
    pub split: AggSplit,
    /// Whether each worker groups its part of the rows.
    pub partial: bool,
    pub having: &'a [Node],
    pub costs: &'a AggCosts,
    pub groups: f64,
}

/// `get_number_of_groups`, without sets.
pub(crate) fn group_count(
    p: &mut Planner<'_>,
    root: RootId,
    rows: f64,
    tlist: &[Node],
) -> SqlResult<f64> {
    if p.st[root].parse.group_clause.is_empty() {
        return Ok(1.0);
    }
    let exprs = exprs_of(&p.st[root].processed_group_clause, tlist)?;
    estimate_num_groups(p, root, &exprs, rows)
}

/// The groups of rows in order.
pub(crate) fn sorted_groups(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    (paths, cheapest): (Vec<PathId>, Option<PathId>),
    phase: &Phase<'_>,
) -> SqlResult<()> {
    let r = &p.st[root];
    let (has_aggs, has_groups) = (r.parse.has_aggs, !r.parse.group_clause.is_empty());
    if !is_sortable(&r.processed_group_clause)? {
        return Ok(());
    }
    let target = p.st[rel].reltarget.clone();
    let strategy = if has_groups { AggStrategy::AggSorted } else { AggStrategy::AggPlain };
    for path in paths {
        for (keys, clause) in group_orders(p, root, path) {
            let Some(path) = ordered(p, root, rel, (path, cheapest), &keys, -1.0)? else {
                continue;
            };
            let (qual, groups) = (phase.having.to_vec(), phase.groups);
            let grouping = Grouping { strategy, clause, qual, groups };
            let made = if has_aggs {
                let grouping = (grouping, phase.split);
                aggregate_part(p, root, (rel, path), target.clone(), grouping, phase.costs)?
            } else {
                group(p, root, rel, path, grouping)?
            };
            keep(p, made, phase.partial);
        }
    }
    Ok(())
}

/// The groups in a table of hashes.
pub(crate) fn hashed_groups(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    path: PathId,
    phase: &Phase<'_>,
) -> SqlResult<()> {
    let r = &p.st[root];
    let clause = r.processed_group_clause.clone();
    if r.parse.group_clause.is_empty() || r.num_ordered_aggs > 0 || !is_hashable(&clause)? {
        return Ok(());
    }
    let (strategy, target) = (AggStrategy::AggHashed, p.st[rel].reltarget.clone());
    let grouping = Grouping { strategy, clause, qual: phase.having.to_vec(), groups: phase.groups };
    let grouping = (grouping, phase.split);
    let made = aggregate_part(p, root, (rel, path), target, grouping, phase.costs)?;
    keep(p, made, phase.partial);
    Ok(())
}

/// `add_path` or `add_partial_path`.
fn keep(p: &mut Planner<'_>, path: Path, is_partial: bool) {
    if is_partial {
        partial::offer(p.st, path);
    } else {
        make::offer(p.st, path);
    }
}

/// `get_useful_pathkeys_for_distinct`: the order of the query and, if it has all of them, that of the path.
fn distinct_orders(
    p: &Planner<'_>,
    root: RootId,
    wanted: &[PathKey],
    path: PathId,
) -> Vec<Vec<PathKey>> {
    let mut orders = vec![wanted.to_vec()];
    let r = &p.st[root];
    if !p.s.guc.on("enable_distinct_reordering", true) {
        return orders;
    }
    let given = p.st[path].pathkeys.iter();
    let mut useful: Vec<_> = given
        .take_while(|k| {
            wanted.contains(k) && (!r.parse.has_distinct_on || r.distinct_pathkeys.contains(k))
        })
        .cloned()
        .collect();
    let by_parts = p.s.guc.on("enable_incremental_sort", true);
    if useful.is_empty() || (useful.len() < wanted.len() && !by_parts) {
        return orders;
    }
    let rest = wanted.iter().filter(|key| !useful.contains(key)).cloned();
    useful.extend(rest.collect::<Vec<_>>());
    if useful != wanted {
        orders.push(useful);
    }
    orders
}

/// `create_distinct_paths`.
pub fn distinct_paths(p: &mut Planner<'_>, root: RootId, input: RelId) -> SqlResult<RelId> {
    let rel = fetch_upper_rel(p.st, root, UpperRel::Distinct, &Relids::new());
    p.st[rel].pgs_mask = p.st[input].pgs_mask;
    p.st[rel].consider_parallel = p.st[input].consider_parallel;
    distinct_over(p, root, (input, rel))?;
    if let Some(partial) = parts::distinct_in_parts(p, root, input)? {
        distinct_over(p, root, (partial, rel))?;
    }
    if p.st[rel].pathlist.is_empty() {
        return Err(not_implemented("DISTINCT"));
    }
    foreign::upper_paths(p, root, UpperRel::Distinct, (input, rel), &UpperExtra::None)?;
    make::set_cheapest(p.st, rel)?;
    Ok(rel)
}

/// The rows left of so many.
pub(crate) fn distinct_count(p: &mut Planner<'_>, root: RootId, rows: f64) -> SqlResult<f64> {
    let r = &p.st[root];
    let exprs = exprs_of(&r.processed_distinct_clause, &r.processed_tlist)?;
    estimate_num_groups(p, root, &exprs, rows)
}

/// `create_final_distinct_paths`.
fn distinct_over(p: &mut Planner<'_>, root: RootId, (input, rel): (RelId, RelId)) -> SqlResult<()> {
    let cheapest = p.st[input].cheapest_total_path;
    let first = cheapest.ok_or_else(|| SqlError::internal("a relation without a path"))?;
    let mut groups = p.st[first].rows;
    if !has_grouping(p, root) {
        groups = distinct_count(p, root, groups)?;
    }
    if is_sortable(&p.st[root].processed_distinct_clause)? {
        for path in p.st[input].pathlist.clone() {
            distinct_in_order(p, root, rel, (path, cheapest), groups, false)?;
        }
    }
    let may_hash = p.st[rel].pathlist.is_empty()
        || !p.st[root].parse.has_distinct_on && p.s.guc.on("enable_hashagg", true);
    if may_hash && let Some(made) = hashed_distinct(p, root, rel, first, groups)? {
        make::offer(p.st, made);
    }
    Ok(())
}

/// The rows of a `DISTINCT` in a table of hashes, if they have one.
pub(crate) fn hashed_distinct(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    path: PathId,
    groups: f64,
) -> SqlResult<Option<Path>> {
    let clause = p.st[root].processed_distinct_clause.clone();
    if !is_hashable(&clause)? {
        return Ok(None);
    }
    let (strategy, target) = (AggStrategy::AggHashed, p.st[path].target.clone());
    let grouping = Grouping { strategy, clause, qual: Vec::new(), groups };
    aggregate(p, root, rel, path, target, grouping, &AggCosts::default()).map(Some)
}

/// The paths of a `DISTINCT` over one with its rows in order.
pub(crate) fn distinct_in_order(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    (path, cheapest): (PathId, Option<PathId>),
    groups: f64,
    is_partial: bool,
) -> SqlResult<()> {
    let r = &p.st[root];
    let keys = r.distinct_pathkeys.len();
    // The rows of `DISTINCT ON` are the first of each run in the whole order.
    let whole = r.parse.has_distinct_on && keys < r.sort_pathkeys.len();
    let wanted = if whole { r.sort_pathkeys.clone() } else { r.distinct_pathkeys.clone() };
    let limit_tuples = if keys == 0 { 1.0 } else { -1.0 };
    for order in distinct_orders(p, root, &wanted, path) {
        let Some(path) = ordered(p, root, rel, (path, cheapest), &order, limit_tuples)? else {
            continue;
        };
        let made: Path = if keys == 0 {
            // All the rows are the same.
            let one = constant(p.s, INT8OID, -1, Oid::INVALID, Some(1i64.into()))?;
            let clauses = (None, Some(one.into()), LimitOption::LimitOptionCount);
            make::limit(p, rel, path, clauses, 0, 1)
        } else {
            unique(p, rel, path, keys, groups)
        };
        keep(p, made, is_partial);
    }
    Ok(())
}
