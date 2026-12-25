//! Translated from optimizer/path/joinpath.c and from the paths of the joins of optimizer/util/pathnode.c of the reference
//! (see NOTICE): the ways to join two relations.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{JoinType, Node};

use super::cache::get_memoize_path;
use super::cost::pgs;
use super::cost_join::{
    Extra, SortKeys, Work, final_hashjoin, final_mergejoin, final_nestloop, initial_hashjoin,
    initial_mergejoin, initial_nestloop, is_outer_join, semi_factors, was_made_unique,
};
use super::keys::{pathkeys_contained_in, pathkeys_count_contained_in};
use super::make::{compare_costs, is_worth_adding, material, offer, path};
use super::merge_keys::{
    cheapest_for_keys, inner_keys_for_merge, is_param_by, join_keys, mergeclauses_for_outer,
    select_outer_keys, trim_for_inner, update_classes,
};
use super::unique::is_inner_unique;
use crate::distributed::partial;
use crate::foreign::{self, ForeignJoin};
use crate::info::clause::{PathKey, SpecialJoinInfo};
use crate::info::path::{JoinPath, Path, PathKind, PlainScan};
use crate::info::{EcId, PathId, Planner, RelId, Relids, RinfoId, RootId};
use crate::plan::deconstruct::two_args;
use crate::plan::reparam::can_be_by_child;
use crate::util::catalog::commutator;
use crate::util::joinrel::{clause_serials, joinrel_param_info};
use crate::util::restrict::sides_match;

/// The two relations being joined, what they make and how.
#[derive(Clone, Copy)]
pub(super) struct Sides {
    pub root: RootId,
    pub joinrel: RelId,
    pub outer: RelId,
    pub inner: RelId,
    pub jointype: JoinType,
}

