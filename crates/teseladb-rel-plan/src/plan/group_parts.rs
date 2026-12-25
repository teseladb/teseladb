//! Translated from the parts of optimizer/plan/planner.c of the reference (see NOTICE) about the groups of a table with partitions:
//! each partition is grouped on its own, whole if the rows of a group are all in one, or in a first phase if not.

use std::rc::Rc;

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::Node;

use super::grouping::{add_grouping_paths, exprs_of, not_implemented};
use crate::distributed::{aggregate as parts, partial};
use crate::foreign::{self, UpperExtra};
use crate::info::rel::{RelKind, UpperRel};
use crate::info::target::PathTarget;
use crate::info::{Planner, RelId, Relids, RootId};
use crate::path::all::is_dummy;
use crate::path::append::add_append_paths;
use crate::path::make::set_cheapest;
use crate::prep::agg::AggCosts;
use crate::util::appendinfo::{adjust_all, adjust_target, find_appinfos};
use crate::util::expr::expr_collation;
use crate::util::relnode::fetch_upper_rel;

/// `PartitionwiseAggregateType`: how the groups can be made in the partitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ByParts {
    No,
    /// Only the first phase of each group.
    First,
    /// All of it.
    Whole,
}

/// `GroupPathExtraData`: what the groups of a relation are made with.
pub(crate) struct Groups<'a> {
    pub having: Vec<Node>,
    /// What the query gives, with the columns of the relation.
    pub tlist: Vec<Node>,
    pub by_parts: ByParts,
    pub is_target_safe: bool,
    /// What the aggregates cost in one phase.
    pub costs: &'a AggCosts,
}

/// `make_grouping_rel`: the relation of the groups of another one.
pub(crate) fn make_grouping_rel(
    p: &mut Planner<'_>,
    root: RootId,
    input: RelId,
    target: Rc<PathTarget>,
    groups: &Groups<'_>,
) -> SqlResult<RelId> {
    let is_other = p.st[input].top_parent.is_some();
    let relids = if is_other { p.st[input].relids.clone() } else { Relids::new() };
    let rel = fetch_upper_rel(p.st, root, UpperRel::GroupAgg, &relids);
    if is_other {
        p.st[rel].kind = RelKind::OtherUpper;
    }
    p.st[rel].reltarget = target;
    p.st[rel].pgs_mask = p.st[input].pgs_mask;
    let can = p.st[input].consider_parallel && groups.is_target_safe;
    p.st[rel].consider_parallel = can && partial::is_safe(p, root, &groups.having)?;
    Ok(rel)
}

/// `create_ordinary_grouping_paths`. Gives the relation of the first phase, if there is one.
pub(crate) fn ordinary_grouping_paths(
    p: &mut Planner<'_>,
    root: RootId,
    (input, rel): (RelId, RelId),
    groups: &Groups<'_>,
) -> SqlResult<Option<RelId>> {
    let has_phases = parts::has_phases(p, root);
    let has_parts = p.st[input].is_partitioned() && !is_dummy(p.st, input);
    let by_parts = if groups.by_parts == ByParts::No || !has_parts {
        ByParts::No
    } else if groups.by_parts == ByParts::Whole && has_part_key(p, root, input, &groups.tlist)? {
        ByParts::Whole
    } else if has_phases {
        ByParts::First
    } else {
        ByParts::No
    };
    let mut first = None;
    if has_phases {
        let is_forced = by_parts == ByParts::First;
        first = parts::group_in_parts(p, root, (input, rel), groups, is_forced)?;
    }
    if by_parts != ByParts::No {
        group_each_part(p, root, (input, rel), first, by_parts, groups)?;
    }
    if groups.by_parts == ByParts::First {
        // The second phase is done over all the partitions.
        if let Some(first) = first.filter(|first| !p.st[*first].pathlist.is_empty()) {
            set_cheapest(p.st, first)?;
        }
        return Ok(first);
    }
    if let Some(first) = first {
        if !p.st[first].partial_pathlist.is_empty() {
            parts::gather_groups(p, root, first)?;
        }
        if !p.st[first].pathlist.is_empty() {
            set_cheapest(p.st, first)?;
        }
    }
    let again = first.filter(|first| !p.st[*first].pathlist.is_empty());
    add_grouping_paths(p, root, (input, rel), again, groups)?;
    if p.st[rel].pathlist.is_empty() {
        return Err(not_implemented("GROUP BY"));
    }
    let extra = UpperExtra::Group(groups.having.clone());
    foreign::upper_paths(p, root, UpperRel::GroupAgg, (input, rel), &extra)?;
    Ok(first)
}

/// `create_partitionwise_grouping_paths`.
fn group_each_part(
    p: &mut Planner<'_>,
    root: RootId,
    (input, rel): (RelId, RelId),
    first: Option<RelId>,
    by_parts: ByParts,
    groups: &Groups<'_>,
) -> SqlResult<()> {
    let target = p.st[rel].reltarget.clone();
    let (mut whole, mut firsts) = (Vec::new(), Some(Vec::new()));
    for at in p.st[input].live_parts.clone().iter() {
        let child = p.st[input].part_rels.get(at).copied().flatten();
        let Some(child) = child.filter(|child| !is_dummy(p.st, *child)) else { continue };
        let relids = p.st[child].relids.clone();
        let infos = find_appinfos(p.st, root, &relids)?;
        let target = Rc::new(adjust_target(p, root, &infos, &target)?);
        let of_child = Groups {
            having: adjust_all(p, root, &infos, &groups.having)?,
            tlist: adjust_all(p, root, &infos, &groups.tlist)?,
            by_parts,
            ..*groups
        };
        let made = make_grouping_rel(p, root, child, target, &of_child)?;
        let its_first = ordinary_grouping_paths(p, root, (child, made), &of_child)?;
        firsts = firsts.zip(its_first).map(|(mut firsts, first)| {
            firsts.push(first);
            firsts
        });
        if by_parts == ByParts::Whole {
            set_cheapest(p.st, made)?;
            whole.push(made);
        }
    }
    if let (Some(first), Some(firsts)) = (first, firsts) {
        add_append_paths(p, root, first, &firsts)?;
    }
    if by_parts == ByParts::Whole {
        add_append_paths(p, root, rel, &whole)?;
    }
    Ok(())
}

/// `group_by_has_partkey`: whether the rows of a group are all in the same partition.
fn has_part_key(p: &Planner<'_>, root: RootId, input: RelId, tlist: &[Node]) -> SqlResult<bool> {
    let Some(keys) = p.st[input].part_keys.clone() else { return Ok(false) };
    let by = exprs_of(&p.st[root].parse.group_clause, tlist)?;
    for (column, exprs) in keys.key.columns.iter().zip(&keys.exprs) {
        let mut collation = None;
        'exprs: for expr in exprs {
            for group in &by {
                let inside = match group {
                    Node::RelabelType(e) => e.arg.as_ref().unwrap_or(group),
                    _ => group,
                };
                if inside == expr {
                    collation = Some(expr_collation(group)?);
                    break 'exprs;
                }
            }
        }
        let Some(collation) = collation else { return Ok(false) };
        // Two values that are the same for the groups could be in two partitions.
        if column.collation.is_valid() && collation.is_valid() && column.collation != collation {
            return Ok(false);
        }
    }
    Ok(true)
}
