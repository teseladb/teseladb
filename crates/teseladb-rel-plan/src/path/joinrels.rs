//! Translated from optimizer/path/joinrels.c and from the search of allpaths.c of the reference (see NOTICE): which
//! relations are joined with which, and in what order.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{JoinType, Node};

use super::all::is_dummy;
use super::cost_join::plain_join;
use super::eager;
use super::joinpath::add_paths_to_joinrel;
use super::make::{dummy, offer, set_cheapest};
use super::partjoin::{join_partitions, put_together};
use super::unique::create_unique_paths;
use crate::distributed::gather::generate_useful;
use crate::info::clause::SpecialJoinInfo;
use crate::info::{Planner, RelId, Relids, RinfoId, RootId, SjId, State};
use crate::plan::deconstruct::JoinList;
use crate::util::joininfo::have_relevant_joinclause;
use crate::util::joinrel::{build_join_rel, min_parameterization};

/// `make_rel_from_joinlist`.
pub fn make_rel_from_joinlist(
    p: &mut Planner<'_>,
    root: RootId,
    joinlist: &JoinList,
) -> SqlResult<RelId> {
    let list = match joinlist {
        JoinList::Rel(varno) => return p.st[root].base_rel(*varno),
        JoinList::List(list) => list,
    };
    let mut rels = Vec::new();
    for one in list {
        rels.push(make_rel_from_joinlist(p, root, one)?);
    }
    match rels[..] {
        [] => Err(SqlError::internal("a list of joins without relations")),
        [only] => Ok(only),
        _ => {
            p.st[root].initial_rels = rels.clone();
            let guc = &p.s.guc;
            if guc.on("geqo", true) && rels.len() as i64 >= guc.int("geqo_threshold", 12) {
                return crate::geqo::geqo(p, root, rels);
            }
            standard_join_search(p, root, rels)
        }
    }
}

/// `standard_join_search`: all the joins of two relations, then those of three and so on, each with its best paths.
fn standard_join_search(
    p: &mut Planner<'_>,
    root: RootId,
    initial: Vec<RelId>,
) -> SqlResult<RelId> {
    let levels = initial.len();
    p.st[root].join_rel_level = vec![Vec::new(); levels + 1];
    p.st[root].join_rel_level[1] = initial;
    for level in 2..=levels {
        search_one_level(p, root, level)?;
        for rel in p.st[root].join_rel_level[level].clone() {
            finish_join(p, root, rel)?;
        }
    }
    let last = std::mem::take(&mut p.st[root].join_rel_level).pop().unwrap_or_default();
    last.first()
        .copied()
        .ok_or_else(|| SqlError::internal(format!("failed to build any {levels}-way joins")))
}

/// What is done with the relation of a join once all of its paths are there.
pub(crate) fn finish_join(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let is_top = p.st[rel].relids == p.st[root].all_query_rels;
    put_together(p, root, rel)?;
    if !is_top {
        generate_useful(p, root, rel, false)?;
    }
    set_cheapest(p.st, rel)?;
    if is_top { Ok(()) } else { eager::set_grouped_paths(p, root, rel) }
}

fn level_rels(st: &State, root: RootId, level: usize) -> Vec<RelId> {
    st[root].join_rel_level[level].clone()
}

/// `join_search_one_level`.
fn search_one_level(p: &mut Planner<'_>, root: RootId, level: usize) -> SqlResult<()> {
    p.st[root].join_cur_level = level;
    let singles = level_rels(p.st, root, 1);
    let below = level_rels(p.st, root, level - 1);
    // A join with one more relation at one side.
    for (at, old) in below.iter().copied().enumerate() {
        if is_restricted(p, root, old) {
            let first = if level == 2 { at + 1 } else { 0 };
            for other in singles.iter().skip(first).copied() {
                join_if_related(p, root, old, other)?;
            }
        } else {
            join_with_all(p, root, old, &singles)?;
        }
    }
    // Two joins.
    for k in 2..=level / 2 {
        let (these, others) = (level_rels(p.st, root, k), level_rels(p.st, root, level - k));
        for (at, old) in these.iter().copied().enumerate() {
            if !is_restricted(p, root, old) {
                continue;
            }
            let first = if k == level - k { at + 1 } else { 0 };
            for other in others.iter().skip(first).copied() {
                join_if_related(p, root, old, other)?;
            }
        }
    }
    if !p.st[root].join_rel_level[level].is_empty() {
        return Ok(());
    }
    // No condition joins them, so every row goes with every row.
    for old in below {
        join_with_all(p, root, old, &singles)?;
    }
    let r = &p.st[root];
    // An outer join or a lateral reference can leave a level without any.
    if r.join_rel_level[level].is_empty() && r.join_info_list.is_empty() && !r.has_lateral_rtes {
        return Err(SqlError::internal(format!("failed to build any {level}-way joins")));
    }
    Ok(())
}

