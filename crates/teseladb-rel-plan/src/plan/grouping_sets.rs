//! Translated from the parts of optimizer/plan/planner.c of the reference (see NOTICE) about `GROUPING SETS`: which sets go
//! together in one order of the rows, and which by a table of hashes.

use std::rc::Rc;

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_nodes::{AggStrategy, Bitmapset, Node, Query};

use super::grouping::exprs_of;
use crate::info::path::{GroupingSets, RollupData, SetGroups};
use crate::info::{PathId, Planner, RelId, RootId};
use crate::path::group::{agg_table_size, grouping_sets, hash_memory_limit};
use crate::path::keys::{group_clause, pathkeys_contained_in, pathkeys_for_grouping};
use crate::path::make;
use crate::prep::agg::AggCosts;
use crate::selfuncs::groups::estimate_num_groups;
use crate::util::bipartite::match_pairs;
use crate::util::knapsack::fill;
use crate::util::manip::remove_nulling_relids;

fn has_any(set: &[i32], refs: &[i32]) -> bool {
    set.iter().any(|r| refs.contains(r))
}

/// The sets of a query after `expand_grouping_sets`.
fn sets_of(query: &Query) -> Vec<Vec<i32>> {
    let numbers = |set: &Node| match set {
        Node::List(set) => set
            .iter()
            .filter_map(|n| match n {
                Node::IntItem(n) => Some(*n),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    query.grouping_sets.iter().map(numbers).collect()
}

/// `preprocess_grouping_sets`.
pub fn preprocess(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let query = &p.st[root].parse;
    let (mut unhashable, mut unsortable) = (Vec::new(), Vec::new());
    for clause in &query.group_clause {
        let clause = group_clause(clause)?;
        let reference = clause.tle_sort_group_ref as i32;
        if !clause.hashable {
            unhashable.push(reference);
        }
        if !clause.sortop.is_valid() {
            unsortable.push(reference);
        }
    }
    let mut found = GroupingSets::default();
    let (sorted, hashed): (Vec<_>, Vec<_>) =
        sets_of(query).into_iter().partition(|set| !has_any(set, &unsortable));
    if hashed.iter().any(|set| has_any(set, &unhashable)) {
        let message = "could not implement GROUP BY";
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message).detail(
            "Some of the datatypes only support hashing, while others only support sorting.",
        ));
    }
    let chains = if sorted.is_empty() { Vec::new() } else { extract_rollups(sorted) };
    let order: Vec<i32> = if chains.len() == 1 {
        let refs = query.sort_clause.iter().map(|c| Ok(group_clause(c)?.tle_sort_group_ref as i32));
        refs.collect::<SqlResult<_>>()?
    } else {
        Vec::new()
    };
    for chain in chains {
        let sets = reorder(chain, &order);
        let longest = sets.first().cloned().unwrap_or_default();
        let hashable = !longest.is_empty() && !has_any(&longest, &unhashable);
        found.any_hashable |= hashable;
        let data = sets.into_iter().map(|set| SetGroups { set, groups: 0.0 }).collect();
        found.rollups.push(RollupData { hashable, ..rollup(query, &longest, data)? });
    }
    found.any_hashable |= !hashed.is_empty();
    found.unsortable = hashed.into_iter().map(|set| SetGroups { set, groups: 0.0 }).collect();
    p.st[root].processed_group_clause = p.st[root].parse.group_clause.clone();
    p.st[root].grouping_sets = Some(Rc::new(found));
    Ok(())
}

/// Some sets with the clauses of the longest one, in its order: `preprocess_groupclause` and `remap_to_groupclause_idx`.
fn rollup(query: &Query, longest: &[i32], data: Vec<SetGroups>) -> SqlResult<RollupData> {
    let mut group_clauses = Vec::with_capacity(longest.len());
    for wanted in longest {
        let is_it =
            |c: &&Node| group_clause(c).is_ok_and(|c| c.tle_sort_group_ref == *wanted as u32);
        let found = query.group_clause.iter().find(is_it);
        let missing = || SqlError::internal("ORDER/GROUP BY expression not found in list");
        group_clauses.push(found.ok_or_else(missing)?.clone());
    }
    let place = |r: &i32| longest.iter().position(|l| l == r).unwrap_or(0) as i32;
    Ok(RollupData {
        group_clause: group_clauses,
        gsets: data.iter().map(|gs| gs.set.iter().map(place).collect()).collect(),
        gsets_data: data,
        ..RollupData::default()
    })
}

/// `extract_rollup_sets`: parts some sets, from the shortest, in as few chains as can be where each set has those before.
fn extract_rollups(sets: Vec<Vec<i32>>) -> Vec<Vec<Vec<i32>>> {
    let empty = sets.iter().take_while(|set| set.is_empty()).count();
    if empty == sets.len() {
        return vec![sets];
    }
    // The numbers start at 1, as in the matching.
    let mut same: Vec<Vec<Vec<i32>>> = vec![Vec::new()];
    let mut masks = vec![Bitmapset::new()];
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new()];
    let (mut size, mut first_of_size) = (0, 0);
    for set in sets.into_iter().skip(empty) {
        let mask: Bitmapset = set.iter().map(|r| *r as usize).collect();
        if size == set.len() {
            let twin = (first_of_size..masks.len()).find(|k| *k > 0 && masks[*k] == mask);
            if let Some(twin) = twin {
                same[twin].push(set);
                continue;
            }
        } else {
            size = set.len();
            first_of_size = masks.len();
        }
        let inside = (1..first_of_size).rev().filter(|k| masks[*k].is_subset(&mask));
        adjacency.push(inside.collect());
        same.push(vec![set]);
        masks.push(mask);
    }
    let count = masks.len() - 1;
    let pairs = match_pairs(&adjacency, count);
    let mut chain_of = vec![0; count + 1];
    let mut chains: Vec<Vec<Vec<i32>>> = Vec::new();
    for i in 1..=count {
        let before = [pairs.second[i], pairs.first[i]].into_iter().find(|o| *o > 0 && *o < i);
        chain_of[i] = match before {
            Some(other) => chain_of[other],
            None => {
                chains.push(Vec::new());
                chains.len() - 1
            }
        };
        chains[chain_of[i]].append(&mut same[i]);
    }
    if let Some(first) = chains.first_mut() {
        first.splice(0..0, std::iter::repeat_n(Vec::new(), empty));
    }
    chains
}

