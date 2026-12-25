//! The joins that are done in the other server: `GetForeignJoinPaths`.

use std::rc::Rc;

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{CmdType, JoinType, Node};
use teseladb_rel_plan::foreign::{ForeignJoin, ForeignPath, foreign_path};
use teseladb_rel_plan::info::path::{JoinPath, Path, PathKind};
use teseladb_rel_plan::info::{PathId, Planner, RelId, Relids, RinfoId, RootId, State};
use teseladb_rel_plan::path::clausesel::{Within, clauselist_selectivity};
use teseladb_rel_plan::path::keys::{pathkeys_contained_in, pathkeys_count_contained_in};
use teseladb_rel_plan::path::make::offer;
use teseladb_rel_plan::util::restrict::rinfos_cost;
use teseladb_rel_plan::util::var::{Pull, PullFlags, pull_var_clauses};

use super::super::deparse::is_safe;
use super::super::deparse::join_name;
use super::super::info::{Info, Sides, change, info, keep, known};
use super::base::ordered_paths;
use super::cost::estimate;

/// `merge_fdw_options`: the options of a join or of a step above, from those of its sides.
pub fn merge(info: &mut Info, outer: &Info, inner: Option<&Info>) {
    info.fdw_startup_cost = outer.fdw_startup_cost;
    info.fdw_tuple_cost = outer.fdw_tuple_cost;
    info.shippable = outer.shippable.clone();
    info.use_remote_estimate =
        outer.use_remote_estimate || inner.is_some_and(|i| i.use_remote_estimate);
    info.fetch_size = outer.fetch_size.max(inner.map_or(0, |i| i.fetch_size));
    info.async_capable = outer.async_capable || inner.is_some_and(|i| i.async_capable);
}

/// `semijoin_target_ok`: whether nothing above names a column of the right side, which is inside an `EXISTS`.
fn is_target_safe(p: &Planner<'_>, join: &ForeignJoin<'_>) -> SqlResult<bool> {
    let flags = PullFlags { placeholders: Pull::Include, ..PullFlags::default() };
    let vars = pull_var_clauses(&p.st[join.joinrel].reltarget.exprs, flags)?;
    let inner = &p.st[join.inner].relids;
    Ok(!vars.iter().any(|v| matches!(v, Node::Var(v) if inner.contains(v.varno as usize))))
}

/// `GetExistingLocalJoinPath`: a way to do the join here, all of it with rows of this side, to look at a row again.
fn local_path(st: &mut State, joinrel: RelId) -> Option<PathId> {
    let mut found = None;
    for id in st[joinrel].pathlist.clone() {
        let is_join = matches!(
            st[id].kind,
            PathKind::Nest(_) | PathKind::Merge { .. } | PathKind::Hash { .. }
        );
        if is_join && st[id].param_info.is_none() {
            found = Some(st[id].clone());
            break;
        }
    }
    let mut path = found?;
    replace_sides(st, &mut path)?;
    Some(st.add_path_node(path))
}

/// What does here the same as a side that is a join done there.
fn instead(st: &State, side: PathId) -> Option<Option<PathId>> {
    match &st[side].kind {
        PathKind::Foreign(kept) if st[st[side].parent].is_join() => Some(kept.outer),
        _ => None,
    }
}

fn replace_sides(st: &State, path: &mut Path) -> Option<()> {
    let sides = |join: &JoinPath| (instead(st, join.outer), instead(st, join.inner));
    match &mut path.kind {
        PathKind::Nest(join) | PathKind::Hash { join, .. } => {
            let (outer, inner) = sides(join);
            join.outer = outer.unwrap_or(Some(join.outer))?;
            join.inner = inner.unwrap_or(Some(join.inner))?;
        }
        PathKind::Merge { join, outersortkeys, innersortkeys, outer_presorted_keys, .. } => {
            let (outer, inner) = sides(join);
            if let Some(outer) = outer {
                join.outer = outer?;
                let given = &st[join.outer].pathkeys;
                if !outersortkeys.is_empty() {
                    *outer_presorted_keys = pathkeys_count_contained_in(outersortkeys, given);
                    if *outer_presorted_keys == outersortkeys.len() {
                        outersortkeys.clear();
                    }
                }
            }
            if let Some(inner) = inner {
                join.inner = inner?;
                if pathkeys_contained_in(innersortkeys, &st[join.inner].pathkeys) {
                    innersortkeys.clear();
                }
            }
        }
        _ => return None,
    }
    Some(())
}

