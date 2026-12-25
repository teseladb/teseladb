//! Translated from optimizer/util/relnode.c of the reference (see NOTICE): the relations of the joins and what the paths that
//! need columns of others give.

use std::rc::Rc;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{JoinType, Node, ROWID_VAR, RTEKind};

use super::childjoin::set_join_partitions;
use super::placeholder;
use super::relnode::NO_SECURITY;
use super::restrict::is_movable_into;
use super::width::clamp_width_est;
use crate::distributed::partial::is_safe;
use crate::foreign;
use crate::info::clause::SpecialJoinInfo;
use crate::info::path::{ParamPathInfo, PathKind};
use crate::info::rel::{RelKind, RelOptInfo};
use crate::info::{PathId, Planner, RelId, Relids, RinfoId, RootId, State};
use crate::path::clausesel::{Within, clauselist_selectivity};
use crate::path::cost_join::join_size;
use crate::path::ec_join::{has_relevant_eclass_joinclause, implied_by, join_implied_equalities};
use crate::selfuncs::clamp_row_est;

/// `build_join_rel`: the relation of a join, made the first time, and the conditions these two sides leave to it.
pub fn build_join_rel(
    p: &mut Planner<'_>,
    root: RootId,
    relids: &Relids,
    (outer, inner): (RelId, RelId),
    sj: &SpecialJoinInfo,
    pushed_down: &[SpecialJoinInfo],
) -> SqlResult<(RelId, Vec<RinfoId>)> {
    if let Some(known) = p.st.find_join_rel(root, relids) {
        let restrictlist = join_restrictlist(p, root, known, (outer, inner), sj)?;
        return Ok((known, restrictlist));
    }
    let (o, i) = (&p.st[outer], &p.st[inner]);
    let rel = RelOptInfo {
        kind: RelKind::Join,
        relids: relids.clone(),
        consider_startup: p.st[root].tuple_fraction > 0.0,
        pgs_mask: p.st.glob.default_pgs_mask,
        direct_lateral_relids: o.direct_lateral_relids.union(&i.direct_lateral_relids),
        lateral_relids: min_parameterization(relids, o, i),
        rtekind: RTEKind::RteJoin,
        rel_parallel_workers: -1,
        baserestrict_min_security: NO_SECURITY,
        ..RelOptInfo::default()
    };
    let rel = p.st.add_rel(rel);
    foreign::set_join(p, rel, (outer, inner));
    let full = sj.jointype == JoinType::JoinFull;
    add_tlist(p, root, rel, outer, (sj, pushed_down), full)?;
    add_tlist(p, root, rel, inner, (sj, pushed_down), sj.jointype != JoinType::JoinInner)?;
    placeholder::add_to_joinrel(p, root, rel, (outer, inner))?;
    p.st[rel].direct_lateral_relids = p.st[rel].direct_lateral_relids.difference(relids);
    let restrictlist = join_restrictlist(p, root, rel, (outer, inner), sj)?;
    p.st[rel].joininfo = join_joinlist(p.st, relids, outer, inner);
    p.st[rel].has_eclass_joins = has_relevant_eclass_joinclause(p.st, root, rel);
    let rows = (p.st[outer].rows, p.st[inner].rows);
    p.st[rel].rows = join_size(p, root, (rel, outer, inner), rows, sj, &restrictlist)?;
    set_join_partitions(p, root, rel, (outer, inner), sj.jointype, &restrictlist)?;
    if p.st[outer].consider_parallel && p.st[inner].consider_parallel {
        let clauses = restrictlist.iter().map(|r| p.st[*r].clause.clone());
        let mut exprs: Vec<Node> = clauses.collect();
        exprs.extend(p.st[rel].reltarget.exprs.iter().cloned());
        p.st[rel].consider_parallel = is_safe(p, root, &exprs)?;
    }
    let r = &mut p.st[root];
    r.join_rels.push(rel);
    r.join_rel_by_relids.insert(relids.clone(), rel);
    let level = r.join_cur_level;
    if let Some(level) = r.join_rel_level.get_mut(level) {
        level.push(rel);
    }
    Ok((rel, restrictlist))
}

