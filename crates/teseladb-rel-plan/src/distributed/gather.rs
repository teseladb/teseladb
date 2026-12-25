//! Translated from `generate_gather_paths` and `generate_useful_gather_paths` of optimizer/path/allpaths.c, `cost_gather` and
//! `cost_gather_merge` of optimizer/path/costsize.c and the paths of both of optimizer/util/pathnode.c of the reference (see
//! NOTICE): the rows of all the workers together, as they come or in one order.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult};

use super::partial::is_safe;
use super::workers::gather_rows;
use crate::info::clause::PathKey;
use crate::info::path::{Path, PathKind};
use crate::info::target::PathTarget;
use crate::info::{EcId, PathId, Planner, RelId, RootId};
use crate::path::cost::{log2, pgs};
use crate::path::keys::{pathkeys_contained_in, pathkeys_count_contained_in};
use crate::path::make::{self, incremental_sort, offer, path, sort};
use crate::plan::create_sort::{computable_members, member_of};
use crate::util::cost::cpu_operator_cost;
use crate::util::expr::returns_set;

pub(super) fn setup_cost(s: &Session) -> f64 {
    s.guc.real("parallel_setup_cost", 1000.0)
}

pub(super) fn tuple_cost(s: &Session) -> f64 {
    s.guc.real("parallel_tuple_cost", 0.1)
}

/// `create_gather_path`. `rows` is for a path that is not of its relation as it was estimated.
pub fn gather(
    p: &Planner<'_>,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
    rows: Option<f64>,
) -> Path {
    let sub = &p.st[subpath];
    // One worker does all of a path that is not of a part.
    let single_copy = sub.parallel_workers == 0;
    let workers = sub.parallel_workers.max(1);
    let mut new = path(p, rel, target, PathKind::Gather { subpath, single_copy, workers });
    new.parallel_safe = false;
    if single_copy {
        new.pathkeys = sub.pathkeys.clone();
    }
    new.rows = rows.unwrap_or(p.st[rel].rows);
    let mut run = sub.total_cost - sub.startup_cost + tuple_cost(p.s) * new.rows;
    run += p.st.glob.network.rows(new.rows, sub.target.width);
    new.disabled_nodes = sub.disabled_nodes + i32::from(p.st[rel].pgs_mask & pgs::GATHER == 0);
    new.startup_cost = sub.startup_cost + setup_cost(p.s);
    new.total_cost = new.startup_cost + run;
    new
}

/// `create_gather_merge_path`.
pub fn gather_merge(
    p: &Planner<'_>,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
    pathkeys: Vec<PathKey>,
    rows: Option<f64>,
) -> SqlResult<Path> {
    let sub = &p.st[subpath];
    if !pathkeys_contained_in(&pathkeys, &sub.pathkeys) {
        return Err(SqlError::internal("gather merge input not sufficiently sorted"));
    }
    let workers = sub.parallel_workers;
    let mut new = path(p, rel, target, PathKind::GatherMerge { subpath, workers });
    // The workers have none of their own.
    new.parallel_safe = false;
    new.pathkeys = pathkeys;
    new.rows = rows.unwrap_or(p.st[rel].rows);
    // The session of the statement is one more.
    let n = f64::from(workers) + 1.0;
    let log = log2(n);
    let compare = 2.0 * cpu_operator_cost(p.s);
    let mut startup = compare * n * log;
    let mut run = new.rows * compare * log;
    run += cpu_operator_cost(p.s) * new.rows;
    startup += setup_cost(p.s);
    // It has to wait for a row of each worker.
    run += tuple_cost(p.s) * new.rows * 1.05;
    run += p.st.glob.network.rows(new.rows, sub.target.width);
    new.disabled_nodes =
        sub.disabled_nodes + i32::from(p.st[rel].pgs_mask & pgs::GATHER_MERGE == 0);
    new.startup_cost = startup + sub.startup_cost;
    new.total_cost = startup + run + sub.total_cost;
    Ok(new)
}

/// `create_projection_path`: a path over another with other expressions, which the workers may not be able to work out.
pub fn projection(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
) -> SqlResult<PathId> {
    let mut new = make::projection(p, rel, subpath, target.clone());
    new.parallel_safe = new.parallel_safe && is_safe(p, root, &target.exprs)?;
    Ok(p.st.add_path_node(new))
}

