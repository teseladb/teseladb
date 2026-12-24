//! Translated from the second half of optimizer/path/pathkeys.c of the reference (see NOTICE): the orders that serve to join
//! by merging, and which conditions each lets merge.

use std::cmp::Ordering;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{CompareType, JoinType};

use super::ec_join::useful_for_merging;
use super::keys::{canonical, is_redundant, pathkeys_contained_in, truncate_useless};
use super::make::compare_costs;
use crate::info::clause::{PathKey, RestrictInfo};
use crate::info::{EcId, PathId, RelId, Relids, RinfoId, RootId, State};

fn last_merged(st: &State, mut ec: EcId) -> EcId {
    while let Some(into) = st[ec].merged {
        ec = into;
    }
    ec
}

/// `update_mergeclause_eclasses`: the class of each side of a condition, once others were joined to it.
pub fn update_classes(st: &mut State, rinfo: RinfoId) {
    let (left, right) = (st[rinfo].left_ec, st[rinfo].right_ec);
    let (left, right) = (left.map(|ec| last_merged(st, ec)), right.map(|ec| last_merged(st, ec)));
    let r = &mut st[rinfo];
    (r.left_ec, r.right_ec) = (left, right);
}

/// The classes of the outer and of the inner side of a condition.
fn sides(r: &RestrictInfo) -> (Option<EcId>, Option<EcId>) {
    if r.outer_is_left { (r.left_ec, r.right_ec) } else { (r.right_ec, r.left_ec) }
}

/// `find_mergeclauses_for_outer_pathkeys`: the conditions that can merge rows in an order, in that order.
pub fn mergeclauses_for_outer(
    st: &mut State,
    keys: &[PathKey],
    clauses: &[RinfoId],
) -> Vec<RinfoId> {
    clauses.iter().for_each(|r| update_classes(st, *r));
    let mut found = Vec::new();
    for key in keys {
        let before = found.len();
        found.extend(clauses.iter().filter(|r| sides(&st[**r]).0 == Some(key.ec)));
        // The order after a key without conditions is of no use.
        if found.len() == before {
            break;
        }
    }
    found
}

/// `select_outer_pathkeys_for_merge`: the order to sort the outer side in, that serves for the most after it.
pub fn select_outer_keys(
    st: &mut State,
    root: RootId,
    clauses: &[RinfoId],
    joinrel: RelId,
) -> SqlResult<Vec<PathKey>> {
    // Each class of the outer side, with how many others it can join; `None` once it is in the order.
    let mut classes: Vec<(EcId, Option<usize>)> = Vec::new();
    for rinfo in clauses {
        update_classes(st, *rinfo);
        let Some(ec) = sides(&st[*rinfo]).0 else { continue };
        if classes.iter().any(|(known, _)| *known == ec) {
            continue;
        }
        let relids = &st[joinrel].relids;
        let others = st[ec].members.iter().map(|em| &st[*em]);
        let score = others.filter(|em| !em.is_const && !em.relids.overlaps(relids)).count();
        classes.push((ec, Some(score)));
    }
    let wanted = &st[root].query_pathkeys;
    let known = |key: &&PathKey| classes.iter().any(|(ec, _)| *ec == key.ec);
    let matches = wanted.iter().take_while(known).count();
    let mut keys = Vec::new();
    if matches > 0 && matches == wanted.len() {
        // The order the query asks for goes first.
        keys = wanted.clone();
        for (ec, score) in &mut classes {
            if keys.iter().any(|k| k.ec == *ec) {
                *score = None;
            }
        }
    } else if matches > 0 && matches == clauses.len() {
        return Ok(wanted[..matches].to_vec());
    }
    loop {
        let mut best: Option<(usize, usize)> = None;
        for (at, (_, score)) in classes.iter().enumerate() {
            if let Some(score) = score
                && best.is_none_or(|(_, most)| *score > most)
            {
                best = Some((at, *score));
            }
        }
        let Some((at, _)) = best else { break };
        classes[at].1 = None;
        let ec = classes[at].0;
        let opfamily = st[ec].opfamilies[0];
        let key = PathKey { ec, opfamily, cmptype: CompareType::CompareLt, nulls_first: false };
        keys.push(canonical(st, root, key)?);
    }
    Ok(keys)
}

