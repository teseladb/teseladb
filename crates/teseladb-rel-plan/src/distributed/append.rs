//! Translated from the parts of `add_paths_to_append_rel` of optimizer/path/allpaths.c, `create_append_path` of
//! optimizer/util/pathnode.c and `cost_append` of optimizer/path/costsize.c of the reference (see NOTICE) about the workers: the rows
//! of several relations, each one read by one of them or by some.

use std::cmp::Ordering;

use teseladb_rel_core::SqlResult;

use super::gather::gather;
use super::partial::offer;
use super::workers::{divisor, max_workers};
use crate::info::path::{Path, PathKind};
use crate::info::{PathId, Planner, RelId, Relids, RootId, State};
use crate::path::append::{PART_OF_TUPLE, wanted_rows};
use crate::path::cost::{cpu_tuple_cost, pgs};
use crate::path::make::{compare_costs, path};
use crate::selfuncs::clamp_row_est;

/// The paths below one, with the relations of those that were taken into it.
#[derive(Clone, Default)]
struct Parts {
    /// Those one worker does whole.
    whole: Vec<PathId>,
    partial: Vec<PathId>,
    sets: Vec<Relids>,
}

impl Parts {
    /// `accumulate_append_subpath`: a path, or those it puts together. `is_partial` is where it goes, and `splits` whether those
    /// that one worker does whole can go apart.
    fn add(&mut self, st: &State, id: PathId, is_partial: bool, splits: bool) {
        let of = &st[id];
        let found = match &of.kind {
            PathKind::Append { subpaths, first_partial, sets, .. } => {
                let first = if of.parallel_aware { *first_partial } else { 0 };
                (first == 0 || splits).then_some((subpaths, first, sets))
            }
            PathKind::MergeAppend { subpaths, sets, .. } => Some((subpaths, 0, sets)),
            _ => None,
        };
        let list = if is_partial { &mut self.partial } else { &mut self.whole };
        let Some((subpaths, first, sets)) = found else {
            list.push(id);
            return;
        };
        list.extend(&subpaths[first..]);
        self.whole.extend(&subpaths[..first]);
        self.sets.push(st[of.parent].relids.clone());
        self.sets.extend(sets.iter().cloned());
    }

    fn workers(&self, st: &State) -> i32 {
        self.partial.iter().map(|id| st[*id].parallel_workers).max().unwrap_or(0)
    }
}

/// The first the one that costs most, so that the last ones to be done are short.
fn by_cost(st: &State, a: PathId, b: PathId, startup: bool) -> Ordering {
    let members = |id: PathId| {
        let mut all: Vec<_> = st[st[id].parent].relids.iter().collect();
        all.reverse();
        all
    };
    compare_costs(&st[b], &st[a], startup).then_with(|| members(a).cmp(&members(b)))
}

/// `append_nonpartial_cost`: what the last worker to end takes for the paths that one does whole, each one taking the next when it
/// ends another.
fn cost_of_whole(st: &State, whole: &[PathId], workers: i32) -> f64 {
    let count = whole.len().min(workers as usize);
    let (first, rest) = whole.split_at(count);
    let mut each: Vec<f64> = first.iter().map(|id| st[*id].total_cost).collect();
    let mut least = count.saturating_sub(1);
    for id in rest {
        each[least] += st[*id].total_cost;
        for i in 0..count {
            if i == 0 || each[i] < each[least] {
                least = i;
            }
        }
    }
    each.into_iter().fold(0.0, f64::max)
}

