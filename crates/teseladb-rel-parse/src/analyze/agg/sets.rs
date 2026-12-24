//! Translated from expand_grouping_sets of parser/parse_agg.c of the reference (see NOTICE): the lists of columns
//! `ROLLUP`, `CUBE` and `GROUPING SETS` stand for.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{GroupingSet, GroupingSetKind, Node};

/// The columns of a set, by their numbers.
type Set = Vec<i32>;

fn members(set: &GroupingSet) -> impl Iterator<Item = i32> + '_ {
    set.content.iter().filter_map(|n| match n {
        Node::IntItem(n) => Some(*n),
        _ => None,
    })
}

fn inner(set: &GroupingSet) -> impl Iterator<Item = &GroupingSet> {
    set.content.iter().filter_map(|n| match n {
        Node::GroupingSet(set) => Some(&**set),
        _ => None,
    })
}

fn expand(set: &GroupingSet) -> Vec<Set> {
    let content: Vec<&GroupingSet> = inner(set).collect();
    match set.kind {
        GroupingSetKind::GroupingSetEmpty => vec![Vec::new()],
        GroupingSetKind::GroupingSetSimple => vec![members(set).collect()],
        GroupingSetKind::GroupingSetRollup => {
            let first = |n: usize| content[..n].iter().flat_map(|set| members(set)).collect();
            (0..=content.len()).rev().map(first).collect()
        }
        GroupingSetKind::GroupingSetCube => {
            let some = |mask: u32| {
                let chosen = content.iter().enumerate().filter(|(n, _)| mask & (1 << n) != 0);
                chosen.flat_map(|(_, set)| members(set)).collect()
            };
            (0..1u32 << content.len()).map(some).collect()
        }
        GroupingSetKind::GroupingSetSets => content.into_iter().flat_map(expand).collect(),
    }
}

/// The columns of two sets, each one once.
fn union(one: &Set, other: &Set) -> Set {
    let mut all = one.clone();
    for n in other {
        if !all.contains(n) {
            all.push(*n);
        }
    }
    all
}

/// All the sets of a list of them, which are the combinations of one of each. The shortest go first. `None` when they are
/// more than the limit; an empty list has none.
pub fn expand_grouping_sets(
    sets: &[Node],
    distinct: bool,
    limit: Option<usize>,
) -> SqlResult<Option<Vec<Vec<i32>>>> {
    let mut count = 1usize;
    let mut expanded = Vec::with_capacity(sets.len());
    for set in sets {
        let Node::GroupingSet(set) = set else {
            return Err(SqlError::internal("a grouping set is not one"));
        };
        let found = expand(set);
        count = count.saturating_mul(found.len());
        if limit.is_some_and(|limit| count > limit) {
            return Ok(None);
        }
        expanded.push(found);
    }
    let mut expanded = expanded.into_iter();
    let first = expanded.next().unwrap_or_default();
    let mut result: Vec<Set> = first.iter().map(|set| union(&Vec::new(), set)).collect();
    for other in expanded {
        result = result.iter().flat_map(|q| other.iter().map(|p| union(q, p))).collect();
    }
    if !distinct || result.len() < 2 {
        result.sort_by_key(Vec::len);
    } else {
        result.iter_mut().for_each(|set| set.sort_unstable());
        result.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        result.dedup();
    }
    Ok(Some(result))
}
