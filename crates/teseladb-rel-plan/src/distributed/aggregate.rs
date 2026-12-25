//! Translated from the parts of optimizer/plan/planner.c of the reference (see NOTICE) about grouping in two phases: each worker
//! groups its part of the rows, and what they give is grouped again.

use std::rc::Rc;

use teseladb_rel_core::SqlResult;
use teseladb_rel_core::ids::pg_type::{BYTEAOID, INTERNALOID};
use teseladb_rel_nodes::{AggSplit, Aggref, Node};

use super::gather::{apply_projection, gather_merge, generate_useful};
use super::partial::offer;
use super::remote;
use super::workers::gather_rows;
use crate::foreign::{self, UpperExtra};
use crate::info::clause::PathKey;
use crate::info::rel::UpperRel;
use crate::info::target::{PathTarget, make_entry};
use crate::info::{PathId, Planner, RelId, Relids, RootId};
use crate::path::all::is_dummy;
use crate::path::keys::group_clause;
use crate::path::make;
use crate::path::ordered::ordered;
use crate::plan::group_parts::{ByParts, Groups};
use crate::plan::grouping::{
    Phase, distinct_count, distinct_in_order, group_count, hashed_distinct, hashed_groups,
    is_sortable, sorted_groups,
};
use crate::prep::agg::agg_costs_of;
use crate::util::relnode::fetch_upper_rel;
use crate::util::var::{Pull, PullFlags, pull_var_clauses};
use crate::util::walk::{Mutate, mutate_children};
use crate::util::width::set_target_cost_width;

/// `can_partial_agg`: whether the groups can be worked out in two phases.
pub(crate) fn has_phases(p: &Planner<'_>, root: RootId) -> bool {
    let r = &p.st[root];
    (r.parse.has_aggs || !r.parse.group_clause.is_empty())
        && r.parse.grouping_sets.is_empty()
        && !r.has_non_partial_aggs
        && !r.has_non_serial_aggs
}

/// `mark_partial_aggref`.
pub(crate) fn mark_partial(aggref: &mut Aggref, split: AggSplit) {
    aggref.aggsplit = split;
    if split == AggSplit::AggsplitInitialSerial {
        aggref.aggtype =
            if aggref.aggtranstype == INTERNALOID { BYTEAOID } else { aggref.aggtranstype };
    }
}

/// `make_partial_grouping_target`: the columns of the groups and the state of each aggregate.
fn partial_target(
    p: &mut Planner<'_>,
    root: RootId,
    of: &PathTarget,
    having: &[Node],
) -> SqlResult<Rc<PathTarget>> {
    let mut target = PathTarget::default();
    let mut others = Vec::new();
    let clauses = p.st[root].processed_group_clause.clone();
    for (i, expr) in of.exprs.iter().enumerate() {
        let sortref = of.sortgroupref(i);
        let mut groups = clauses.iter().filter_map(|c| group_clause(c).ok());
        if sortref != 0 && groups.any(|c| c.tle_sort_group_ref == sortref) {
            target.add(expr.clone(), sortref);
        } else {
            others.push(expr.clone());
        }
    }
    others.extend(having.iter().cloned());
    let flags = PullFlags {
        aggregates: Pull::Include,
        windows: Pull::Recurse,
        placeholders: Pull::Include,
    };
    target.add_new_all(pull_var_clauses(&others, flags)?);
    for expr in &mut target.exprs {
        if let Node::Aggref(aggref) = expr {
            mark_partial(aggref, AggSplit::AggsplitInitialSerial);
        }
    }
    set_target_cost_width(p, root, target)
}

/// `create_partial_grouping_paths`: the first phase, with the rows of each worker, or with all those of a partition, or of the
/// ranges of the table. `rel` is the relation of the whole groups. When it `is_forced` the paths come later from the partitions.
pub(crate) fn group_in_parts(
    p: &mut Planner<'_>,
    root: RootId,
    (input, rel): (RelId, RelId),
    groups: &Groups<'_>,
    is_forced: bool,
) -> SqlResult<Option<RelId>> {
    let shared = p.st[input].partial_pathlist.clone();
    let cheapest_shared = shared.first().copied().filter(|_| p.st[rel].consider_parallel);
    let list = p.st[input].pathlist.clone();
    let cheapest = p.st[input].cheapest_total_path;
    let cheapest = cheapest.filter(|_| groups.by_parts == ByParts::First && !list.is_empty());
    let by_ranges = remote::is_grouped_table(p, root, input)?;
    let eager = p.st[input].grouped_rel;
    let eager = eager.filter(|of| !is_dummy(p.st, *of) && !p.st[*of].pathlist.is_empty());
    let has_paths = cheapest.is_some() || cheapest_shared.is_some() || eager.is_some() || by_ranges;
    if !has_paths && !is_forced {
        return Ok(None);
    }
    let relids = p.st[rel].relids.clone();
    let first = fetch_upper_rel(p.st, root, UpperRel::PartialGroupAgg, &relids);
    let whole = p.st[rel].reltarget.clone();
    p.st[first].consider_parallel = p.st[rel].consider_parallel;
    p.st[first].pgs_mask = p.st[rel].pgs_mask;
    p.st[first].kind = p.st[rel].kind;
    p.st[first].reltarget = partial_target(p, root, &whole, &groups.having)?;
    let costs = agg_costs_of(p, root, AggSplit::AggsplitInitialSerial)?;
    if by_ranges {
        remote::offer_groups(p, root, (input, first), &costs)?;
    }
    for (list, cheapest, partial) in [(list, cheapest, false), (shared, cheapest_shared, true)] {
        let Some(cheapest) = cheapest else { continue };
        let phase = Phase {
            split: AggSplit::AggsplitInitialSerial,
            partial,
            having: &[],
            costs: &costs,
            groups: group_count(p, root, p.st[cheapest].rows, &groups.tlist)?,
        };
        sorted_groups(p, root, first, (list, Some(cheapest)), &phase)?;
        hashed_groups(p, root, first, cheapest, &phase)?;
    }
    if let Some(eager) = eager {
        add_eager(p, eager, first);
    }
    let extra = UpperExtra::Group(groups.having.clone());
    foreign::upper_paths(p, root, UpperRel::PartialGroupAgg, (input, first), &extra)?;
    Ok(Some(first))
}