/// `make_inner_pathkeys_for_merge`: the order the inner side needs, for these conditions and this order of the outer one.
pub fn inner_keys_for_merge(
    st: &mut State,
    root: RootId,
    clauses: &[RinfoId],
    outer_keys: &[PathKey],
) -> SqlResult<Vec<PathKey>> {
    let mut keys = Vec::new();
    let mut outer_keys = outer_keys.iter();
    let mut last: Option<PathKey> = None;
    for rinfo in clauses {
        update_classes(st, *rinfo);
        let (Some(outer), Some(inner)) = sides(&st[*rinfo]) else {
            return Err(SqlError::internal("a condition to merge without its classes"));
        };
        let of = match last.filter(|key| key.ec == outer) {
            Some(key) => key,
            None => {
                let next = outer_keys.next().copied();
                let next =
                    next.ok_or_else(|| SqlError::internal("too few pathkeys for mergeclauses"))?;
                if next.ec != outer {
                    return Err(SqlError::internal("outer pathkeys do not match mergeclause"));
                }
                next
            }
        };
        last = Some(of);
        let key = canonical(st, root, PathKey { ec: inner, ..of })?;
        if !is_redundant(st, &key, &keys) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// `trim_mergeclauses_for_inner_pathkeys`: the first conditions, as far as an inner side in this order goes.
pub fn trim_for_inner(st: &State, clauses: &[RinfoId], keys: &[PathKey]) -> Vec<RinfoId> {
    let mut found = Vec::new();
    let mut keys = keys.iter();
    let Some(mut key) = keys.next() else { return found };
    let mut matched = false;
    for rinfo in clauses {
        let ec = sides(&st[*rinfo]).1;
        if ec != Some(key.ec) {
            let Some(next) = keys.next().filter(|_| matched) else { break };
            key = next;
        }
        if ec != Some(key.ec) {
            break;
        }
        found.push(*rinfo);
        matched = true;
    }
    found
}

/// `pathkeys_useful_for_merging`: how many of the first keys may serve to merge a relation with another.
pub fn useful_for_merge(st: &State, root: RootId, rel: RelId, keys: &[PathKey]) -> usize {
    keys.iter()
        .take_while(|key| {
            right_direction(st, root, key)
                && ((st[rel].has_eclass_joins && useful_for_merging(st, key.ec, rel))
                    || of_joininfo(st, rel, key.ec))
        })
        .count()
}

fn of_joininfo(st: &State, rel: RelId, ec: EcId) -> bool {
    st[rel].joininfo.iter().map(|r| &st[*r]).any(|r| {
        let of = |side: Option<EcId>| side.map(|side| last_merged(st, side)) == Some(ec);
        !r.mergeopfamilies.is_empty() && (of(r.left_ec) || of(r.right_ec))
    })
}

/// `right_merge_direction`: of the two directions of an order only one is looked at, that of the query if it asks for it.
fn right_direction(st: &State, root: RootId, key: &PathKey) -> bool {
    let wanted = &st[root].query_pathkeys;
    let same = wanted.iter().find(|w| w.ec == key.ec && w.opfamily == key.opfamily);
    key.cmptype == same.map_or(CompareType::CompareLt, |w| w.cmptype)
}

/// `build_join_pathkeys`: the order of a join by loops or by merging. Rows with nulls of the inner side break it.
pub fn join_keys(
    st: &State,
    root: RootId,
    joinrel: RelId,
    jointype: JoinType,
    outer_keys: &[PathKey],
) -> Vec<PathKey> {
    if matches!(jointype, JoinType::JoinFull | JoinType::JoinRight | JoinType::JoinRightAnti) {
        return Vec::new();
    }
    truncate_useless(st, root, joinrel, outer_keys.to_vec())
}

/// `get_cheapest_path_for_pathkeys`: of the paths that need no other relation, the best one in an order.
pub fn cheapest_for_keys(
    st: &State,
    paths: &[PathId],
    keys: &[PathKey],
    by_startup: bool,
) -> Option<PathId> {
    let mut best: Option<PathId> = None;
    for id in paths {
        let path = &st[*id];
        let better =
            best.is_none_or(|b| compare_costs(&st[b], path, by_startup) == Ordering::Greater);
        if better && pathkeys_contained_in(keys, &path.pathkeys) && !path.is_parameterized() {
            best = Some(*id);
        }
    }
    best
}

/// `has_useful_pathkeys`: whether some order of a relation may serve for anything.
pub fn has_useful_keys(st: &State, root: RootId, rel: RelId) -> bool {
    let r = &st[rel];
    !r.joininfo.is_empty() || r.has_eclass_joins || !st[root].query_pathkeys.is_empty()
}

/// Whether a path needs a column of some relations: `PATH_PARAM_BY_REL`.
pub fn is_param_by(st: &State, path: PathId, relids: &Relids) -> bool {
    st[path].param_info.as_ref().is_some_and(|i| i.req_outer.overlaps(relids))
}