/// `add_paths_to_joinrel`: the paths of a join with these two sides in this order.
pub fn add_paths_to_joinrel(
    p: &mut Planner<'_>,
    root: RootId,
    joinrel: RelId,
    (outer, inner): (RelId, RelId),
    jointype: JoinType,
    sjinfo: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<()> {
    let relids = p.st[joinrel].relids.clone();
    let (outer_relids, inner_relids) = (p.st[outer].relids.clone(), p.st[inner].relids.clone());
    let as_joined = match jointype {
        JoinType::JoinUniqueInner | JoinType::JoinUniqueOuter => JoinType::JoinInner,
        jointype => jointype,
    };
    let inner_unique = match jointype {
        // One pair is enough already.
        JoinType::JoinSemi => false,
        JoinType::JoinUniqueInner => sjinfo.min_lefthand.is_subset(&outer_relids),
        _ => {
            let of = (&relids, &outer_relids);
            is_inner_unique(p, root, of, inner, as_joined, restrictlist, false)?
        }
    };
    let sides = Sides { root, joinrel, outer, inner, jointype: as_joined };
    let mut extra = Extra {
        restrictlist: restrictlist.to_vec(),
        mergeclauses: Vec::new(),
        inner_unique,
        sjinfo: sjinfo.clone(),
        factors: (0.0, 0.0),
        param_source_rels: param_sources(p, root, joinrel),
        ojrelids: Relids::new(),
        pgs_mask: p.st[joinrel].pgs_mask,
    };
    let full = as_joined == JoinType::JoinFull;
    let any_merge = pgs::MERGEJOIN_PLAIN | pgs::MERGEJOIN_MATERIALIZE;
    let mut can_merge = true;
    if extra.pgs_mask & any_merge != 0 || full {
        (extra.mergeclauses, can_merge) = select_mergeclauses(p, sides, restrictlist)?;
    }
    if matches!(as_joined, JoinType::JoinSemi | JoinType::JoinAnti) || inner_unique {
        let rels = (joinrel, outer, inner);
        extra.factors = semi_factors(p, root, rels, as_joined, sjinfo, restrictlist)?;
    }
    if sjinfo.ojrelid != 0 {
        extra.ojrelids = relids.difference(&outer_relids).difference(&inner_relids);
        extra.ojrelids.insert(sjinfo.ojrelid as usize);
    }
    if can_merge {
        sort_both(p, sides, &extra)?;
        match_unsorted_outer(p, sides, &extra)?;
    }
    if extra.pgs_mask & pgs::HASHJOIN != 0 || full {
        hash_inner(p, sides, &extra)?;
    }
    if extra.pgs_mask & pgs::FOREIGNJOIN != 0 {
        // It has to know of a side that would have to have no repeated rows: a join there would not take them out.
        let join = ForeignJoin { joinrel, outer, inner, jointype, sjinfo, restrictlist };
        foreign::join_paths(p, root, &join)?;
    }
    Ok(())
}

/// The relations a path of the join can wait for the columns of: those that have to be joined later anyway.
fn param_sources(p: &Planner<'_>, root: RootId, joinrel: RelId) -> Relids {
    let relids = p.st[joinrel].of_top();
    let mut sources = p.st[joinrel].lateral_relids.clone();
    let all = &p.st[root].all_baserels;
    for sj in p.st[root].join_info_list.iter().map(|id| &p.st[*id]) {
        let (left, right) = (&sj.min_lefthand, &sj.min_righthand);
        if relids.overlaps(right) && !relids.overlaps(left) {
            sources = sources.union(&all.difference(right));
        }
        if sj.jointype == JoinType::JoinFull && relids.overlaps(left) && !relids.overlaps(right) {
            sources = sources.union(&all.difference(left));
        }
    }
    sources
}

/// `select_mergejoin_clauses`: the conditions that can merge, and whether a merge join can be done at all.
fn select_mergeclauses(
    p: &mut Planner<'_>,
    sides: Sides,
    restrictlist: &[RinfoId],
) -> SqlResult<(Vec<RinfoId>, bool)> {
    if sides.jointype == JoinType::JoinRightSemi {
        return Ok((Vec::new(), false));
    }
    let relids = p.st[sides.joinrel].relids.clone();
    let (outer, inner) = (p.st[sides.outer].relids.clone(), p.st[sides.inner].relids.clone());
    let mut found = Vec::new();
    let mut others = false;
    for rinfo in restrictlist.iter().copied() {
        let r = &mut p.st[rinfo];
        if is_outer_join(sides.jointype) && r.is_pushed_down_in(&relids) {
            continue;
        }
        if !r.can_join || r.mergeopfamilies.is_empty() {
            // One that always holds or never does is not of the rows.
            others |= !matches!(r.clause, Node::Const(_));
            continue;
        }
        if !sides_match(r, &outer, &inner) || !can_be_turned(p, rinfo)? {
            others = true;
            continue;
        }
        update_classes(p.st, rinfo);
        let r = &p.st[rinfo];
        let constant = |ec: Option<EcId>| ec.is_some_and(|ec| p.st[ec].must_be_redundant());
        if constant(r.left_ec) || constant(r.right_ec) {
            others = true;
            continue;
        }
        found.push(rinfo);
    }
    // A row of the inner side without pairs has to be known by the merge alone.
    let needs_all = matches!(
        sides.jointype,
        JoinType::JoinRight | JoinType::JoinRightAnti | JoinType::JoinFull
    );
    Ok((found, !(needs_all && others)))
}

/// Whether the outer side of a condition is on the left, or the operator has one with the sides changed.
fn can_be_turned(p: &mut Planner<'_>, rinfo: RinfoId) -> SqlResult<bool> {
    let r = &p.st[rinfo];
    if r.outer_is_left {
        return Ok(true);
    }
    let Some((op, ..)) = two_args(&r.clause) else { return Ok(false) };
    let op = op.opno;
    Ok(commutator(p.s, op)?.is_valid())
}

/// What every try gives the same.
struct Try<'a> {
    sides: Sides,
    extra: &'a Extra,
    /// Whether each worker reads a part of the outer rows and all the inner ones.
    partial: bool,
}

