//! Translated from the joins by partitions of optimizer/path/joinrels.c and optimizer/path/allpaths.c of the reference (see
//! NOTICE): two tables whose partitions only join each one with one of the other are joined partition by partition.

use std::rc::Rc;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{AppendRelInfo, JoinType};

use super::all::is_dummy;
use super::append::add_append_paths;
use super::cost_join::plain_join;
use super::joinrels::{add_paths, mark_dummy};
use super::{eager, make};
use crate::info::clause::SpecialJoinInfo;
use crate::info::rel::PartBounds;
use crate::info::{Planner, RelId, Relids, RinfoId, RootId, State};
use crate::util::appendinfo::{adjust_all, adjust_rinfo, child_relids, find_appinfos};
use crate::util::childjoin::build_child_join_rel;
use crate::util::partmerge::{Side, are_equal, merge_bounds};

/// A partition of each side, when it has one there.
type Pair = (Option<RelId>, Option<RelId>);

/// `IS_PARTITIONED_REL`.
fn has_partitions(st: &State, rel: RelId) -> bool {
    st[rel].is_partitioned() && !is_dummy(st, rel)
}

/// `try_partitionwise_join`: the joins of the partitions of two relations, with their paths.
pub(super) fn join_partitions(
    p: &mut Planner<'_>,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    joinrel: RelId,
    sj: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<()> {
    p.s.check_stack()?;
    if p.st[joinrel].part_keys.is_none()
        || p.st[joinrel].nparts == Some(0)
        || !has_partitions(p.st, rel1)
        || !has_partitions(p.st, rel2)
    {
        return Ok(());
    }
    let Some(pairs) = pairs(p, root, (rel1, rel2), joinrel, sj.jointype)? else {
        p.st[joinrel].nparts = Some(0);
        return Ok(());
    };
    for (at, pair) in pairs.into_iter().enumerate() {
        let has_rows = |rel: Option<RelId>| rel.is_some_and(|rel| !is_dummy(p.st, rel));
        let (one, two) = (has_rows(pair.0), has_rows(pair.1));
        let gives_rows = match sj.jointype {
            JoinType::JoinInner | JoinType::JoinSemi => one && two,
            JoinType::JoinLeft | JoinType::JoinAnti => one,
            JoinType::JoinFull => one || two,
            other => {
                return Err(SqlError::internal(format!("unrecognized join type: {other:?}")));
            }
        };
        if !gives_rows {
            continue;
        }
        // One that was left out has no relation, and one that was seen empty too soon does not know its columns.
        let is_ready = |parent: RelId, child: RelId| {
            !p.st[parent].is_simple() || p.st[child].consider_partitionwise_join
        };
        let (Some(child1), Some(child2)) = pair else {
            p.st[joinrel].nparts = Some(0);
            return Ok(());
        };
        if !is_ready(rel1, child1) || !is_ready(rel2, child2) {
            p.st[joinrel].nparts = Some(0);
            return Ok(());
        }
        let sides = (child1, child2);
        let child_sj = child_join(p, root, sj, sides)?;
        let relids = p.st[child1].relids.union(&p.st[child2].relids);
        let infos = find_appinfos(p.st, root, &relids)?;
        let mut clauses = Vec::with_capacity(restrictlist.len());
        for rinfo in restrictlist {
            clauses.push(adjust_rinfo(p, root, &infos, *rinfo)?);
        }
        let child = match p.st[joinrel].part_rels[at] {
            Some(child) => child,
            None => {
                let how = (&child_sj, &clauses[..]);
                let child = build_child_join_rel(p, root, sides, joinrel, how, &infos)?;
                let relids = p.st[child].relids.clone();
                let r = &mut p.st[joinrel];
                r.part_rels[at] = Some(child);
                r.live_parts.insert(at);
                r.all_partrels = r.all_partrels.union(&relids);
                child
            }
        };
        eager::group_join(p, root, sides, child, &child_sj, &clauses)?;
        add_paths(p, root, sides, child, &child_sj, &clauses)?;
    }
    Ok(())
}

/// `build_child_join_sjinfo`.
fn child_join(
    p: &mut Planner<'_>,
    root: RootId,
    of: &SpecialJoinInfo,
    (rel1, rel2): (RelId, RelId),
) -> SqlResult<SpecialJoinInfo> {
    let (left, right) = (p.st[rel1].relids.clone(), p.st[rel2].relids.clone());
    if of.jointype == JoinType::JoinInner {
        return Ok(plain_join(&left, &right));
    }
    let (left, right) = (find_appinfos(p.st, root, &left)?, find_appinfos(p.st, root, &right)?);
    let to = |relids: &Relids, infos: &[Rc<AppendRelInfo>]| child_relids(relids, infos);
    Ok(SpecialJoinInfo {
        min_lefthand: to(&of.min_lefthand, &left),
        min_righthand: to(&of.min_righthand, &right),
        syn_lefthand: to(&of.syn_lefthand, &left),
        syn_righthand: to(&of.syn_righthand, &right),
        semi_rhs_exprs: adjust_all(p, root, &right, &of.semi_rhs_exprs)?,
        ..of.clone()
    })
}

/// `compute_partition_bounds`: the partitions of the two sides that meet in each one of the join, whose bounds are found the
/// first time. `None` when they cannot be.
fn pairs(
    p: &mut Planner<'_>,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    joinrel: RelId,
    jointype: JoinType,
) -> SqlResult<Option<Vec<Pair>>> {
    let same_place = |p: &Planner<'_>| {
        let sides = p.st[rel1].part_rels.iter().zip(&p.st[rel2].part_rels);
        sides.map(|(a, b)| (*a, *b)).collect::<Vec<_>>()
    };
    if p.st[joinrel].nparts.is_some() {
        return if p.st[joinrel].parts_merged {
            known_pairs(p.st, root, (rel1, rel2), joinrel).map(Some)
        } else {
            Ok(Some(same_place(p)))
        };
    }
    let (one, two) = (&p.st[rel1], &p.st[rel2]);
    let (Some(bounds1), Some(bounds2)) = (one.part_bounds.clone(), two.part_bounds.clone()) else {
        return Ok(None);
    };
    let (Some(left), Some(right)) = (bounds1.get(), bounds2.get()) else { return Ok(None) };
    let alike = !one.parts_merged && !two.parts_merged && one.nparts == two.nparts;
    let (bounds, found) = if alike && are_equal(left, right) {
        (bounds1.clone(), same_place(p))
    } else {
        let Some(keys) = p.st[joinrel].part_keys.clone() else { return Ok(None) };
        let live = |rel: RelId| -> Vec<bool> {
            let parts = p.st[rel].part_rels.iter();
            parts.map(|part| part.is_some_and(|part| !is_dummy(p.st, part))).collect()
        };
        let (live1, live2) = (live(rel1), live(rel2));
        let sides = (Side { bounds: left, live: &live1 }, Side { bounds: right, live: &live2 });
        let Some(merged) = merge_bounds(p.s, &keys.key.support, sides, jointype)? else {
            return Ok(None);
        };
        p.st[joinrel].parts_merged = true;
        let part = |rel: RelId, at: Option<usize>| at.and_then(|at| p.st[rel].part_rels[at]);
        let found = merged.pairs.iter().map(|(a, b)| (part(rel1, *a), part(rel2, *b)));
        let found: Vec<Pair> = found.collect();
        (PartBounds::Merged(Rc::new(merged.bounds)), found)
    };
    let r = &mut p.st[joinrel];
    r.part_bounds = Some(bounds);
    r.nparts = Some(found.len());
    r.part_rels = vec![None; found.len()];
    Ok(Some(found))
}