fn is_restricted(p: &Planner<'_>, root: RootId, rel: RelId) -> bool {
    let r = &p.st[rel];
    !r.joininfo.is_empty() || r.has_eclass_joins || has_join_restriction(p.st, root, rel)
}

fn join_if_related(p: &mut Planner<'_>, root: RootId, a: RelId, b: RelId) -> SqlResult<()> {
    if !p.st[a].relids.overlaps(&p.st[b].relids)
        && (have_relevant_joinclause(p, root, a, b) || have_order_restriction(p, root, a, b)?)
    {
        make_join_rel(p, root, a, b)?;
    }
    Ok(())
}

/// `make_rels_by_clauseless_joins`.
fn join_with_all(p: &mut Planner<'_>, root: RootId, old: RelId, others: &[RelId]) -> SqlResult<()> {
    for other in others.iter().copied() {
        if !p.st[other].relids.overlaps(&p.st[old].relids) {
            make_join_rel(p, root, old, other)?;
        }
    }
    Ok(())
}

fn special_joins(st: &State, root: RootId) -> impl Iterator<Item = (SjId, &SpecialJoinInfo)> {
    st[root].join_info_list.iter().map(|id| (*id, &st[*id]))
}

/// What makes a join one that can be done: the outer join or semijoin it is, if any, and whether its sides are changed.
#[derive(Clone, Copy, Debug, Default)]
struct Legal {
    sjinfo: Option<SjId>,
    reversed: bool,
}

/// `join_is_legal`; `None` when it is not.
fn join_is_legal(
    p: &mut Planner<'_>,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    relids: &Relids,
) -> SqlResult<Option<Legal>> {
    let (first, second) = (p.st[rel1].relids.clone(), p.st[rel2].relids.clone());
    let mut found = Legal::default();
    let (mut unique, mut must_be_left) = (false, false);
    for id in p.st[root].join_info_list.clone() {
        let sj = &p.st[id];
        let done_in =
            |side: &Relids| sj.min_lefthand.is_subset(side) && sj.min_righthand.is_subset(side);
        // It has nothing to do with this one, or it was done before.
        if !sj.min_righthand.overlaps(relids)
            || relids.is_subset(&sj.min_righthand)
            || done_in(&first)
            || done_in(&second)
        {
            continue;
        }
        let semi = sj.jointype == JoinType::JoinSemi;
        let inside = |side: &Relids| sj.syn_righthand.is_subset(side) && sj.syn_righthand != *side;
        if semi && (inside(&first) || inside(&second)) {
            continue;
        }
        let between =
            |a: &Relids, b: &Relids| sj.min_lefthand.is_subset(a) && sj.min_righthand.is_subset(b);
        let matches = if between(&first, &second) {
            Some((false, false))
        } else if between(&second, &first) {
            Some((true, false))
        } else {
            let sj = sj.clone();
            if semi
                && sj.syn_righthand == second
                && create_unique_paths(p, root, rel2, &sj)?.is_some()
            {
                Some((false, true))
            } else if semi
                && sj.syn_righthand == first
                && create_unique_paths(p, root, rel1, &sj)?.is_some()
            {
                Some((true, true))
            } else {
                None
            }
        };
        if let Some((reversed, made_unique)) = matches {
            // It would be two joins at once.
            if found.sjinfo.is_some() {
                return Ok(None);
            }
            found = Legal { sjinfo: Some(id), reversed };
            unique = made_unique;
            continue;
        }
        let sj = &p.st[id];
        // Two parts of the right side may be joined before.
        if first.overlaps(&sj.min_righthand) && second.overlaps(&sj.min_righthand) {
            continue;
        }
        if sj.jointype != JoinType::JoinLeft || relids.overlaps(&sj.min_lefthand) {
            return Ok(None);
        }
        // It breaks a left join, unless this is another one that can go inside it.
        must_be_left = true;
    }
    let matched = found.sjinfo.map(|id| &p.st[id]);
    if must_be_left && !matched.is_some_and(|m| m.jointype == JoinType::JoinLeft && m.lhs_strict) {
        return Ok(None);
    }
    if p.st[root].has_lateral_rtes {
        let of = matched.map(|m| (found.reversed, unique || m.jointype == JoinType::JoinFull));
        if !is_lateral_legal(p.st, root, (rel1, rel2), relids, of) {
            return Ok(None);
        }
    }
    Ok(Some(found))
}