impl Try<'_> {
    /// The bit of the paths nobody does a part of.
    fn alone(&self) -> u64 {
        if self.partial { 0 } else { pgs::CONSIDER_NONPARTIAL }
    }

    /// `add_path_precheck` or `add_partial_path_precheck`.
    fn is_worth(
        &self,
        p: &Planner<'_>,
        work: &Work,
        pathkeys: &[PathKey],
        req_outer: &Relids,
    ) -> bool {
        let joinrel = self.sides.joinrel;
        if self.partial {
            partial::is_worth_adding(p.st, joinrel, work, pathkeys)
        } else {
            is_worth_adding(p.st, joinrel, work, pathkeys, req_outer)
        }
    }

    /// Whether the outer joins worked out here leave these paths see the columns they need.
    fn is_visible(&self, p: &Planner<'_>, outer: PathId, inner: PathId) -> bool {
        !is_param_by(p.st, inner, &self.extra.ojrelids)
            && !is_param_by(p.st, outer, &self.extra.ojrelids)
    }

    /// Keeps a path once its last cost is known.
    fn finish(
        &self,
        p: &mut Planner<'_>,
        req_outer: &Relids,
        pathkeys: Vec<PathKey>,
        (work, mut kind, together): (Work, PathKind, bool),
    ) -> SqlResult<()> {
        let Sides { root, joinrel, .. } = self.sides;
        let (PathKind::Nest(join) | PathKind::Merge { join, .. } | PathKind::Hash { join, .. }) =
            &mut kind
        else {
            return Err(SqlError::internal("a path that is not of a join"));
        };
        let of = (join.outer, join.inner);
        let mut restrictinfo = std::mem::take(&mut join.restrictinfo);
        let sj = &self.extra.sjinfo;
        let info = joinrel_param_info(p, root, joinrel, of, sj, req_outer, &mut restrictinfo)?;
        join.restrictinfo = restrictinfo;
        let target = p.st[joinrel].reltarget.clone();
        let mut new = path(p, joinrel, target, kind);
        new.parallel_aware = together;
        new.parallel_safe &= p.st[of.0].parallel_safe && p.st[of.1].parallel_safe;
        new.parallel_workers = p.st[of.0].parallel_workers;
        new.param_info = info;
        new.pathkeys = pathkeys;
        match new.kind {
            PathKind::Nest(_) => final_nestloop(p, root, &mut new, work, self.extra)?,
            PathKind::Merge { .. } => final_mergejoin(p, root, &mut new, work, self.extra)?,
            _ => final_hashjoin(p, root, &mut new, work, self.extra)?,
        }
        if self.partial {
            partial::offer(p.st, new);
        } else {
            offer(p.st, new);
        }
        Ok(())
    }

    fn join(&self, outer: PathId, inner: PathId, restrictinfo: Vec<RinfoId>) -> JoinPath {
        JoinPath {
            jointype: self.sides.jointype,
            inner_unique: self.extra.inner_unique,
            outer,
            inner,
            restrictinfo,
        }
    }

    /// `try_nestloop_path`.
    fn nestloop(
        &self,
        p: &mut Planner<'_>,
        (outer, inner): (PathId, PathId),
        pathkeys: &[PathKey],
        mask: u64,
    ) -> SqlResult<()> {
        if !self.is_visible(p, outer, inner) {
            return Ok(());
        }
        let outer_rel = p.st[outer].parent;
        let outer_relids = p.st[outer_rel].of_top();
        let (of_outer, of_inner) = (p.st[outer].req_outer(), p.st[inner].req_outer());
        let req_outer = of_outer.union(&of_inner.difference(outer_relids));
        // A star: the inner side takes columns of this side and of others.
        let star = of_inner.overlaps(outer_relids) && !of_inner.is_subset(outer_relids);
        let useful = req_outer.overlaps(&self.extra.param_source_rels) || star;
        if !req_outer.is_empty() && (self.partial || !useful) {
            return Ok(());
        }
        let inside = of_inner.overlaps(outer_relids);
        if inside && !can_be_by_child(p.st, inner, outer_rel) {
            return Ok(());
        }
        let Sides { root, jointype, .. } = self.sides;
        let mask = mask | self.alone();
        let work = initial_nestloop(p, root, jointype, mask, (outer, inner), self.extra)?;
        if !self.is_worth(p, &work, pathkeys, &req_outer) {
            return Ok(());
        }
        let mut quals = self.extra.restrictlist.clone();
        if inside {
            // The inner side has looked at some already.
            let seen = clause_serials(p.st, inner);
            quals.retain(|r| !seen.contains(p.st[*r].rinfo_serial));
        }
        let kind = PathKind::Nest(self.join(outer, inner, quals));
        self.finish(p, &req_outer, pathkeys.to_vec(), (work, kind, false))
    }

    /// The relations a path that is not a nested loop needs columns of; `None` when it is not worth it.
    fn outside(&self, p: &Planner<'_>, outer: PathId, inner: PathId) -> Option<Relids> {
        if !self.is_visible(p, outer, inner) {
            return None;
        }
        let req_outer = p.st[outer].req_outer().union(&p.st[inner].req_outer());
        let useful = !self.partial && req_outer.overlaps(&self.extra.param_source_rels);
        let kept = req_outer.is_empty() || useful;
        kept.then_some(req_outer)
    }

    /// `try_mergejoin_path`.
    fn mergejoin(
        &self,
        p: &mut Planner<'_>,
        (outer, inner): (PathId, PathId),
        pathkeys: &[PathKey],
        clauses: Vec<RinfoId>,
        mut keys: SortKeys,
    ) -> SqlResult<()> {
        let Some(req_outer) = self.outside(p, outer, inner) else { return Ok(()) };
        if !keys.outer.is_empty() {
            keys.outer_presorted = pathkeys_count_contained_in(&keys.outer, &p.st[outer].pathkeys);
            if keys.outer_presorted == keys.outer.len() {
                keys.outer.clear();
            }
        }
        if pathkeys_contained_in(&keys.inner, &p.st[inner].pathkeys) {
            keys.inner.clear();
        }
        let Sides { root, jointype, .. } = self.sides;
        let work = initial_mergejoin(p, root, jointype, &clauses, (outer, inner), &keys)?;
        if !self.is_worth(p, &work, pathkeys, &req_outer) {
            return Ok(());
        }
        let kind = PathKind::Merge {
            join: self.join(outer, inner, self.extra.restrictlist.clone()),
            clauses,
            outersortkeys: keys.outer,
            innersortkeys: keys.inner,
            outer_presorted_keys: keys.outer_presorted,
            skip_mark_restore: false,
            materialize_inner: false,
        };
        self.finish(p, &req_outer, pathkeys.to_vec(), (work, kind, false))
    }

    /// `try_hashjoin_path`. With `together` each worker gives a part of the inner rows too.
    fn hashjoin(
        &self,
        p: &mut Planner<'_>,
        (outer, inner): (PathId, PathId),
        clauses: &[RinfoId],
        together: bool,
    ) -> SqlResult<()> {
        let Some(req_outer) = self.outside(p, outer, inner) else { return Ok(()) };
        let work = initial_hashjoin(p, clauses.len(), (outer, inner), self.extra, together);
        if !self.is_worth(p, &work, &[], &req_outer) {
            return Ok(());
        }
        let kind = PathKind::Hash {
            join: self.join(outer, inner, self.extra.restrictlist.clone()),
            clauses: clauses.to_vec(),
            num_batches: 0,
            inner_rows_total: 0.0,
        };
        self.finish(p, &req_outer, Vec::new(), (work, kind, together))
    }

    /// `generate_mergejoin_paths`: the merges of a path of the outer side as it comes.
    fn merges_of(
        &self,
        p: &mut Planner<'_>,
        outer: PathId,
        cheapest: PathId,
        use_all: bool,
        pathkeys: &[PathKey],
    ) -> SqlResult<()> {
        let outer_keys = p.st[outer].pathkeys.clone();
        let clauses = mergeclauses_for_outer(p.st, &outer_keys, &self.extra.mergeclauses);
        if (clauses.is_empty() && self.sides.jointype != JoinType::JoinFull)
            || (use_all && clauses.len() != self.extra.mergeclauses.len())
        {
            return Ok(());
        }
        let inner_keys = inner_keys_for_merge(p.st, self.sides.root, &clauses, &outer_keys)?;
        let keys = SortKeys { inner: inner_keys.clone(), ..SortKeys::default() };
        self.mergejoin(p, (outer, cheapest), pathkeys, clauses.clone(), keys)?;
        // The paths of the inner side that come in this order, or in the first part of it.
        let sorted = pathkeys_contained_in(&inner_keys, &p.st[cheapest].pathkeys);
        let (mut best_startup, mut best_total) =
            (sorted.then_some(cheapest), sorted.then_some(cheapest));
        let mut paths = p.st[self.sides.inner].pathlist.clone();
        paths.retain(|id| !self.partial || p.st[*id].parallel_safe);
        for count in (1..=inner_keys.len()).rev() {
            let trial = &inner_keys[..count];
            let better = |p: &Planner<'_>, best: Option<PathId>, by_startup: bool| {
                let found = cheapest_for_keys(p.st, &paths, trial, by_startup);
                found.filter(|id| {
                    let cost = |b: PathId| compare_costs(&p.st[*id], &p.st[b], by_startup);
                    best.is_none_or(|b| cost(b).is_lt())
                })
            };
            let trimmed = |p: &Planner<'_>| {
                if count < inner_keys.len() {
                    trim_for_inner(p.st, &clauses, trial)
                } else {
                    clauses.clone()
                }
            };
            if let Some(inner) = better(p, best_total, false) {
                let clauses = trimmed(p);
                self.mergejoin(p, (outer, inner), pathkeys, clauses, SortKeys::default())?;
                best_total = Some(inner);
            }
            if let Some(inner) = better(p, best_startup, true) {
                if Some(inner) != best_total {
                    let clauses = trimmed(p);
                    self.mergejoin(p, (outer, inner), pathkeys, clauses, SortKeys::default())?;
                }
                best_startup = Some(inner);
            }
            if use_all {
                break;
            }
        }
        Ok(())
    }
}