/// `min_join_parameterization`: the relations whose columns any path of a join needs.
pub fn min_parameterization(relids: &Relids, outer: &RelOptInfo, inner: &RelOptInfo) -> Relids {
    outer.lateral_relids.union(&inner.lateral_relids).difference(relids)
}

/// `build_joinrel_tlist`: the columns of a side that are needed above the join, null where it makes them.
fn add_tlist(
    p: &mut Planner<'_>,
    root: RootId,
    joinrel: RelId,
    input: RelId,
    (sj, pushed_down): (&SpecialJoinInfo, &[SpecialJoinInfo]),
    can_null: bool,
) -> SqlResult<()> {
    let relids = p.st[joinrel].relids.clone();
    let mut width = i64::from(p.st[joinrel].reltarget.width);
    let done_here = sj.ojrelid != 0 && relids.contains(sj.ojrelid as usize);
    let full = sj.jointype == JoinType::JoinFull;
    // The outer joins that make null what is worked out in some relations.
    let nulling = |names: &Relids, already: &Relids| {
        let mut all = already.union(&sj.commute_above_r.intersect(&relids));
        if done_here
            && (names.is_subset(&sj.syn_righthand) || (full && names.is_subset(&sj.syn_lefthand)))
        {
            all.insert(sj.ojrelid as usize);
        }
        for other in pushed_down {
            if names.is_subset(&other.syn_righthand) {
                all.insert(other.ojrelid as usize);
            }
        }
        all
    };
    let mut exprs = Vec::new();
    for node in &p.st[input].reltarget.exprs {
        match node {
            Node::PlaceHolderVar(phv) => {
                let info = placeholder::find(p.st, root, phv)?;
                if info.ph_needed.is_subset(&relids) {
                    continue;
                }
                width += i64::from(info.ph_width);
                let mut phv = phv.clone();
                if can_null {
                    phv.phnullingrels = nulling(&phv.phrels, &phv.phnullingrels);
                }
                exprs.push(Node::PlaceHolderVar(phv));
            }
            Node::Var(var) if var.varno == ROWID_VAR => {
                let at = var.varattno as usize - 1;
                width += i64::from(p.st[root].row_identity_vars[at].rowidwidth);
                exprs.push(node.clone());
            }
            Node::Var(var) => {
                let base = &p.st[p.st[root].base_rel(var.varno)?];
                let at = (var.varattno - base.min_attr) as usize;
                if base.attr_needed[at].is_subset(&relids) {
                    continue;
                }
                width += i64::from(base.attr_widths[at]);
                let mut var = var.clone();
                if can_null {
                    let names = Relids::singleton(var.varno as usize);
                    var.varnullingrels = nulling(&names, &var.varnullingrels);
                }
                exprs.push(Node::Var(var));
            }
            other => {
                let message = format!("unexpected node type in rel targetlist: {}", other.tag());
                return Err(SqlError::internal(message));
            }
        }
    }
    let target = Rc::make_mut(&mut p.st[joinrel].reltarget);
    target.exprs.extend(exprs);
    target.width = clamp_width_est(width);
    Ok(())
}

/// `build_joinrel_restrictlist`: the conditions that can be looked at in a join and in none of its sides.
fn join_restrictlist(
    p: &mut Planner<'_>,
    root: RootId,
    joinrel: RelId,
    (outer, inner): (RelId, RelId),
    sj: &SpecialJoinInfo,
) -> SqlResult<Vec<RinfoId>> {
    let relids = p.st[joinrel].relids.clone();
    let outer_relids = p.st[outer].relids.clone();
    let both = outer_relids.union(&p.st[inner].relids);
    let mut result: Vec<RinfoId> = Vec::new();
    for rinfo in p.st[outer].joininfo.iter().chain(&p.st[inner].joininfo) {
        let r = &p.st[*rinfo];
        let clone = r.has_clone || r.is_clone;
        // Of the copies of one, the one for this order of the joins.
        let here = r.required_relids.is_subset(&relids)
            && (!clone
                || (r.required_relids.is_subset(&both) && !r.incompatible_relids.overlaps(&both)));
        if here && !result.contains(rinfo) {
            result.push(*rinfo);
        }
    }
    let implied = join_implied_equalities(p, root, &relids, &outer_relids, inner, sj.ojrelid != 0)?;
    result.extend(implied);
    Ok(result)
}

