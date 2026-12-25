//! Translated from `remove_useless_outer_joins` and `reduce_unique_semijoins` of optimizer/plan/analyzejoins.c of the
//! reference (see NOTICE): the joins that change nothing, and the semijoins that are plain joins.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, FromExpr, INVALID_VAR, JoinType, Node};

use crate::info::clause::SpecialJoinInfo;
use crate::info::{Planner, Relids, RootId, Seen};
use crate::path::ec_join::join_implied_equalities;
use crate::path::unique::{is_distinct_for, is_inner_unique, supports_distinctness};
use crate::prep::jointree::{relids_in_jointree, unknown};
use crate::util::manip::change_var_nodes;
use crate::util::restrict::sides_match;
use crate::util::var::pull_varnos;

/// `remove_useless_outer_joins`: whether some was removed.
pub fn remove_useless_outer_joins(p: &mut Planner<'_>, root: RootId) -> SqlResult<bool> {
    let mut removed = Relids::new();
    for id in p.st[root].join_info_list.clone() {
        let sj = p.st[id].clone();
        let Some(inner) = removable(p, root, &sj)? else { continue };
        let mut found = 0;
        if let Some(from) = &mut p.st[root].parse.jointree {
            remove_from(from, sj.ojrelid, &mut found)?;
        }
        if found != 1 {
            let message = format!("failed to find join {} in jointree", sj.ojrelid);
            return Err(SqlError::internal(message));
        }
        removed.insert(inner);
        removed.insert(sj.ojrelid as usize);
        let rte = p.st[root].rte_mut(inner as i32)?;
        rte.subquery = None;
        rte.tablesample = None;
        rte.security_quals = Vec::new();
    }
    for relid in removed.iter() {
        renumber_relation(p, root, relid as i32, INVALID_VAR)?;
    }
    Ok(!removed.is_empty())
}

/// Changes a relation for another one in the query, or for none.
pub(super) fn renumber_relation(
    p: &mut Planner<'_>,
    root: RootId,
    from: i32,
    to: i32,
) -> SqlResult<()> {
    let r = &mut p.st[root];
    let mut query: Node = std::mem::take(&mut r.parse).into();
    let result = change_var_nodes(&mut query, from, to, 0);
    if let Node::Query(query) = query {
        r.parse = *query;
    }
    result?;
    // What is known of the aggregates has its own copy of them.
    let aggregates = r.agginfos.iter_mut().flat_map(|info| &mut info.aggrefs);
    let states =
        r.aggtransinfos.iter_mut().flat_map(|info| info.args.iter_mut().chain(&mut info.aggfilter));
    for node in r.processed_tlist.iter_mut().chain(aggregates).chain(states) {
        change_var_nodes(node, from, to, 0)?;
    }
    for info in &mut r.append_rel_list {
        for node in &mut info.translated_vars {
            change_var_nodes(node, from, to, 0)?;
        }
    }
    Ok(())
}

/// `join_is_removable`: the inner relation of a left join that gives nothing and has at most one row for each of the outer.
fn removable(p: &mut Planner<'_>, root: RootId, sj: &SpecialJoinInfo) -> SqlResult<Option<usize>> {
    let Some(inner) = sj.syn_righthand.single() else { return Ok(None) };
    if sj.jointype != JoinType::JoinLeft || inner as i32 == p.st[root].parse.result_relation {
        return Ok(None);
    }
    let rel = p.st[root].base_rel(inner as i32)?;
    if !supports_distinctness(p, root, rel)? {
        return Ok(None);
    }
    let inputs = sj.min_lefthand.union(&sj.min_righthand);
    let mut join = inputs.clone();
    join.insert(sj.ojrelid as usize);
    if p.st[rel].attr_needed.iter().any(|needed| !needed.is_subset(&inputs)) {
        return Ok(None);
    }
    let own = p.st[rel].relids.clone();
    for info in &p.st[root].placeholder_list {
        if info.ph_lateral.overlaps(&own) {
            return Ok(None);
        }
        if !info.ph_eval_at.overlaps(&own) || info.ph_needed.is_subset(&inputs) {
            continue;
        }
        let expr = info.ph_var.phexpr.as_ref().unwrap_or(&Node::Null);
        if !info.ph_eval_at.contains(sj.ojrelid as usize)
            || !sj.min_lefthand.overlaps(&info.ph_eval_at)
            || pull_varnos(Some(&Seen { st: p.st, root }), expr)?.overlaps(&own)
        {
            return Ok(None);
        }
    }
    let mut clauses = Vec::new();
    for rinfo in p.st[rel].joininfo.clone() {
        let r = &mut p.st[rinfo];
        // One of another join that cannot be before this one says nothing of its rows.
        if r.is_clone
            || r.is_pushed_down_in(&join)
            || !r.can_join
            || r.mergeopfamilies.is_empty()
            || !sides_match(r, &sj.min_lefthand, &own)
        {
            continue;
        }
        clauses.push(rinfo);
    }
    Ok(is_distinct_for(p, root, rel, &clauses)?.map(|_| inner))
}