/// `create_append_path` with workers. `aware` is whether each one goes to another path.
fn append(
    p: &Planner<'_>,
    root: RootId,
    rel: RelId,
    mut parts: Parts,
    (workers, aware): (i32, bool),
    rows: Option<f64>,
) -> Path {
    if aware {
        parts.whole.sort_by(|a, b| by_cost(p.st, *a, *b, false));
        parts.partial.sort_by(|a, b| by_cost(p.st, *a, *b, true));
    }
    let first_partial = parts.whole.len();
    let whole = parts.whole.clone();
    let mut subpaths = parts.whole;
    subpaths.extend(parts.partial);
    let kind = PathKind::Append {
        subpaths: subpaths.clone(),
        first_partial,
        limit_tuples: wanted_rows(p.st, root, rel),
        sets: parts.sets,
    };
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), kind);
    (made.parallel_aware, made.parallel_workers) = (aware, workers);
    made.parallel_safe &= subpaths.iter().all(|id| p.st[*id].parallel_safe);
    if let [only] = subpaths[..] {
        let only = &p.st[only];
        made.pathkeys = only.pathkeys.clone();
        if only.parallel_aware == aware {
            // There will be no node for it.
            (made.rows, made.disabled_nodes) = (rows.unwrap_or(only.rows), only.disabled_nodes);
            (made.startup_cost, made.total_cost) = (only.startup_cost, only.total_cost);
            return made;
        }
    }
    made.disabled_nodes = i32::from(p.st[rel].pgs_mask & pgs::APPEND == 0);
    let shared = divisor(p.s, workers);
    for (i, sub) in subpaths.iter().map(|id| &p.st[*id]).enumerate() {
        made.disabled_nodes += sub.disabled_nodes;
        if i == 0 {
            made.startup_cost = sub.startup_cost;
        } else if aware && (i as i32) < workers {
            made.startup_cost = made.startup_cost.min(sub.startup_cost);
        }
        if !aware {
            made.rows += sub.rows;
            made.total_cost += sub.total_cost;
            continue;
        }
        if i < first_partial {
            made.rows += sub.rows / shared;
        } else {
            made.rows += sub.rows * (divisor(p.s, sub.parallel_workers) / shared);
            made.total_cost += sub.total_cost;
        }
        made.rows = clamp_row_est(made.rows);
    }
    if aware {
        made.total_cost += cost_of_whole(p.st, &whole, workers);
    }
    made.total_cost += cpu_tuple_cost(p.s) * PART_OF_TUPLE * made.rows;
    made.rows = rows.unwrap_or(made.rows);
    made
}

/// The partial paths of a relation from those of its children that have rows.
pub fn offer_appends(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    live: &[RelId],
) -> SqlResult<()> {
    if !p.st[rel].consider_parallel {
        return Ok(());
    }
    let spreads = p.s.guc.on("enable_parallel_append", true);
    let (mut shared, mut mixed) = (Some(Parts::default()), spreads.then(Parts::default));
    for child in live.iter().map(|child| &p.st[*child]) {
        let partial = child.partial_pathlist.first().copied();
        shared = shared.zip(partial).map(|(mut parts, id)| {
            parts.add(p.st, id, true, false);
            parts
        });
        let of = |id: &PathId| p.st[*id].parallel_safe && p.st[*id].req_outer().is_empty();
        let whole = child.pathlist.iter().copied().find(of);
        let cost = |id: PathId| p.st[id].total_cost;
        let found = match (partial, whole) {
            (Some(partial), Some(whole)) if cost(partial) < cost(whole) => Some((partial, true)),
            (_, Some(whole)) => Some((whole, false)),
            (partial, None) => partial.map(|id| (id, true)),
        };
        mixed = mixed.zip(found).map(|(mut parts, (id, is_partial))| {
            parts.add(p.st, id, is_partial, is_partial);
            parts
        });
    }
    let most = max_workers(p.s);
    let wanted = |workers: i32| workers.max((usize::BITS - live.len().leading_zeros()) as i32);
    let mut rows = None;
    if let Some(parts) = shared.filter(|parts| !parts.partial.is_empty()) {
        let mut workers = parts.workers(p.st);
        if spreads {
            workers = wanted(workers).min(most);
        }
        let new = append(p, root, rel, parts, (workers, spreads), None);
        rows = Some(new.rows);
        offer(p.st, new);
    }
    if let Some(parts) = mixed.filter(|parts| !parts.whole.is_empty()) {
        let workers = wanted(parts.workers(p.st)).min(most);
        let new = append(p, root, rel, parts, (workers, true), rows);
        offer(p.st, new);
    }
    if let [only] = live {
        // The order of the only child stays.
        for id in p.st[*only].partial_pathlist.clone().into_iter().skip(1) {
            if p.st[id].pathkeys.is_empty() {
                continue;
            }
            let parts = Parts { partial: vec![id], ..Parts::default() };
            let new = append(p, root, rel, parts, (p.st[id].parallel_workers, true), rows);
            offer(p.st, new);
        }
    }
    Ok(())
}

/// The part of `generate_union_paths` with workers: the partial path of each query of a `UNION`, read together.
pub fn gather_union(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    partial: Vec<PathId>,
) -> SqlResult<Path> {
    let spreads = p.s.guc.on("enable_parallel_append", true);
    let count = (usize::BITS - partial.len().leading_zeros()) as i32;
    let parts = Parts { partial, ..Parts::default() };
    let mut workers = parts.workers(p.st);
    if spreads {
        workers = workers.max(count).min(max_workers(p.s));
    }
    let mut new = append(p, root, rel, parts, (workers, spreads), None);
    new.pathkeys = Vec::new();
    let new = p.st.add_path_node(new);
    Ok(gather(p, rel, new, p.st[rel].reltarget.clone(), None))
}