/// The groups that were worked out before the joins, with the columns of those of the workers.
fn add_eager(p: &mut Planner<'_>, eager: RelId, partial: RelId) {
    let target = p.st[partial].reltarget.clone();
    for path in p.st[eager].pathlist.clone() {
        let path = make::projection(p, partial, path, target.clone());
        make::offer(p.st, path);
    }
    if p.st[partial].consider_parallel {
        for path in p.st[eager].partial_pathlist.clone() {
            let path = make::projection(p, partial, path, target.clone());
            offer(p.st, path);
        }
    }
}

/// `gather_grouping_paths`: the groups of all the workers, as they come or in the order of the groups.
pub(crate) fn gather_groups(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let mut keys = p.st[root].group_pathkeys.clone();
    keys.truncate(p.st[root].num_groupby_pathkeys);
    generate_useful(p, root, rel, true)?;
    in_order(p, root, (rel, rel), &keys, -1.0, &mut |_, path| Ok(path))
}

/// The partial paths of a relation that are not in an order, sorted by each worker and put together in it, for another relation or
/// for the same one.
fn in_order(
    p: &mut Planner<'_>,
    root: RootId,
    (from, to): (RelId, RelId),
    keys: &[PathKey],
    limit_tuples: f64,
    last: &mut dyn FnMut(&mut Planner<'_>, PathId) -> SqlResult<PathId>,
) -> SqlResult<()> {
    let list = p.st[from].partial_pathlist.clone();
    let cheapest = list.first().copied();
    for path in list {
        let sorted = ordered(p, root, to, (path, cheapest), keys, limit_tuples)?;
        let Some(sorted) = sorted.filter(|sorted| *sorted != path) else { continue };
        let rows = gather_rows(p.s, &p.st[sorted]);
        let target =
            if from == to { p.st[to].reltarget.clone() } else { p.st[sorted].target.clone() };
        let new = gather_merge(p, to, sorted, target, keys.to_vec(), Some(rows))?;
        let id = p.st.add_path_node(new);
        let id = last(p, id)?;
        let new = p.st[id].clone();
        make::offer_in(p.st, to, new);
    }
    Ok(())
}

/// The part of `create_ordered_paths` with workers: each one sorts what it gives.
pub fn order_in_parts(
    p: &mut Planner<'_>,
    root: RootId,
    (input, rel): (RelId, RelId),
    target: &Rc<PathTarget>,
    limit_tuples: f64,
) -> SqlResult<()> {
    let keys = p.st[root].sort_pathkeys.clone();
    if !p.st[rel].consider_parallel || keys.is_empty() {
        return Ok(());
    }
    in_order(p, root, (input, rel), &keys, limit_tuples, &mut |p, path| {
        if p.st[path].target.exprs == target.exprs {
            return Ok(path);
        }
        let new = apply_projection(p, root, rel, path, target.clone())?;
        Ok(p.st.add_path_node(new))
    })
}

/// `create_partial_distinct_paths`: each worker takes the equal rows out of its part. Gives the relation of what they all give, for
/// the equal rows of several of them to be taken out.
pub fn distinct_in_parts(
    p: &mut Planner<'_>,
    root: RootId,
    input: RelId,
) -> SqlResult<Option<RelId>> {
    let list = p.st[input].partial_pathlist.clone();
    let Some(cheapest) = list.first().copied() else { return Ok(None) };
    if !p.st[input].consider_parallel || p.st[root].parse.has_distinct_on {
        return Ok(None);
    }
    let rel = fetch_upper_rel(p.st, root, UpperRel::PartialDistinct, &Relids::new());
    p.st[rel].reltarget = p.st[cheapest].target.clone();
    p.st[rel].consider_parallel = true;
    let groups = distinct_count(p, root, p.st[cheapest].rows)?;
    let clauses = p.st[root].processed_distinct_clause.clone();
    if is_sortable(&clauses)? {
        for path in list {
            distinct_in_order(p, root, rel, (path, Some(cheapest)), groups, true)?;
        }
    }
    if p.s.guc.on("enable_hashagg", true)
        && let Some(path) = hashed_distinct(p, root, rel, cheapest, groups)?
    {
        offer(p.st, path);
    }
    if p.st[rel].partial_pathlist.is_empty() {
        return Ok(None);
    }
    generate_useful(p, root, rel, true)?;
    make::set_cheapest(p.st, rel)?;
    Ok(Some(rel))
}

/// `convert_combining_aggrefs`: the aggregates of a second phase, over the states of the first one.
pub struct Combine;

impl Mutate for Combine {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let Node::Aggref(aggref) = node else { return mutate_children(node, self) };
        let mut child = aggref.clone();
        mark_partial(&mut child, AggSplit::AggsplitInitialSerial);
        aggref.aggfilter = None;
        aggref.args = vec![make_entry(Node::Aggref(child), 1, None, false).into()];
        mark_partial(aggref, AggSplit::AggsplitFinalDeserial);
        Ok(())
    }
}