/// `build_joinrel_joinlist`: the conditions that need more relations.
fn join_joinlist(st: &State, relids: &Relids, outer: RelId, inner: RelId) -> Vec<RinfoId> {
    let mut result: Vec<RinfoId> = Vec::new();
    for rinfo in st[outer].joininfo.iter().chain(&st[inner].joininfo) {
        if !st[*rinfo].required_relids.is_subset(relids) && !result.contains(rinfo) {
            result.push(*rinfo);
        }
    }
    result
}

/// `find_param_path_info`.
fn known_info(st: &State, rel: RelId, req_outer: &Relids) -> Option<Rc<ParamPathInfo>> {
    st[rel].ppilist.iter().find(|i| i.req_outer == *req_outer).cloned()
}

fn keep_info(st: &mut State, rel: RelId, info: ParamPathInfo) -> Option<Rc<ParamPathInfo>> {
    let info = Rc::new(info);
    st[rel].ppilist.push(info.clone());
    Some(info)
}

/// Those of the conditions of a relation that go to a path with these columns of others. A condition with copies goes once.
fn movable_clauses(
    st: &State,
    rel: RelId,
    and_req: &Relids,
    below: &dyn Fn(RinfoId) -> bool,
) -> (Vec<RinfoId>, Relids) {
    let (mut clauses, mut serials) = (Vec::new(), Relids::new());
    for id in &st[rel].joininfo {
        let r = &st[*id];
        if !is_movable_into(r, &st[rel].relids, and_req) || below(*id) {
            continue;
        }
        if (r.has_clone || r.is_clone)
            && (r.incompatible_relids.overlaps(and_req) || serials.contains(r.rinfo_serial))
        {
            continue;
        }
        clauses.push(*id);
        serials.insert(r.rinfo_serial);
    }
    (clauses, serials)
}

/// `get_baserel_parampathinfo`: what the paths of a relation of the `FROM` give with the columns of some others.
pub fn baserel_param_info(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    req_outer: &Relids,
) -> SqlResult<Option<Rc<ParamPathInfo>>> {
    if req_outer.is_empty() {
        return Ok(None);
    }
    if let Some(known) = known_info(p.st, rel, req_outer) {
        return Ok(Some(known));
    }
    let and_req = p.st[rel].relids.union(req_outer);
    let (mut clauses, mut serials) = movable_clauses(p.st, rel, &and_req, &|_| false);
    let implied = join_implied_equalities(p, root, &and_req, req_outer, rel, false)?;
    for rinfo in &implied {
        serials.insert(p.st[*rinfo].rinfo_serial);
    }
    clauses.extend(implied);
    // `get_parameterized_baserel_size`.
    let mut all = clauses.clone();
    all.extend(&p.st[rel].baserestrictinfo);
    let within = Within { var_relid: p.st[rel].relid, ..Within::SCAN };
    let part = clauselist_selectivity(p, root, &all, within)?;
    let rows = clamp_row_est(p.st[rel].tuples * part).min(p.st[rel].rows);
    let info = ParamPathInfo { req_outer: req_outer.clone(), rows, clauses, serials };
    Ok(keep_info(p.st, rel, info))
}