/// The part of `join_is_legal` about the relations that need columns of others. `special` is whether the sides are changed
/// and whether the join is of a kind that does not let its sides see each other.
fn is_lateral_legal(
    st: &State,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    relids: &Relids,
    special: Option<(bool, bool)>,
) -> bool {
    let (one, two) = (&st[rel1], &st[rel2]);
    let forward = one.relids.overlaps(&two.lateral_relids);
    let back = two.relids.overlaps(&one.lateral_relids);
    if forward && back {
        return false;
    }
    if forward {
        // The side that is seen has to be the outer one.
        if special.is_some_and(|(reversed, closed)| reversed || closed)
            || !one.relids.overlaps(&two.direct_lateral_relids)
        {
            return false;
        }
    } else if back
        && (special.is_some_and(|(reversed, closed)| !reversed || closed)
            || !two.relids.overlaps(&one.direct_lateral_relids))
    {
        return false;
    }
    let needed = min_parameterization(relids, one, two);
    if needed.is_empty() {
        return true;
    }
    // What has to be inside this join before what it needs can be outside it.
    let mut inside = relids.clone();
    loop {
        let before = inside.len();
        for (_, sj) in special_joins(st, root) {
            if sj.jointype != JoinType::JoinFull && sj.min_lefthand.overlaps(&inside) {
                inside = inside.union(&sj.min_righthand);
            }
        }
        for rel in &st[root].initial_rels {
            if st[*rel].lateral_relids.overlaps(&inside) {
                inside = inside.union(&st[*rel].relids);
            }
        }
        if inside.len() == before {
            break;
        }
    }
    !inside.overlaps(&needed)
        && !special_joins(st, root).any(|(_, sj)| {
            sj.ojrelid != 0
                && needed.contains(sj.ojrelid as usize)
                && (inside.overlaps(&sj.min_lefthand) || inside.overlaps(&sj.min_righthand))
        })
}

/// `make_join_rel`: the join of two relations, if it can be done, with its paths.
pub fn make_join_rel(
    p: &mut Planner<'_>,
    root: RootId,
    mut rel1: RelId,
    mut rel2: RelId,
) -> SqlResult<Option<RelId>> {
    let relids = p.st[rel1].relids.union(&p.st[rel2].relids);
    let Some(legal) = join_is_legal(p, root, (rel1, rel2), &relids)? else { return Ok(None) };
    let (relids, pushed_down) = with_outer_joins(p.st, root, relids, legal.sjinfo);
    if legal.reversed {
        std::mem::swap(&mut rel1, &mut rel2);
    }
    let sj = match legal.sjinfo {
        Some(id) => p.st[id].clone(),
        None => plain_join(&p.st[rel1].relids, &p.st[rel2].relids),
    };
    let (joinrel, restrictlist) =
        build_join_rel(p, root, &relids, (rel1, rel2), &sj, &pushed_down)?;
    if !is_dummy(p.st, joinrel) {
        eager::group_join(p, root, (rel1, rel2), joinrel, &sj, &restrictlist)?;
        add_paths(p, root, (rel1, rel2), joinrel, &sj, &restrictlist)?;
    }
    Ok(Some(joinrel))
}

