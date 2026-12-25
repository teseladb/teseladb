//! Translated from `set_rel_consider_parallel` and `create_plain_partial_paths` of optimizer/path/allpaths.c and from
//! `add_partial_path` of optimizer/util/pathnode.c of the reference (see NOTICE): the paths of which every worker does a part.

use std::cmp::Ordering;

use teseladb_rel_core::SqlResult;
use teseladb_rel_core::ids::{pg_class, pg_proc::PROPARALLEL_SAFE};
use teseladb_rel_nodes::{Node, RTEKind, RangeTblEntry};

use super::workers::{compute_parallel_worker, max_workers};
use crate::info::clause::PathKey;
use crate::info::path::{Path, PathKind, PlainScan};
use crate::info::{PathId, Planner, RelId, RinfoId, RootId, State};
use crate::path::cost::{
    bitmap_pages, cost_bitmap_heap_scan, cost_index, cost_scan, cost_seqscan, cost_tidrangescan,
};
use crate::path::cost_join::Work;
use crate::path::index_cost::Scanned;
use crate::path::index_match::other_conditions;
use crate::path::keys::compare_pathkeys;
use crate::path::make::{FUZZ, LITTLE_FUZZ, compare_fuzzily, path};
use crate::path::method_cost::cost_estimate;
use crate::plan::limit::limit_needed;
use crate::util::catalog;
use crate::util::parallel::is_parallel_safe;

/// Whether nothing of the whole query is dangerous for the workers, so nothing of a part of it is.
fn all_is_safe(p: &Planner<'_>) -> bool {
    p.st.glob.max_parallel_hazard == PROPARALLEL_SAFE && p.st.glob.param_exec_types.is_empty()
}