/// `reorder_grouping_sets`: the sets of a chain, now from the longest, each with its columns in the order that serves all of
/// them, and that of the query as far as it can be.
fn reorder(chain: Vec<Vec<i32>>, order: &[i32]) -> Vec<Vec<i32>> {
    let mut order = order;
    let mut before: Vec<i32> = Vec::new();
    let mut sets = Vec::with_capacity(chain.len());
    for set in chain {
        let mut new: Vec<i32> = set.into_iter().filter(|r| !before.contains(r)).collect();
        while order.len() > before.len() && !new.is_empty() {
            let next = order[before.len()];
            let Some(place) = new.iter().position(|r| *r == next) else {
                order = &[];
                break;
            };
            before.push(new.remove(place));
        }
        before.append(&mut new);
        sets.push(before.clone());
    }
    sets.reverse();
    sets
}

/// The part of `standard_qp_callback` about the groups: the order of the first of the chains.
pub fn choose_order(p: &mut Planner<'_>, root: RootId, tlist: &[Node]) -> SqlResult<()> {
    let Some(found) = p.st[root].grouping_sets.clone() else { return Ok(()) };
    let clauses = found.rollups.first().map(|r| r.group_clause.clone()).unwrap_or_default();
    let mut tlist = tlist.to_vec();
    if p.st[root].parse.has_group_rte {
        let group = Bitmapset::singleton(p.st[root].group_rtindex as usize);
        for node in &mut tlist {
            remove_nulling_relids(node, &group, &Bitmapset::new())?;
        }
    }
    let keys = pathkeys_for_grouping(p, root, &clauses, &tlist, false)?;
    let keys = keys.map(|(keys, _)| keys).unwrap_or_default();
    p.st[root].num_groupby_pathkeys = keys.len();
    p.st[root].group_pathkeys = keys;
    Ok(())
}