/// `add_outer_joins_to_relids`: the relations of a join with the outer joins that are done once it is, and which others go
/// with it.
pub fn with_outer_joins(
    st: &State,
    root: RootId,
    mut relids: Relids,
    sjinfo: Option<SjId>,
) -> (Relids, Vec<SpecialJoinInfo>) {
    let mut pushed_down = Vec::new();
    let Some((id, sj)) = sjinfo.map(|id| (id, &st[id])).filter(|(_, sj)| sj.ojrelid != 0) else {
        return (relids, pushed_down);
    };
    let left = sj.jointype == JoinType::JoinLeft;
    // One below that is not done yet will be done after, and then this one is.
    if left && !sj.commute_below_l.is_subset(&relids) {
        return (relids, pushed_down);
    }
    relids.insert(sj.ojrelid as usize);
    if !left {
        return (relids, pushed_down);
    }
    let mut above = sj.commute_above_l.clone();
    for (other_id, other) in special_joins(st, root) {
        if other_id == id || other.ojrelid == 0 || other.jointype != JoinType::JoinLeft {
            continue;
        }
        let relid = other.ojrelid as usize;
        if above.contains(relid)
            && !relids.contains(relid)
            && other.min_lefthand.is_subset(&relids)
            && other.min_righthand.is_subset(&relids)
            && other.commute_below_l.is_subset(&relids)
        {
            relids.insert(relid);
            above = above.union(&other.commute_above_l);
            pushed_down.push(other.clone());
        }
    }
    (relids, pushed_down)
}