/// `is_parallel_safe` of optimizer/util/clauses.c, with the parameters a worker is given: those of the initial plans of the
/// levels it is in.
pub fn is_safe(p: &mut Planner<'_>, root: RootId, nodes: &[Node]) -> SqlResult<bool> {
    if all_is_safe(p) {
        return Ok(true);
    }
    let mut params = Vec::new();
    let mut level = Some(root);
    while let Some(root) = level {
        for plan in &p.st[root].init_plans {
            if let Node::SubPlan(plan) = plan {
                params.extend(plan.set_param.iter().filter_map(|param| match param {
                    Node::IntItem(id) => Some(*id),
                    _ => None,
                }));
            }
        }
        level = p.st[root].parent_root;
    }
    for node in nodes {
        if !is_parallel_safe(p.s, node, params.clone())? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `set_rel_consider_parallel`: whether the workers can read a relation of the `FROM`, by what it is, its conditions and what it
/// gives.
pub fn consider(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    if !p.st.glob.parallel_mode_ok || p.st[rel].consider_parallel {
        return Ok(());
    }
    let whole = p.st[root].rte(p.st[rel].relid)?;
    let rte = RangeTblEntry {
        rtekind: whole.rtekind,
        relid: whole.relid,
        relkind: whole.relkind,
        tablesample: whole.tablesample.clone(),
        subquery: whole.subquery.clone(),
        functions: whole.functions.clone(),
        values_lists: whole.values_lists.clone(),
        ..RangeTblEntry::default()
    };
    let can = match rte.rtekind {
        RTEKind::RteRelation => {
            if catalog::rel_persistence(p.s, rte.relid)? == pg_class::RELPERSISTENCE_TEMP {
                return Ok(());
            }
            let sample = match rte.tablesample.as_deref() {
                None => true,
                Some(sample) => {
                    catalog::func_parallel(p.s, sample.tsmhandler)? == PROPARALLEL_SAFE
                        && is_safe(p, root, &sample.args)?
                }
            };
            sample && rte.relkind != pg_class::RELKIND_FOREIGN_TABLE
        }
        // Each worker could give the rows of another part of it.
        RTEKind::RteSubquery => match rte.subquery.as_deref() {
            Some(query) => !limit_needed(query)?,
            None => false,
        },
        RTEKind::RteFunction => is_safe(p, root, &rte.functions)?,
        RTEKind::RteValues => is_safe(p, root, &rte.values_lists)?,
        RTEKind::RteResult => true,
        _ => false,
    };
    if !can {
        return Ok(());
    }
    if all_is_safe(p) {
        p.st[rel].consider_parallel = true;
        return Ok(());
    }
    let quals = p.st[rel].baserestrictinfo.iter().map(|r| p.st[*r].clause.clone());
    let quals: Vec<Node> = quals.collect();
    let gives = p.st[rel].reltarget.clone();
    p.st[rel].consider_parallel = is_safe(p, root, &quals)? && is_safe(p, root, &gives.exprs)?;
    Ok(())
}

/// Whether the workers can read a part of a relation each, which has to be without columns of others.
fn divides(p: &Planner<'_>, rel: RelId) -> bool {
    p.st[rel].consider_parallel && p.st[rel].lateral_relids.is_empty()
}

/// The path of a scan whose rows the workers divide; `None` when none is worth it.
fn scan(p: &Planner<'_>, rel: RelId, pages: f64, kind: PathKind) -> Option<Path> {
    let workers = compute_parallel_worker(p.s, &p.st[rel], Some(pages), None, max_workers(p.s));
    if workers <= 0 {
        return None;
    }
    let mut path = path(p, rel, p.st[rel].reltarget.clone(), kind);
    (path.parallel_aware, path.parallel_workers) = (true, workers);
    Some(path)
}

/// `create_plain_partial_paths`: a scan of a table by several workers. `sent` is the part of its rows that comes through the network
/// when the ranges look at some of the conditions.
pub fn offer_table(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    sent: Option<f64>,
) -> SqlResult<()> {
    if !divides(p, rel) {
        return Ok(());
    }
    let pages = p.st[rel].pages;
    if let Some(mut path) = scan(p, rel, pages, PathKind::Scan(PlainScan::Seq)) {
        cost_seqscan(p, root, &mut path)?;
        offer(p.st, path);
    }
    if let Some(part) = sent
        && let Some(mut path) = scan(p, rel, pages, PathKind::Scan(PlainScan::Remote))
    {
        cost_scan(p, root, &mut path, part)?;
        offer(p.st, path);
    }
    Ok(())
}

/// The part of `create_tidscan_paths` with workers: a scan between two places of a table.
pub fn offer_tid_range(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    quals: &[RinfoId],
) -> SqlResult<()> {
    if !divides(p, rel) {
        return Ok(());
    }
    let (pages, kind) = (p.st[rel].pages, PathKind::TidRange { quals: quals.to_vec() });
    if let Some(mut path) = scan(p, rel, pages, kind) {
        cost_tidrangescan(p, root, &mut path, quals)?;
        offer(p.st, path);
    }
    Ok(())
}

/// `create_partial_bitmap_paths`.
pub fn offer_bitmap(p: &mut Planner<'_>, root: RootId, rel: RelId, qual: PathId) -> SqlResult<()> {
    if !divides(p, rel) {
        return Ok(());
    }
    let (pages, ..) = bitmap_pages(p, root, rel, qual, 1.0);
    if let Some(mut path) = scan(p, rel, pages, PathKind::BitmapHeap { qual }) {
        cost_bitmap_heap_scan(p, root, &mut path, qual, 1.0)?;
        offer(p.st, path);
    }
    Ok(())
}

/// The part of `build_index_paths` with workers: the same scan of an index with its rows divided.
pub fn offer_index(p: &mut Planner<'_>, root: RootId, whole: &Path) -> SqlResult<()> {
    let PathKind::Index(scan) = &whole.kind else { return Ok(()) };
    let rel = whole.parent;
    if !scan.index.am.can_parallel || !p.st[rel].consider_parallel || whole.param_info.is_some() {
        return Ok(());
    }
    let index = scan.index.clone();
    let (clauses, orderbys) = (&scan.clauses[..], &scan.orderbys[..]);
    let scanned = Scanned { rel, index: &index, clauses, orderbys, loop_count: 1.0 };
    let Some(cost) = cost_estimate(p, root, &scanned)? else { return Ok(()) };
    let others = other_conditions(p.st, &index.indrestrictinfo, &scan.clauses);
    let mut path = Path { parallel_aware: true, ..whole.clone() };
    cost_index(p, root, &mut path, (cost, index.pages), &others, 1.0)?;
    if path.parallel_workers > 0 {
        if index.disabled {
            path.disabled_nodes = 1;
        }
        offer(p.st, path);
    }
    Ok(())
}

/// Which of two paths `add_partial_path` keeps: `Less` for the new one alone, `Greater` for the old one alone and `Equal` for
/// both.
fn which(st: &State, new: &Path, old: &Path) -> Ordering {
    let Some(keys) = compare_pathkeys(&new.pathkeys, &old.pathkeys) else { return Ordering::Equal };
    match (compare_fuzzily(st, new, old, FUZZ), keys) {
        (None, _) => Ordering::Equal,
        (Some(Ordering::Less), Ordering::Less) => Ordering::Equal,
        (Some(Ordering::Less), _) => Ordering::Less,
        (Some(Ordering::Greater), Ordering::Greater) => Ordering::Equal,
        (Some(Ordering::Greater), _) => Ordering::Greater,
        // More keys are better.
        (Some(Ordering::Equal), Ordering::Greater) => Ordering::Less,
        (Some(Ordering::Equal), Ordering::Less) => Ordering::Greater,
        (Some(Ordering::Equal), Ordering::Equal) => {
            match compare_fuzzily(st, new, old, LITTLE_FUZZ) {
                Some(Ordering::Less) => Ordering::Less,
                _ => Ordering::Greater,
            }
        }
    }
}

/// `add_partial_path`: keeps a path if no other is better in everything, and forgets those it is better than. Nothing may be
/// over them yet.
pub fn offer(st: &mut State, new: Path) -> PathId {
    offer_in(st, new.parent, new)
}

/// The same in the list of a relation that is not the one the path was made for.
pub fn offer_in(st: &mut State, rel: RelId, new: Path) -> PathId {
    let list = st[rel].partial_pathlist.clone();
    let mut kept = Vec::new();
    let mut at = 0;
    let mut accepted = true;
    for (i, id) in list.iter().enumerate() {
        let old = &st[*id];
        let found = which(st, &new, old);
        if found.is_lt() {
            continue;
        }
        kept.push(*id);
        if (new.disabled_nodes, new.total_cost) >= (old.disabled_nodes, old.total_cost) {
            at = kept.len();
        }
        if found.is_gt() {
            kept.extend(&list[i + 1..]);
            accepted = false;
            break;
        }
    }
    let id = st.add_path_node(new);
    if accepted {
        kept.insert(at, id);
    }
    st[rel].partial_pathlist = kept;
    id
}

/// `add_partial_path_precheck`: whether a join with this first cost, that is not more than the last one, may be kept. One that
/// loses against a path without workers, by its first cost already, is of no use either.
pub fn is_worth_adding(st: &State, rel: RelId, work: &Work, pathkeys: &[PathKey]) -> bool {
    let by_startup = st[rel].consider_startup;
    let compared = |old: &Path| {
        if old.disabled_nodes != work.disabled_nodes {
            return Some(work.disabled_nodes.cmp(&old.disabled_nodes));
        }
        let first = (work.startup, old.startup_cost);
        if work.total > old.total_cost * FUZZ {
            let different = by_startup && first.1 > first.0 * FUZZ;
            return (!different).then_some(Ordering::Greater);
        }
        if old.total_cost > work.total * FUZZ {
            let different = by_startup && first.0 > first.1 * FUZZ;
            return (!different).then_some(Ordering::Less);
        }
        Some(if first.0 > first.1 * FUZZ {
            Ordering::Greater
        } else if first.1 > first.0 * FUZZ {
            Ordering::Less
        } else {
            Ordering::Equal
        })
    };
    for old in st[rel].partial_pathlist.iter().map(|id| &st[*id]) {
        let Some(cost) = compared(old) else { continue };
        match (cost, compare_pathkeys(pathkeys, &old.pathkeys)) {
            (Ordering::Greater, Some(Ordering::Less | Ordering::Equal)) => return false,
            (Ordering::Less, Some(Ordering::Greater | Ordering::Equal)) => return true,
            _ => {}
        }
    }
    crate::path::make::is_worth_adding(st, rel, work, pathkeys, &Default::default())
}