/// The conditions of a join as they are divided: those of the join itself, and those on its rows there and here.
struct Conditions {
    join: Vec<RinfoId>,
    there: Vec<RinfoId>,
    here: Vec<RinfoId>,
}

/// Divides the conditions; `None` when the join needs one that cannot be sent.
fn divide(p: &mut Planner<'_>, join: &ForeignJoin<'_>) -> SqlResult<Option<Conditions>> {
    let is_outer =
        matches!(join.jointype, JoinType::JoinLeft | JoinType::JoinFull | JoinType::JoinRight);
    let relids = p.st[join.joinrel].relids.clone();
    let mut found = Conditions { join: Vec::new(), there: Vec::new(), here: Vec::new() };
    for rinfo in join.restrictlist.iter().copied() {
        let clause = p.st[rinfo].clause.clone();
        let goes = is_safe(p, join.joinrel, &clause)?;
        if is_outer && !p.st[rinfo].is_pushed_down_in(&relids) {
            if !goes {
                return Ok(None);
            }
            found.join.push(rinfo);
        } else if goes {
            found.there.push(rinfo);
        } else {
            found.here.push(rinfo);
        }
    }
    Ok(Some(found))
}

/// Whether some placeholder has to be worked out inside the join, which the text of the statement cannot do.
fn has_inner_placeholder(p: &Planner<'_>, root: RootId, joinrel: RelId) -> bool {
    let r = &p.st[joinrel];
    let relids = if r.is_other() { &r.top_parent_relids } else { &r.relids };
    p.st[root]
        .placeholder_list
        .iter()
        .any(|ph| ph.ph_eval_at.is_subset(relids) && !relids.is_subset(&ph.ph_eval_at))
}

/// `foreign_join_ok`: whether the join can be done there. It keeps what is found of it.
fn can_be_there(p: &mut Planner<'_>, root: RootId, join: &ForeignJoin<'_>) -> SqlResult<bool> {
    let kind = join.jointype;
    let is_known = matches!(
        kind,
        JoinType::JoinInner
            | JoinType::JoinLeft
            | JoinType::JoinRight
            | JoinType::JoinFull
            | JoinType::JoinSemi
    );
    if !is_known || (kind == JoinType::JoinSemi && !is_target_safe(p, join)?) {
        return Ok(false);
    }
    let (Some(o), Some(i)) = (known(p, join.outer), known(p, join.inner)) else {
        return Ok(false);
    };
    // The conditions looked at here have to be so before the join.
    if !o.is_safe || !i.is_safe || !o.local_conds.is_empty() || !i.local_conds.is_empty() {
        return Ok(false);
    }
    // What can be sent depends on the options.
    change(p, join.joinrel, |info| {
        info.server = o.server.clone();
        merge(info, &o, Some(&i));
    })?;
    let Some(conditions) = divide(p, join)? else { return Ok(false) };
    if has_inner_placeholder(p, root, join.joinrel) {
        return Ok(false);
    }
    let (outer, inner) = (p.st[join.outer].relids.clone(), p.st[join.inner].relids.clone());
    let name = format!("({}) {} JOIN ({})", o.name, join_name(kind)?, i.name);
    let index = p.st[root].parse.rtable.len() + p.st[root].join_rels.len();
    let of = Sides { outer: join.outer, inner: join.inner, kind, subquery: (false, false) };
    change(p, join.joinrel, |info| {
        join_sides(info, conditions, of, (&o, &outer), (&i, &inner));
        info.is_safe = true;
        info.user = match info.use_remote_estimate {
            true if o.use_remote_estimate => o.user.clone(),
            true => i.user.clone(),
            false => None,
        };
        (info.retrieved_rows, info.rel_startup_cost, info.rel_total_cost) = (-1.0, -1.0, -1.0);
        info.name = name;
        info.relation_index = index as i32;
    })?;
    Ok(true)
}