/// `populate_joinrel_with_paths`.
pub(super) fn add_paths(
    p: &mut Planner<'_>,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    joinrel: RelId,
    sj: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<()> {
    add_whole_paths(p, root, (rel1, rel2), joinrel, sj, restrictlist)?;
    if is_dummy(p.st, joinrel) {
        return Ok(());
    }
    join_partitions(p, root, (rel1, rel2), joinrel, sj, restrictlist)
}

/// The part of `populate_joinrel_with_paths` that joins the relations whole.
fn add_whole_paths(
    p: &mut Planner<'_>,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    joinrel: RelId,
    sj: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<()> {
    let never = |st: &State, pushed_down: bool| is_never(st, restrictlist, joinrel, pushed_down);
    let (none1, none2) = (is_dummy(p.st, rel1), is_dummy(p.st, rel2));
    let both = |p: &mut Planner<'_>, inner: (RelId, JoinType), turned: (RelId, JoinType)| {
        add_paths_to_joinrel(p, root, joinrel, (rel1, inner.0), inner.1, sj, restrictlist)?;
        add_paths_to_joinrel(p, root, joinrel, (turned.0, rel1), turned.1, sj, restrictlist)
    };
    match sj.jointype {
        JoinType::JoinInner => {
            if none1 || none2 || never(p.st, false)? {
                return mark_dummy(p, joinrel);
            }
            both(p, (rel2, JoinType::JoinInner), (rel2, JoinType::JoinInner))
        }
        JoinType::JoinLeft | JoinType::JoinAnti => {
            if none1 || never(p.st, true)? {
                return mark_dummy(p, joinrel);
            }
            if never(p.st, false)? && p.st[rel2].relids.is_subset(&sj.syn_righthand) {
                mark_dummy(p, rel2)?;
            }
            let turned = if sj.jointype == JoinType::JoinLeft {
                JoinType::JoinRight
            } else {
                JoinType::JoinRightAnti
            };
            both(p, (rel2, sj.jointype), (rel2, turned))
        }
        JoinType::JoinFull => {
            if (none1 && none2) || never(p.st, true)? {
                return mark_dummy(p, joinrel);
            }
            both(p, (rel2, JoinType::JoinFull), (rel2, JoinType::JoinFull))?;
            if p.st[joinrel].pathlist.is_empty() {
                return Err(SqlError::unsupported(
                    "FULL JOIN is only supported with merge-joinable or hash-joinable join \
                     conditions",
                ));
            }
            Ok(())
        }
        JoinType::JoinSemi => {
            let none = none1 || none2 || never(p.st, false)?;
            if sj.min_lefthand.is_subset(&p.st[rel1].relids)
                && sj.min_righthand.is_subset(&p.st[rel2].relids)
            {
                if none {
                    return mark_dummy(p, joinrel);
                }
                both(p, (rel2, JoinType::JoinSemi), (rel2, JoinType::JoinRightSemi))?;
            }
            // Without its equal rows, the right side can be joined as any other.
            if sj.syn_righthand == p.st[rel2].relids
                && let Some(unique) = create_unique_paths(p, root, rel2, sj)?
            {
                if none {
                    return mark_dummy(p, joinrel);
                }
                both(p, (unique, JoinType::JoinUniqueInner), (unique, JoinType::JoinUniqueOuter))?;
            }
            Ok(())
        }
        other => Err(SqlError::internal(format!("unrecognized join type: {other:?}"))),
    }
}

/// `have_join_order_restriction`: whether two relations have to be joined, or it is better, without a condition between them.
pub(crate) fn have_order_restriction(
    p: &mut Planner<'_>,
    root: RootId,
    a: RelId,
    b: RelId,
) -> SqlResult<bool> {
    let (one, two) = (&p.st[a], &p.st[b]);
    if one.relids.overlaps(&two.direct_lateral_relids)
        || two.relids.overlaps(&one.direct_lateral_relids)
    {
        return Ok(true);
    }
    let (one, two) = (&one.relids, &two.relids);
    // A placeholder has to be worked out in the join of both.
    if p.st[root]
        .placeholder_list
        .iter()
        .any(|i| one.is_subset(&i.ph_eval_at) && two.is_subset(&i.ph_eval_at))
    {
        return Ok(true);
    }
    let found = special_joins(p.st, root).any(|(_, sj)| {
        let (left, right) = (&sj.min_lefthand, &sj.min_righthand);
        sj.jointype != JoinType::JoinFull
            && ((left.is_subset(one) && right.is_subset(two))
                || (left.is_subset(two) && right.is_subset(one))
                || (right.overlaps(one) && right.overlaps(two))
                || (left.overlaps(one) && left.overlaps(two)))
    });
    // With a condition to join one of them to another, that goes before.
    Ok(found && !has_legal_joinclause(p, root, a)? && !has_legal_joinclause(p, root, b)?)
}

/// `has_join_restriction`: whether a relation has to be joined with some before others.
fn has_join_restriction(st: &State, root: RootId, rel: RelId) -> bool {
    let r = &st[rel];
    if !r.lateral_relids.is_empty() || !r.lateral_referencers.is_empty() {
        return true;
    }
    let relids = &r.relids;
    let of_placeholder = st[root]
        .placeholder_list
        .iter()
        .any(|i| relids.is_subset(&i.ph_eval_at) && *relids != i.ph_eval_at);
    of_placeholder
        || special_joins(st, root).any(|(_, sj)| {
            let (left, right) = (&sj.min_lefthand, &sj.min_righthand);
            sj.jointype != JoinType::JoinFull
                && !(left.is_subset(relids) && right.is_subset(relids))
                && (left.overlaps(relids) || right.overlaps(relids))
        })
}

/// `has_legal_joinclause`: whether some condition joins a relation to another of the list, and the join can be done.
fn has_legal_joinclause(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<bool> {
    for other in p.st[root].initial_rels.clone() {
        if p.st[rel].relids.overlaps(&p.st[other].relids)
            || !have_relevant_joinclause(p, root, rel, other)
        {
            continue;
        }
        let relids = p.st[rel].relids.union(&p.st[other].relids);
        if join_is_legal(p, root, (rel, other), &relids)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `mark_dummy_rel`: it is known now that a relation has no rows.
pub fn mark_dummy(p: &mut Planner<'_>, rel: RelId) -> SqlResult<()> {
    if is_dummy(p.st, rel) {
        return Ok(());
    }
    p.st[rel].rows = 0.0;
    p.st[rel].pathlist.clear();
    let path = dummy(p, rel);
    offer(p.st, path);
    set_cheapest(p.st, rel)
}

/// `restriction_is_constant_false`: whether some condition never holds.
fn is_never(
    st: &State,
    restrictlist: &[RinfoId],
    joinrel: RelId,
    only_pushed_down: bool,
) -> SqlResult<bool> {
    for rinfo in restrictlist {
        let r = &st[*rinfo];
        if only_pushed_down && !r.is_pushed_down_in(&st[joinrel].relids) {
            continue;
        }
        if let Node::Const(c) = &r.clause
            && !c.constvalue.as_ref().map_or(Ok(false), |v| v.as_bool())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