impl Try<'_> {
    /// The joins of a path of the outer side as it comes: the nested loops, if they can be, also with the inner rows that are
    /// kept, and the merges with the cheapest path of the inner side.
    fn outer(
        &self,
        p: &mut Planner<'_>,
        outer: PathId,
        (nested, cheapest): (Option<Option<PathId>>, Option<PathId>),
        use_all: bool,
    ) -> SqlResult<()> {
        let Sides { root, joinrel, inner, jointype, .. } = self.sides;
        let outer_keys = p.st[outer].pathkeys.clone();
        let pathkeys = join_keys(p.st, root, joinrel, jointype, &outer_keys);
        if let Some(kept) = nested {
            for inner_path in p.st[inner].cheapest_parameterized_paths.clone() {
                if self.partial && !p.st[inner_path].parallel_safe {
                    continue;
                }
                let paths = (outer, inner_path);
                self.nestloop(p, paths, &pathkeys, pgs::NESTLOOP_PLAIN)?;
                if let Some(cached) = get_memoize_path(p, self.sides, paths, self.extra)? {
                    let cached = p.st.add_path_node(cached);
                    self.nestloop(p, (outer, cached), &pathkeys, pgs::NESTLOOP_MEMOIZE)?;
                }
            }
            if let Some(kept) = kept {
                self.nestloop(p, (outer, kept), &pathkeys, pgs::NESTLOOP_MATERIALIZE)?;
            }
        }
        if let Some(cheapest) = cheapest {
            self.merges_of(p, outer, cheapest, use_all, &pathkeys)?;
        }
        Ok(())
    }
}