/// `get_number_of_groups` with sets: how many groups each one gives, and all together.
pub fn count_groups(p: &mut Planner<'_>, root: RootId, rows: f64) -> SqlResult<f64> {
    let Some(found) = p.st[root].grouping_sets.clone() else { return Ok(1.0) };
    if p.st[root].parse.group_clause.is_empty() {
        return Ok(p.st[root].parse.grouping_sets.len() as f64);
    }
    let tlist = p.st[root].processed_tlist.clone();
    let mut found = (*found).clone();
    let mut all = 0.0;
    for rollup in &mut found.rollups {
        let exprs = exprs_of(&rollup.group_clause, &tlist)?;
        rollup.num_groups = 0.0;
        for (places, data) in rollup.gsets.iter().zip(&mut rollup.gsets_data) {
            let of: Vec<Node> = places.iter().map(|i| exprs[*i as usize].clone()).collect();
            data.groups = estimate_num_groups(p, root, &of, rows)?;
            rollup.num_groups += data.groups;
        }
        all += rollup.num_groups;
    }
    found.hash_groups = 0.0;
    let clauses = p.st[root].parse.group_clause.clone();
    let exprs = exprs_of(&clauses, &tlist)?;
    for data in &mut found.unsortable {
        let is_in = |c: &Node| {
            group_clause(c).is_ok_and(|c| data.set.contains(&(c.tle_sort_group_ref as i32)))
        };
        let given = clauses.iter().zip(&exprs).filter(|(c, _)| is_in(c));
        let of: Vec<Node> = given.map(|(_, expr)| expr.clone()).collect();
        data.groups = estimate_num_groups(p, root, &of, rows)?;
        found.hash_groups += data.groups;
    }
    all += found.hash_groups;
    p.st[root].grouping_sets = Some(Rc::new(found));
    Ok(all)
}

/// A set that goes by a table of hashes.
fn hashed(query: &Query, data: SetGroups) -> SqlResult<RollupData> {
    let set = data.set.clone();
    let num_groups = data.groups;
    let made = rollup(query, &set, vec![data])?;
    Ok(RollupData { num_groups, hashable: true, is_hashed: true, ..made })
}

/// What the paths of the sets are made with.
pub struct Wanted<'a> {
    /// The conditions of `HAVING`.
    pub having: Vec<Node>,
    /// What the aggregates cost.
    pub costs: &'a AggCosts,
    /// How many groups there are in all the sets.
    pub groups: f64,
}

/// `consider_groupingsets_paths` over rows that are not in order: every set by its table of hashes, but the first chain if
/// the rows come in its order.
pub fn hash_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    path: PathId,
    wanted: &Wanted<'_>,
) -> SqlResult<()> {
    let Some(found) = p.st[root].grouping_sets.clone() else { return Ok(()) };
    let query = p.st[root].parse.clone();
    let in_order = pathkeys_contained_in(&p.st[root].group_pathkeys, &p.st[path].pathkeys);
    let sorted = found.rollups.first().filter(|_| in_order);
    let apart = sorted.map_or(0.0, |r| r.num_groups);
    let size = agg_table_size(p, root, path, wanted.costs, wanted.groups - apart);
    if size > hash_memory_limit(p.s) && !found.rollups.is_empty() {
        return Ok(());
    }
    let mut sets = found.unsortable.clone();
    for rollup in &found.rollups[usize::from(sorted.is_some())..] {
        // The chain with only the empty set cannot be, so there has to be another way.
        if !rollup.hashable {
            return Ok(());
        }
        sets.extend(rollup.gsets_data.iter().cloned());
    }
    let (empty, sets): (Vec<_>, Vec<_>) = sets.into_iter().partition(|gs| gs.set.is_empty());
    let mut rollups: Vec<RollupData> =
        sets.into_iter().map(|gs| hashed(&query, gs)).collect::<SqlResult<_>>()?;
    if rollups.is_empty() {
        return Ok(());
    }
    let mut strategy = AggStrategy::AggHashed;
    if let Some(sorted) = sorted {
        rollups.push(sorted.clone());
        strategy = AggStrategy::AggMixed;
    } else if !empty.is_empty() {
        rollups.push(RollupData {
            num_groups: empty.len() as f64,
            gsets: vec![Vec::new(); empty.len()],
            gsets_data: empty,
            ..RollupData::default()
        });
        strategy = AggStrategy::AggMixed;
    }
    let made = grouping_sets(
        p,
        root,
        (rel, path),
        wanted.having.clone(),
        (strategy, rollups),
        wanted.costs,
    )?;
    make::offer(p.st, made);
    Ok(())
}