/// `get_joinrel_parampathinfo`: the same for a path of a join, with the conditions it has to look at, `restrictlist` and
/// those of the others that none of its sides has seen.
pub fn joinrel_param_info(
    p: &mut Planner<'_>,
    root: RootId,
    joinrel: RelId,
    (outer, inner): (PathId, PathId),
    sj: &SpecialJoinInfo,
    req_outer: &Relids,
    restrictlist: &mut Vec<RinfoId>,
) -> SqlResult<Option<Rc<ParamPathInfo>>> {
    if req_outer.is_empty() {
        return Ok(None);
    }
    let and_req = p.st[joinrel].relids.union(req_outer);
    let side = |path: PathId| {
        let path = &p.st[path];
        let relids = p.st[path.parent].relids.clone();
        // One without parameters has seen none.
        let seen = path.param_info.as_ref().map(|i| relids.union(&i.req_outer));
        (relids, seen.unwrap_or_default())
    };
    let (of_outer, of_inner) = (side(outer), side(inner));
    let into = |st: &State, rinfo: RinfoId, side: &(Relids, Relids)| {
        is_movable_into(&st[rinfo], &side.0, &side.1)
    };
    let below = |r: RinfoId| into(p.st, r, &of_outer) || into(p.st, r, &of_inner);
    let (mut clauses, _) = movable_clauses(p.st, joinrel, &and_req, &below);
    let mut dropped = Vec::new();
    for rinfo in join_implied_equalities(p, root, &and_req, req_outer, joinrel, false)? {
        if into(p.st, rinfo, &of_outer) {
            continue;
        }
        if into(p.st, rinfo, &of_inner) {
            dropped.extend(p.st[rinfo].left_ec);
            continue;
        }
        clauses.push(rinfo);
    }
    if !dropped.is_empty() {
        // The inner side sees that it is equal to the others, and maybe nobody that the outer one is.
        let (outer_rel, real) = (p.st[outer].parent, of_outer.0.union(req_outer));
        for rinfo in implied_by(p, root, &dropped, &real, req_outer, outer_rel)? {
            if !into(p.st, rinfo, &of_outer) && !clauses.contains(&rinfo) {
                clauses.push(rinfo);
            }
        }
    }
    clauses.append(restrictlist);
    *restrictlist = clauses;
    if let Some(known) = known_info(p.st, joinrel, req_outer) {
        return Ok(Some(known));
    }
    let (o, i) = (&p.st[outer], &p.st[inner]);
    let (rels, rows) = ((joinrel, o.parent, i.parent), (o.rows, i.rows));
    let rows = join_size(p, root, rels, rows, sj, restrictlist)?.min(p.st[joinrel].rows);
    let info = ParamPathInfo { req_outer: req_outer.clone(), rows, ..ParamPathInfo::default() };
    Ok(keep_info(p.st, joinrel, info))
}

/// `get_appendrel_parampathinfo`: only which relations it needs, as each part has its own conditions.
pub fn appendrel_param_info(
    st: &mut State,
    rel: RelId,
    req_outer: &Relids,
) -> Option<Rc<ParamPathInfo>> {
    if req_outer.is_empty() {
        return None;
    }
    let known = st[rel].ppilist.iter().find(|info| info.req_outer == *req_outer);
    if let Some(known) = known {
        return Some(known.clone());
    }
    let info = ParamPathInfo { req_outer: req_outer.clone(), ..ParamPathInfo::default() };
    let info = Rc::new(info);
    st[rel].ppilist.push(info.clone());
    Some(info)
}

/// `get_param_path_clause_serials`: the conditions of other relations a path has looked at, by their number.
pub fn clause_serials(st: &State, path: PathId) -> Relids {
    let path = &st[path];
    let Some(info) = &path.param_info else { return Relids::new() };
    match &path.kind {
        PathKind::Nest(join) | PathKind::Merge { join, .. } | PathKind::Hash { join, .. } => {
            let own: Relids = join.restrictinfo.iter().map(|r| st[*r].rinfo_serial).collect();
            own.union(&clause_serials(st, join.outer)).union(&clause_serials(st, join.inner))
        }
        PathKind::Append { subpaths, .. } => {
            let mut all = subpaths.iter().map(|sub| clause_serials(st, *sub));
            let first = all.next().unwrap_or_default();
            all.fold(first, |common, sub| common.intersect(&sub))
        }
        PathKind::Material { subpath }
        | PathKind::Memoize { subpath, .. }
        | PathKind::Projection { subpath, .. }
        | PathKind::Sort { subpath }
        | PathKind::IncrementalSort { subpath, .. }
        | PathKind::Unique { subpath, .. }
        | PathKind::Agg { subpath, .. }
        | PathKind::GroupingSets { subpath, .. } => clause_serials(st, *subpath),
        _ => info.serials.clone(),
    }
}