fn cheapest_total(p: &Planner<'_>, rel: RelId) -> SqlResult<PathId> {
    let path = p.st[rel].cheapest_total_path;
    path.ok_or_else(|| SqlError::internal("a relation without its best path"))
}

/// The best partial path of the outer side, when each worker can join a part of its rows with the inner side.
fn partial_outer(p: &Planner<'_>, sides: Sides) -> Option<PathId> {
    let joinrel = &p.st[sides.joinrel];
    let can = joinrel.consider_parallel && joinrel.lateral_relids.is_empty();
    p.st[sides.outer].partial_pathlist.first().copied().filter(|_| can)
}

/// Whether a worker would take for a row without pairs one that has them in the part of another one.
fn gives_inner(jointype: JoinType) -> bool {
    matches!(jointype, JoinType::JoinFull | JoinType::JoinRight | JoinType::JoinRightAnti)
}

/// The best path of the inner side a worker can do whole, of itself if it can or as `get_cheapest_parallel_safe_total_inner`.
fn safe_inner(p: &Planner<'_>, inner: RelId, best: Option<PathId>) -> Option<PathId> {
    best.filter(|id| p.st[*id].parallel_safe).or_else(|| {
        let of = |id: &PathId| p.st[*id].parallel_safe && p.st[*id].req_outer().is_empty();
        p.st[inner].pathlist.iter().copied().find(of)
    })
}