/// `remove_join_from_jointree`: leaves the outer side of a join in its place.
fn remove(node: Node, join: i32, found: &mut usize) -> SqlResult<Node> {
    match node {
        Node::Null | Node::RangeTblRef(_) => Ok(node),
        Node::FromExpr(mut from) => {
            remove_from(&mut from, join, found)?;
            Ok(Node::FromExpr(from))
        }
        Node::JoinExpr(mut expr) => {
            if expr.rtindex == join {
                *found += 1;
                return Ok(expr.larg.unwrap_or_default());
            }
            for side in expr.larg.iter_mut().chain(&mut expr.rarg) {
                *side = remove(std::mem::take(side), join, found)?;
            }
            Ok(Node::JoinExpr(expr))
        }
        other => Err(unknown(&other)),
    }
}

fn remove_from(from: &mut FromExpr, join: i32, found: &mut usize) -> SqlResult<()> {
    for node in &mut from.fromlist {
        *node = remove(std::mem::take(node), join, found)?;
    }
    Ok(())
}

/// `reduce_unique_semijoins`: a semijoin whose inner relation has at most one row for each of the outer is a plain join, that
/// can be done in more ways. Whether some was changed.
pub fn reduce_unique_semijoins(p: &mut Planner<'_>, root: RootId) -> SqlResult<bool> {
    let mut changed = false;
    for id in p.st[root].join_info_list.clone() {
        let sj = p.st[id].clone();
        let Some(inner) = sj.syn_righthand.single() else { continue };
        if sj.jointype != JoinType::JoinSemi {
            continue;
        }
        let rel = p.st[root].base_rel(inner as i32)?;
        if !supports_distinctness(p, root, rel)? {
            continue;
        }
        let join = sj.min_lefthand.union(&sj.min_righthand);
        let mut clauses = join_implied_equalities(p, root, &join, &sj.min_lefthand, rel, false)?;
        clauses.extend(&p.st[rel].joininfo);
        let of = (&join, &sj.min_lefthand);
        if !is_inner_unique(p, root, of, rel, JoinType::JoinSemi, &clauses, true)? {
            continue;
        }
        let from = p.st[root].parse.jointree.as_mut();
        if !from.map_or(Ok(false), |from| reduce_in(&mut from.fromlist, &sj.syn_righthand))? {
            return Err(SqlError::internal("failed to find semijoin in jointree"));
        }
        changed = true;
    }
    Ok(changed)
}

/// `reduce_semijoin_in_jointree`.
fn reduce_in<'a>(
    nodes: impl IntoIterator<Item = &'a mut Node>,
    right: &Bitmapset,
) -> SqlResult<bool> {
    for node in nodes {
        let found = match node {
            Node::Null | Node::RangeTblRef(_) => false,
            Node::FromExpr(from) => reduce_in(&mut from.fromlist, right)?,
            Node::JoinExpr(join) => {
                let inner = join.rarg.as_ref().unwrap_or(&Node::Null);
                if join.jointype == JoinType::JoinSemi
                    && relids_in_jointree(inner, true, false)? == *right
                {
                    join.jointype = JoinType::JoinInner;
                    return Ok(true);
                }
                let sides: Vec<_> = join.larg.iter_mut().chain(&mut join.rarg).collect();
                reduce_in(sides, right)?
            }
            other => return Err(unknown(other)),
        };
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_nodes::{JoinExpr, RangeTblRef};

    fn rel(rtindex: i32) -> Node {
        RangeTblRef { rtindex }.into()
    }

    fn join(jointype: JoinType, larg: Node, rarg: Node, rtindex: i32) -> Node {
        let (larg, rarg) = (Some(larg), Some(rarg));
        JoinExpr { jointype, larg, rarg, rtindex, ..JoinExpr::default() }.into()
    }

    #[test]
    fn a_join_that_goes_away_leaves_its_outer_side() {
        let inside = join(JoinType::JoinLeft, rel(1), rel(2), 5);
        let tree = join(JoinType::JoinInner, inside, rel(3), 6);
        let mut from = FromExpr { fromlist: vec![tree], quals: None };
        let mut found = 0;
        remove_from(&mut from, 5, &mut found).unwrap();
        assert_eq!(found, 1);
        assert_eq!(from.fromlist, [join(JoinType::JoinInner, rel(1), rel(3), 6)]);
    }

    #[test]
    fn a_semijoin_is_found_by_its_inner_side() {
        let mut nodes = [join(JoinType::JoinSemi, rel(1), rel(2), 0)];
        assert_eq!(reduce_in(&mut nodes, &Bitmapset::singleton(3)), Ok(false));
        assert_eq!(reduce_in(&mut nodes, &Bitmapset::singleton(2)), Ok(true));
        assert_eq!(nodes, [join(JoinType::JoinInner, rel(1), rel(2), 0)]);
    }
}