/// Which of the chains after the first one go by tables of hashes, because the memory has room for them and each one saves
/// a sort.
fn chosen_to_hash(
    p: &Planner<'_>,
    root: RootId,
    path: PathId,
    costs: &AggCosts,
    found: &GroupingSets,
) -> Vec<bool> {
    let mut chosen = vec![false; found.rollups.len()];
    let size = |groups: f64| agg_table_size(p, root, path, costs, groups);
    let space = hash_memory_limit(p.s) - size(found.hash_groups);
    if space <= 0.0 || found.rollups.len() < 2 {
        return chosen;
    }
    // About twenty units for each chain are enough to choose well.
    let scale = (space / (20.0 * found.rollups.len() as f64)).max(1.0);
    let capacity = (space / scale).floor();
    let rest = found.rollups.iter().enumerate().skip(1);
    let candidates: Vec<_> = rest.filter(|(_, r)| r.hashable).collect();
    let weigh = |r: &RollupData| (size(r.num_groups) / scale).floor().min(capacity + 1.0) as usize;
    let weights: Vec<_> = candidates.iter().map(|(_, r)| weigh(r)).collect();
    for item in fill(capacity as usize, &weights).iter() {
        chosen[candidates[item].0] = true;
    }
    chosen
}

/// `consider_groupingsets_paths` over rows in the order of the first chain.
pub fn sorted_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    path: PathId,
    can_hash: bool,
    wanted: &Wanted<'_>,
) -> SqlResult<()> {
    let Some(found) = p.st[root].grouping_sets.clone() else { return Ok(()) };
    if found.rollups.is_empty() {
        return Ok(());
    }
    if can_hash && found.any_hashable {
        let query = p.st[root].parse.clone();
        let chosen = chosen_to_hash(p, root, path, wanted.costs, &found);
        let mut sets = found.unsortable.clone();
        let mut rollups = Vec::new();
        for (rollup, goes) in found.rollups.iter().zip(chosen) {
            if goes {
                sets.extend(rollup.gsets_data.iter().cloned());
            } else {
                rollups.push(rollup.clone());
            }
        }
        if !sets.is_empty() {
            let mut all = Vec::with_capacity(sets.len() + rollups.len());
            for set in sets.into_iter().rev() {
                all.push(hashed(&query, set)?);
            }
            all.append(&mut rollups);
            let how = (AggStrategy::AggMixed, all);
            let made =
                grouping_sets(p, root, (rel, path), wanted.having.clone(), how, wanted.costs)?;
            make::offer(p.st, made);
        }
    }
    if found.unsortable.is_empty() {
        let how = (AggStrategy::AggSorted, found.rollups.clone());
        let made = grouping_sets(p, root, (rel, path), wanted.having.clone(), how, wanted.costs)?;
        make::offer(p.st, made);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sets_are_parted_in_as_few_chains_as_can_be() {
        let sets = vec![vec![], vec![1], vec![2], vec![1, 2], vec![1, 3], vec![1, 2, 3]];
        let chains = extract_rollups(sets);
        assert_eq!(chains.len(), 2);
        assert!(chains[0].first().is_some_and(Vec::is_empty));
        for chain in &chains {
            assert!(chain.windows(2).all(|two| two[0].iter().all(|r| two[1].contains(r))));
        }
        assert_eq!(chains.iter().map(Vec::len).sum::<usize>(), 6);
    }

    #[test]
    fn the_same_set_twice_goes_in_one_chain() {
        let chains = extract_rollups(vec![vec![1], vec![1], vec![2]]);
        assert_eq!(chains, [vec![vec![1], vec![1]], vec![vec![2]]]);
        assert_eq!(extract_rollups(vec![vec![], vec![]]), [vec![Vec::<i32>::new(); 2]]);
    }

    #[test]
    fn the_columns_follow_the_order_of_the_query_while_they_can() {
        let sets = reorder(vec![vec![], vec![1, 2, 3]], &[3, 1]);
        assert_eq!(sets, [vec![3, 1, 2], vec![]]);
        let sets = reorder(vec![vec![2], vec![1, 2, 3]], &[3, 2, 1]);
        assert_eq!(sets, [vec![2, 1, 3], vec![2]]);
    }
}