/// `sort_inner_and_outer`: merges with both sides sorted for it.
fn sort_both(p: &mut Planner<'_>, sides: Sides, extra: &Extra) -> SqlResult<()> {
    let Sides { root, joinrel, outer, inner, jointype } = sides;
    if extra.mergeclauses.is_empty() {
        return Ok(());
    }
    let paths = (cheapest_total(p, outer)?, cheapest_total(p, inner)?);
    if is_param_by(p.st, paths.0, &p.st[inner].known_as())
        || is_param_by(p.st, paths.1, &p.st[outer].known_as())
    {
        return Ok(());
    }
    let in_parts = partial_outer(p, sides).filter(|_| !gives_inner(jointype));
    let in_parts = in_parts.zip(safe_inner(p, inner, Some(paths.1)));
    let all = select_outer_keys(p.st, root, &extra.mergeclauses, joinrel)?;
    // Each key goes first once.
    for at in 0..all.len() {
        let mut outer_keys = all.clone();
        let first = outer_keys.remove(at);
        outer_keys.insert(0, first);
        let clauses = mergeclauses_for_outer(p.st, &outer_keys, &extra.mergeclauses);
        let inner_keys = inner_keys_for_merge(p.st, root, &clauses, &outer_keys)?;
        let pathkeys = join_keys(p.st, root, joinrel, jointype, &outer_keys);
        let keys = SortKeys { outer: outer_keys, inner: inner_keys, outer_presorted: 0 };
        let to = Try { sides, extra, partial: false };
        to.mergejoin(p, paths, &pathkeys, clauses.clone(), keys.clone())?;
        if let Some(paths) = in_parts {
            Try { partial: true, ..to }.mergejoin(p, paths, &pathkeys, clauses, keys)?;
        }
    }
    Ok(())
}

/// `ExecMaterializesOutput`: whether the node keeps its rows, so that to read them again costs little.
fn keeps_rows(path: &Path) -> bool {
    matches!(
        path.kind,
        PathKind::Material { .. }
            | PathKind::Sort { .. }
            | PathKind::Scan(
                PlainScan::Function
                    | PlainScan::TableFunc
                    | PlainScan::Cte
                    | PlainScan::NamedTuplestore
                    | PlainScan::WorkTable
            )
    )
}

/// `match_unsorted_outer`: the nested loops, and the merges with the outer side as it comes.
fn match_unsorted_outer(p: &mut Planner<'_>, sides: Sides, extra: &Extra) -> SqlResult<()> {
    let Sides { outer, inner, jointype, .. } = sides;
    let (can_nest, use_all) = match jointype {
        JoinType::JoinRightSemi => return Ok(()),
        JoinType::JoinInner | JoinType::JoinLeft | JoinType::JoinSemi | JoinType::JoinAnti => {
            (true, false)
        }
        JoinType::JoinRight | JoinType::JoinRightAnti | JoinType::JoinFull => (false, true),
        other => return Err(SqlError::internal(format!("unrecognized join type: {other:?}"))),
    };
    let mut cheapest = Some(cheapest_total(p, inner)?);
    if cheapest.is_some_and(|c| is_param_by(p.st, c, &p.st[outer].known_as())) {
        if was_made_unique(p.st, inner, &extra.sjinfo, jointype) {
            return Ok(());
        }
        cheapest = None;
    }
    let wanted = pgs::NESTLOOP_MATERIALIZE | pgs::CONSIDER_NONPARTIAL;
    let mut kept = None;
    if let Some(cheapest) = cheapest
        && can_nest
        && extra.pgs_mask & wanted == wanted
        && !keeps_rows(&p.st[cheapest])
    {
        let path = material(p, inner, cheapest);
        kept = Some(p.st.add_path_node(path));
    }
    let mut to = Try { sides, extra, partial: false };
    for outer_path in p.st[outer].pathlist.clone() {
        if is_param_by(p.st, outer_path, &p.st[inner].known_as()) {
            continue;
        }
        let inners = (can_nest.then_some(kept), cheapest);
        to.outer(p, outer_path, inners, use_all)?;
    }
    if partial_outer(p, sides).is_none() || gives_inner(jointype) {
        return Ok(());
    }
    to.partial = true;
    // `consider_parallel_nestloop` and `consider_parallel_mergejoin`.
    let best = cheapest_total(p, inner)?;
    let mut kept = None;
    if extra.pgs_mask & pgs::NESTLOOP_MATERIALIZE != 0
        && p.st[best].parallel_safe
        && !is_param_by(p.st, best, &p.st[outer].known_as())
        && !keeps_rows(&p.st[best])
    {
        let path = material(p, inner, best);
        kept = Some(p.st.add_path_node(path));
    }
    let cheapest = safe_inner(p, inner, cheapest);
    let partial = p.st[outer].partial_pathlist.clone();
    for outer_path in partial.iter().copied().filter(|_| can_nest) {
        to.outer(p, outer_path, (Some(kept), None), false)?;
    }
    for outer_path in partial {
        to.outer(p, outer_path, (None, cheapest), false)?;
    }
    Ok(())
}