/// Brings up the conditions of the sides where the rows are the same, for the text not to need a subquery at each join.
fn join_sides(
    info: &mut Info,
    mut c: Conditions,
    mut of: Sides,
    (o, outer): (&Info, &Relids),
    (i, inner): (&Info, &Relids),
) {
    let mut lower = o.lower_subquery_rels.union(&i.lower_subquery_rels);
    let mut hidden = o.hidden_subquery_rels.union(&i.hidden_subquery_rels);
    // The columns of a side with a semijoin cannot be named from above.
    let (o_named, i_named) = (o.hidden_subquery_rels.is_empty(), i.hidden_subquery_rels.is_empty());
    match of.kind {
        JoinType::JoinLeft => {
            c.join.extend(i.remote_conds.iter().filter(|_| i_named));
            c.there.extend(o.remote_conds.iter().filter(|_| o_named));
        }
        JoinType::JoinRight => {
            c.join.extend(o.remote_conds.iter().filter(|_| o_named));
            c.there.extend(i.remote_conds.iter().filter(|_| i_named));
        }
        JoinType::JoinSemi => {
            c.join.extend(&i.remote_conds);
            c.join.append(&mut c.there);
            c.there = o.remote_conds.clone();
            hidden = hidden.union(inner);
        }
        // Each side can be null in the rows of the other: its conditions go inside.
        JoinType::JoinFull => {
            of.subquery = (!o.remote_conds.is_empty(), !i.remote_conds.is_empty());
        }
        // All the conditions of an inner join are alike.
        _ => {
            c.there.extend(&i.remote_conds);
            c.there.extend(&o.remote_conds);
            c.join = std::mem::take(&mut c.there);
        }
    }
    if matches!(of.kind, JoinType::JoinLeft | JoinType::JoinRight | JoinType::JoinFull) {
        of.subquery = (of.subquery.0 || !o_named, of.subquery.1 || !i_named);
    }
    for (is_subquery, relids) in [(of.subquery.0, outer), (of.subquery.1, inner)] {
        if is_subquery {
            lower = lower.union(relids);
        }
    }
    (info.joinclauses, info.remote_conds, info.local_conds) = (c.join, c.there, c.here);
    (info.lower_subquery_rels, info.hidden_subquery_rels) = (lower, hidden);
    info.sides = Some(of);
}

/// `GetForeignJoinPaths`
pub fn paths(p: &mut Planner<'_>, root: RootId, join: &ForeignJoin<'_>) -> SqlResult<()> {
    let rel = join.joinrel;
    if known(p, rel).is_some() || !p.st[rel].lateral_relids.is_empty() {
        return Ok(());
    }
    // It is not looked at again with its sides in the other order.
    keep(p, rel, Info::default());
    let r = &p.st[root];
    let looks_again = matches!(r.parse.command_type, CmdType::CmdDelete | CmdType::CmdUpdate)
        || !r.row_marks.is_empty();
    let epq = if looks_again {
        let path = local_path(p.st, rel);
        if path.is_none() {
            return Ok(());
        }
        path
    } else {
        None
    };
    if !can_be_there(p, root, join)? {
        return Ok(());
    }
    let kept = info(p, rel)?;
    let local_conds_sel = clauselist_selectivity(p, root, &kept.local_conds, Within::SCAN)?;
    let local_conds_cost = rinfos_cost(p, root, &kept.local_conds)?;
    let within =
        Within { var_relid: 0, jointype: join.jointype, sjinfo: Some(join.sjinfo), ..Within::SCAN };
    let joinclause_sel = match kept.use_remote_estimate {
        true => 0.0,
        false => clauselist_selectivity(p, root, &kept.joinclauses, within)?,
    };
    change(p, rel, |info| {
        (info.local_conds_sel, info.local_conds_cost) = (local_conds_sel, local_conds_cost);
        info.joinclause_sel = joinclause_sel;
    })?;
    let e = estimate(p, root, rel, &[], &[], None)?;
    change(p, rel, |info| e.keep(info))?;
    let r = &mut p.st[rel];
    r.rows = e.rows;
    Rc::make_mut(&mut r.reltarget).width = e.width;
    let restrictinfo = join.restrictlist.to_vec();
    let of = ForeignPath { outer: epq, restrictinfo, private: Vec::new() };
    let path = foreign_path(p, root, rel, None, e.costs(Vec::new()), &Relids::new(), of)?;
    offer(p.st, path);
    ordered_paths(p, root, rel, epq, join.restrictlist)
}