/// `apply_projection_to_path`: the same path with other expressions, which the workers work out if they can.
pub fn apply_projection(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
) -> SqlResult<Path> {
    let mut new = make::apply_projection(p, rel, subpath, target.clone());
    let below = match &mut new.kind {
        PathKind::Gather { subpath, .. } | PathKind::GatherMerge { subpath, .. } => Some(subpath),
        _ => None,
    };
    if below.is_none() && !new.parallel_safe {
        return Ok(new);
    }
    if !is_safe(p, root, &target.exprs)? {
        new.parallel_safe = false;
    } else if let Some(below) = below {
        let made = make::projection(p, p.st[*below].parent, *below, target);
        *below = p.st.add_path_node(made);
    }
    Ok(new)
}

/// `generate_gather_paths`: no more partial paths of the relation may come after it. `counts` is whether the rows are those the
/// workers give and not those of the relation.
pub fn generate(p: &mut Planner<'_>, rel: RelId, counts: bool) -> SqlResult<()> {
    let partial = p.st[rel].partial_pathlist.clone();
    let Some(cheapest) = partial.first().copied() else { return Ok(()) };
    let target = p.st[rel].reltarget.clone();
    let rows = |p: &Planner<'_>, id: PathId| counts.then(|| gather_rows(p.s, &p.st[id]));
    let new = gather(p, rel, cheapest, target.clone(), rows(p, cheapest));
    offer(p.st, new);
    for id in partial {
        let keys = p.st[id].pathkeys.clone();
        if !keys.is_empty() {
            let new = gather_merge(p, rel, id, target.clone(), keys, rows(p, id))?;
            offer(p.st, new);
        }
    }
    Ok(())
}

/// `relation_can_be_sorted_early`, in a worker: whether some value of a class can be worked out from what a relation gives.
fn can_be_sorted_early(p: &mut Planner<'_>, root: RootId, rel: RelId, ec: EcId) -> SqlResult<bool> {
    if p.st[ec].has_volatile {
        return Ok(false);
    }
    let (target, relids) = (p.st[rel].reltarget.clone(), p.st[rel].relids.clone());
    for expr in &target.exprs {
        let Some(member) = member_of(p, ec, expr, &relids) else { continue };
        let expr = p.st[member].expr.clone();
        if !returns_set(&expr)? && is_safe(p, root, &[expr])? {
            return Ok(true);
        }
    }
    for member in computable_members(p, ec, &target.exprs, &relids)? {
        let expr = p.st[member].expr.clone();
        if is_safe(p, root, std::slice::from_ref(&expr))? {
            return Ok(!returns_set(&expr)?);
        }
    }
    Ok(false)
}

/// `get_useful_pathkeys_for_relation`: the first keys of the order of the query that a relation can be sorted by in a worker.
fn useful_keys(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Vec<PathKey>> {
    let mut keys = p.st[root].query_pathkeys.clone();
    for at in 0..keys.len() {
        if !can_be_sorted_early(p, root, rel, keys[at].ec)? {
            keys.truncate(at);
            break;
        }
    }
    Ok(keys)
}

/// `generate_useful_gather_paths`: also with the rows sorted by the workers in the order of the query.
pub fn generate_useful(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    counts: bool,
) -> SqlResult<()> {
    let partial = p.st[rel].partial_pathlist.clone();
    let Some(cheapest) = partial.first().copied() else { return Ok(()) };
    generate(p, rel, counts)?;
    let keys = useful_keys(p, root, rel)?;
    if keys.is_empty() {
        return Ok(());
    }
    let incremental = p.s.guc.on("enable_incremental_sort", true);
    for id in partial {
        let presorted = pathkeys_count_contained_in(&keys, &p.st[id].pathkeys);
        let can_go_on = presorted > 0 && incremental;
        if presorted == keys.len() || (id != cheapest && !can_go_on) {
            continue;
        }
        let sorted = if can_go_on {
            incremental_sort(p, root, rel, id, (keys.clone(), presorted), -1.0)?
        } else {
            sort(p, rel, id, keys.clone(), -1.0)
        };
        let sorted = p.st.add_path_node(sorted);
        let rows = counts.then(|| gather_rows(p.s, &p.st[sorted]));
        let target = p.st[rel].reltarget.clone();
        let new = gather_merge(p, rel, sorted, target, keys.clone(), rows)?;
        offer(p.st, new);
    }
    Ok(())
}