/// `hash_inner_and_outer`: the joins with a table of the hashes of the inner side.
fn hash_inner(p: &mut Planner<'_>, sides: Sides, extra: &Extra) -> SqlResult<()> {
    let Sides { joinrel, outer, inner, jointype, .. } = sides;
    let relids = p.st[joinrel].relids.clone();
    let (outer_relids, inner_relids) = (p.st[outer].relids.clone(), p.st[inner].relids.clone());
    let (by_outer, by_inner) = (p.st[outer].known_as(), p.st[inner].known_as());
    let mut clauses = Vec::new();
    for rinfo in extra.restrictlist.iter().copied() {
        let r = &mut p.st[rinfo];
        if (is_outer_join(jointype) && r.is_pushed_down_in(&relids))
            || !r.can_join
            || !r.hashjoinoperator.is_valid()
            || !sides_match(r, &outer_relids, &inner_relids)
            || !can_be_turned(p, rinfo)?
        {
            continue;
        }
        clauses.push(rinfo);
    }
    if clauses.is_empty() {
        return Ok(());
    }
    let (total_outer, total_inner) = (cheapest_total(p, outer)?, cheapest_total(p, inner)?);
    if is_param_by(p.st, total_outer, &by_inner) || is_param_by(p.st, total_inner, &by_outer) {
        return Ok(());
    }
    let to = Try { sides, extra, partial: false };
    let startup = p.st[outer].cheapest_startup_path;
    if let Some(startup) = startup {
        to.hashjoin(p, (startup, total_inner), &clauses, false)?;
    }
    for outer_path in p.st[outer].cheapest_parameterized_paths.clone() {
        if is_param_by(p.st, outer_path, &by_inner) {
            continue;
        }
        for inner_path in p.st[inner].cheapest_parameterized_paths.clone() {
            let done = startup == Some(outer_path) && inner_path == total_inner;
            if done || is_param_by(p.st, inner_path, &by_outer) {
                continue;
            }
            to.hashjoin(p, (outer_path, inner_path), &clauses, false)?;
        }
    }
    let in_parts = partial_outer(p, sides).filter(|_| jointype != JoinType::JoinRightSemi);
    let Some(outer_path) = in_parts else { return Ok(()) };
    let to = Try { partial: true, ..to };
    let of_inner = p.st[inner].partial_pathlist.first().copied();
    if let Some(inner_path) = of_inner.filter(|_| p.s.guc.on("enable_parallel_hash", true)) {
        to.hashjoin(p, (outer_path, inner_path), &clauses, true)?;
    }
    if !gives_inner(jointype)
        && let Some(inner_path) = safe_inner(p, inner, Some(total_inner))
    {
        to.hashjoin(p, (outer_path, inner_path), &clauses, false)?;
    }
    Ok(())
}