/// `get_matching_part_pairs`: the partitions of these two sides in each one of a join that was found with others.
fn known_pairs(
    st: &State,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    joinrel: RelId,
) -> SqlResult<Vec<Pair>> {
    let part = |of: RelId, child: RelId| -> SqlResult<RelId> {
        let relids = st[child].relids.intersect(&st[of].all_partrels);
        let found = match relids.single() {
            Some(only) if st[of].is_simple() => st[root].base_rel_opt(only as i32),
            _ => st.find_join_rel(root, &relids),
        };
        found.ok_or_else(|| SqlError::internal("a join by partitions without one of its sides"))
    };
    let mut found = Vec::with_capacity(st[joinrel].part_rels.len());
    for child in &st[joinrel].part_rels {
        found.push(match child {
            Some(child) => (Some(part(rel1, *child)?), Some(part(rel2, *child)?)),
            None => (None, None),
        });
    }
    Ok(found)
}

/// `generate_partitionwise_join_paths`: the paths of a join that put together those of the joins of its partitions.
pub(crate) fn put_together(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    if !p.st[rel].is_join() || !has_partitions(p.st, rel) {
        return Ok(());
    }
    p.s.check_stack()?;
    let mut live = Vec::new();
    let r = &p.st[rel];
    let relids = if r.is_other() { &r.top_parent_relids } else { &r.relids };
    let is_top = *relids == p.st[root].all_query_rels;
    for child in p.st[rel].part_rels.clone().into_iter().flatten() {
        put_together(p, root, child)?;
        if p.st[child].pathlist.is_empty() {
            // Without the paths of one of them there are none of all.
            p.st[rel].nparts = Some(0);
            return Ok(());
        }
        make::set_cheapest(p.st, child)?;
        if is_dummy(p.st, child) {
            continue;
        }
        if !is_top {
            eager::set_grouped_paths(p, root, child)?;
        }
        live.push(child);
    }
    if live.is_empty() {
        return mark_dummy(p, rel);
    }
    add_append_paths(p, root, rel, &live)
}
