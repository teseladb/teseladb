//! Translated from optimizer/util/pathnode.c of the reference (see NOTICE): the paths and which ones are worth keeping.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{LimitOption, Node, PlanRowMark, ScanDirection};

use super::cost::{
    cost_incremental_sort, cost_index, cost_material, cost_named_rows, cost_resultscan,
    cost_seqscan, cost_sort, cost_tablefuncscan, cost_tidrangescan, cost_tidscan, cost_valuesscan,
    cpu_tuple_cost,
};
use super::cost_join::Work;
use super::index_cost::Scanned;
use super::index_match::other_conditions;
use super::keys::compare_pathkeys;
use super::method_cost::cost_estimate;
use crate::info::clause::PathKey;
use crate::info::path::{
    IndexClause, IndexPath, ModifyTablePath, ParamPathInfo, Path, PathKind, PlainScan,
};
use crate::info::rel::IndexOptInfo;
use crate::info::target::PathTarget;
use crate::info::{PathId, Planner, RelId, Relids, RinfoId, RootId, State};
use crate::selfuncs::clamp_row_est;
use crate::util::cost::cost_qual_eval;
use crate::util::joinrel::baserel_param_info;

/// `STD_FUZZ_FACTOR`: two costs nearer than this are the same.
pub(crate) const FUZZ: f64 = 1.01;
/// The same when everything else is equal.
pub(crate) const LITTLE_FUZZ: f64 = 1.000_000_000_1;

/// `Path` with what every path of a relation has alike.
pub(crate) fn path(p: &Planner<'_>, parent: RelId, target: Rc<PathTarget>, kind: PathKind) -> Path {
    Path {
        parent,
        target,
        param_info: None,
        parallel_aware: false,
        parallel_safe: p.st[parent].consider_parallel,
        parallel_workers: 0,
        rows: 0.0,
        disabled_nodes: 0,
        startup_cost: 0.0,
        total_cost: 0.0,
        pathkeys: Vec::new(),
        kind,
    }
}

/// One over another, with its order, its rows and its costs until they are changed.
pub(crate) fn over(
    p: &Planner<'_>,
    parent: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
    kind: PathKind,
) -> Path {
    let sub = &p.st[subpath];
    Path {
        param_info: sub.param_info.clone(),
        parallel_safe: p.st[parent].consider_parallel && sub.parallel_safe,
        parallel_workers: sub.parallel_workers,
        rows: sub.rows,
        disabled_nodes: sub.disabled_nodes,
        startup_cost: sub.startup_cost,
        total_cost: sub.total_cost,
        pathkeys: sub.pathkeys.clone(),
        ..path(p, parent, target, kind)
    }
}

fn first_of(orders: &[Ordering]) -> Ordering {
    orders.iter().copied().find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

/// `compare_path_costs`, by the cost of the first row or by that of all.
pub fn compare_costs(a: &Path, b: &Path, by_startup: bool) -> Ordering {
    let disabled = a.disabled_nodes.cmp(&b.disabled_nodes);
    let startup = a.startup_cost.total_cmp(&b.startup_cost);
    let total = a.total_cost.total_cmp(&b.total_cost);
    first_of(&if by_startup { [disabled, startup, total] } else { [disabled, total, startup] })
}

/// `compare_fractional_path_costs`: by the cost of a part of the rows.
pub fn compare_fractional_costs(a: &Path, b: &Path, fraction: f64) -> Ordering {
    if a.disabled_nodes != b.disabled_nodes || fraction <= 0.0 || fraction >= 1.0 {
        return compare_costs(a, b, false);
    }
    let cost = |p: &Path| p.startup_cost + fraction * (p.total_cost - p.startup_cost);
    cost(a).total_cmp(&cost(b))
}

/// `compare_path_costs_fuzzily`; `None` when each one is better in something.
pub(crate) fn compare_fuzzily(st: &State, a: &Path, b: &Path, fuzz: f64) -> Option<Ordering> {
    if a.disabled_nodes != b.disabled_nodes {
        return Some(a.disabled_nodes.cmp(&b.disabled_nodes));
    }
    let startup_matters = |p: &Path| {
        let rel = &st[p.parent];
        if p.param_info.is_none() { rel.consider_startup } else { rel.consider_param_startup }
    };
    if a.total_cost > b.total_cost * fuzz {
        let different = startup_matters(a) && b.startup_cost > a.startup_cost * fuzz;
        return (!different).then_some(Ordering::Greater);
    }
    if b.total_cost > a.total_cost * fuzz {
        let different = startup_matters(b) && a.startup_cost > b.startup_cost * fuzz;
        return (!different).then_some(Ordering::Less);
    }
    Some(if a.startup_cost > b.startup_cost * fuzz {
        Ordering::Greater
    } else if b.startup_cost > a.startup_cost * fuzz {
        Ordering::Less
    } else {
        Ordering::Equal
    })
}

/// The order a path gives: one that needs another relation is not chosen for its order.
fn order_of(path: &Path) -> &[PathKey] {
    if path.param_info.is_some() { &[] } else { &path.pathkeys }
}

/// Which of two paths `add_path` keeps: `Less` for the new one alone, `Greater` for the old one alone and `Equal` for both.
fn which(st: &State, new: &Path, old: &Path) -> Ordering {
    let Some(cost) = compare_fuzzily(st, new, old, FUZZ) else { return Ordering::Equal };
    let Some(keys) = compare_pathkeys(order_of(new), order_of(old)) else { return Ordering::Equal };
    let (new_outer, old_outer) = (new.req_outer(), old.req_outer());
    let new_wins = new_outer.is_subset(&old_outer)
        && new.rows <= old.rows
        && new.parallel_safe >= old.parallel_safe;
    let old_wins = old_outer.is_subset(&new_outer)
        && new.rows >= old.rows
        && new.parallel_safe <= old.parallel_safe;
    // More keys are better.
    match (cost, keys) {
        (Ordering::Equal, Ordering::Equal) if new_outer == old_outer => {
            let little = compare_fuzzily(st, new, old, LITTLE_FUZZ);
            let last =
                if little == Some(Ordering::Less) { Ordering::Less } else { Ordering::Greater };
            let safe = old.parallel_safe.cmp(&new.parallel_safe);
            first_of(&[safe, new.rows.total_cmp(&old.rows), last])
        }
        (Ordering::Equal, Ordering::Equal) if new_wins => Ordering::Less,
        (Ordering::Equal, Ordering::Equal) if old_wins => Ordering::Greater,
        (Ordering::Equal | Ordering::Less, Ordering::Greater) if new_wins => Ordering::Less,
        (Ordering::Less, Ordering::Equal) if new_wins => Ordering::Less,
        (Ordering::Equal | Ordering::Greater, Ordering::Less) if old_wins => Ordering::Greater,
        (Ordering::Greater, Ordering::Equal) if old_wins => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

/// `add_path`: keeps a path if no other is better in everything, and forgets those it is better than.
pub fn offer(st: &mut State, new: Path) -> PathId {
    offer_in(st, new.parent, new)
}

/// The same in the list of a relation that is not the one the path was made for.
pub fn offer_in(st: &mut State, rel: RelId, new: Path) -> PathId {
    let mut kept = Vec::new();
    let mut at = 0;
    let mut accepted = true;
    let list = st[rel].pathlist.clone();
    for (i, id) in list.iter().enumerate() {
        let old = &st[*id];
        let found = which(st, &new, old);
        if found.is_lt() {
            continue;
        }
        kept.push(*id);
        // The list goes from the least total cost to the most.
        let after = (new.disabled_nodes, new.total_cost) >= (old.disabled_nodes, old.total_cost);
        if after {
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
    st[rel].pathlist = kept;
    id
}

/// `add_path_precheck`: whether a join with this first cost, that is not more than the last one, may be kept.
pub fn is_worth_adding(
    st: &State,
    rel: RelId,
    work: &Work,
    pathkeys: &[PathKey],
    req_outer: &Relids,
) -> bool {
    let r = &st[rel];
    let needs_none = req_outer.is_empty();
    let keys = if needs_none { pathkeys } else { &[] };
    let by_startup = if needs_none { r.consider_startup } else { r.consider_param_startup };
    for old in r.pathlist.iter().map(|id| &st[*id]) {
        if old.disabled_nodes != work.disabled_nodes {
            if work.disabled_nodes < old.disabled_nodes {
                break;
            }
        } else if work.total <= old.total_cost * FUZZ {
            // The list goes by cost, so the others are worse too.
            break;
        }
        let worse = work.startup > old.startup_cost * FUZZ || !by_startup;
        let compared = compare_pathkeys(keys, order_of(old));
        if worse && compared.is_some_and(|c| c.is_le()) && old.req_outer() == *req_outer {
            return false;
        }
    }
    true
}

/// `set_cheapest`: notes the best paths of a relation.
pub fn set_cheapest(st: &mut State, rel: RelId) -> SqlResult<()> {
    let list = st[rel].pathlist.clone();
    let mut startup: Option<PathId> = None;
    let mut total: Option<PathId> = None;
    let mut best_param: Option<PathId> = None;
    let mut parameterized = Vec::new();
    // Of two of the same cost, the one with more order.
    let better = |new: PathId, old: PathId, by_startup: bool| {
        let (new, old) = (&st[new], &st[old]);
        let keys = compare_pathkeys(&new.pathkeys, &old.pathkeys);
        match compare_costs(new, old, by_startup) {
            Ordering::Equal => keys == Some(Ordering::Greater),
            cost => cost.is_lt(),
        }
    };
    for id in list {
        if st[id].param_info.is_none() {
            startup = startup.filter(|old| !better(id, *old, true)).or(Some(id));
            total = total.filter(|old| !better(id, *old, false)).or(Some(id));
            continue;
        }
        parameterized.push(id);
        let wins = best_param.is_none_or(|old| {
            let (new, old) = (&st[id], &st[old]);
            let (new_outer, old_outer) = (new.req_outer(), old.req_outer());
            if new_outer == old_outer {
                compare_costs(new, old, false).is_lt()
            } else {
                new_outer.is_subset(&old_outer)
            }
        });
        if wins {
            best_param = Some(id);
        }
    }
    if total.is_none() && best_param.is_none() {
        return Err(SqlError::internal("could not devise a query plan for the given query"));
    }
    let rel = &mut st[rel];
    rel.cheapest_startup_path = startup;
    rel.cheapest_total_path = total.or(best_param);
    rel.cheapest_parameterized_paths = total.into_iter().chain(parameterized).collect();
    Ok(())
}

/// `create_seqscan_path`.
pub fn seqscan(p: &mut Planner<'_>, root: RootId, rel: RelId, outer: &Relids) -> SqlResult<Path> {
    let target = p.st[rel].reltarget.clone();
    let mut path = path(p, rel, target, PathKind::Scan(PlainScan::Seq));
    path.param_info = baserel_param_info(p, root, rel, outer)?;
    cost_seqscan(p, root, &mut path)?;
    Ok(path)
}

/// `create_tidscan_path`. The rows are those of which one of the conditions holds.
pub fn tid_scan(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    quals: Vec<RinfoId>,
    outer: &Relids,
) -> SqlResult<Path> {
    let target = p.st[rel].reltarget.clone();
    let mut path = path(p, rel, target, PathKind::Tid { quals: quals.clone() });
    path.param_info = baserel_param_info(p, root, rel, outer)?;
    cost_tidscan(p, root, &mut path, &quals)?;
    Ok(path)
}

/// `create_tidrangescan_path`.
pub fn tid_range_scan(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    quals: Vec<RinfoId>,
    outer: &Relids,
) -> SqlResult<Path> {
    let target = p.st[rel].reltarget.clone();
    let mut path = path(p, rel, target, PathKind::TidRange { quals: quals.clone() });
    path.param_info = baserel_param_info(p, root, rel, outer)?;
    cost_tidrangescan(p, root, &mut path, &quals)?;
    Ok(path)
}

/// `create_valuesscan_path`.
pub fn values_scan(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Path> {
    let target = p.st[rel].reltarget.clone();
    let outer = p.st[rel].lateral_relids.clone();
    let mut path = path(p, rel, target, PathKind::Scan(PlainScan::Values));
    path.param_info = baserel_param_info(p, root, rel, &outer)?;
    cost_valuesscan(p, root, &mut path)?;
    Ok(path)
}

/// `create_tablefuncscan_path`.
pub fn table_function_scan(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Path> {
    let target = p.st[rel].reltarget.clone();
    let outer = p.st[rel].lateral_relids.clone();
    let mut path = path(p, rel, target, PathKind::Scan(PlainScan::TableFunc));
    path.param_info = baserel_param_info(p, root, rel, &outer)?;
    cost_tablefuncscan(p, root, &mut path)?;
    Ok(path)
}

/// `create_namedtuplestorescan_path`: the rows a statement changed, which its trigger reads.
pub fn named_rows_scan(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Path> {
    let target = p.st[rel].reltarget.clone();
    let outer = p.st[rel].lateral_relids.clone();
    let mut path = path(p, rel, target, PathKind::Scan(PlainScan::NamedTuplestore));
    path.param_info = baserel_param_info(p, root, rel, &outer)?;
    cost_named_rows(p, root, &mut path)?;
    Ok(path)
}

/// `create_resultscan_path`.
pub fn result_scan(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Path> {
    let target = p.st[rel].reltarget.clone();
    let outer = p.st[rel].lateral_relids.clone();
    let mut path = path(p, rel, target, PathKind::Scan(PlainScan::Result));
    path.param_info = baserel_param_info(p, root, rel, &outer)?;
    cost_resultscan(p, root, &mut path)?;
    Ok(path)
}

/// `create_append_path` without anything to append, which gives no rows.
pub fn dummy(p: &Planner<'_>, rel: RelId) -> Path {
    let kind = PathKind::Append {
        subpaths: Vec::new(),
        first_partial: 0,
        limit_tuples: -1.0,
        sets: Vec::new(),
    };
    let mut path = path(p, rel, p.st[rel].reltarget.clone(), kind);
    let req_outer = p.st[rel].lateral_relids.clone();
    if !req_outer.is_empty() {
        path.param_info = Some(Rc::new(ParamPathInfo { req_outer, ..ParamPathInfo::default() }));
    }
    path
}

/// The order an index is read in.
pub struct ScanOrder {
    /// What it gives.
    pub pathkeys: Vec<PathKey>,
    /// The operators the method orders by.
    pub orderbys: Vec<Node>,
    /// The column of the index each one is of.
    pub orderbycols: Vec<usize>,
    /// From which end.
    pub direction: ScanDirection,
    /// Whether the table is not read.
    pub only: bool,
}

/// `create_index_path`. `outer` are the relations whose columns the conditions need, and it is done `loop_count` times.
pub fn index_scan(
    p: &mut Planner<'_>,
    root: RootId,
    of: (RelId, Rc<IndexOptInfo>),
    clauses: Vec<IndexClause>,
    how: ScanOrder,
    outer: &Relids,
    loop_count: f64,
) -> SqlResult<Option<Path>> {
    let (rel, index) = of;
    let ScanOrder { pathkeys, orderbys, orderbycols, direction, only } = how;
    let scanned =
        Scanned { rel, index: &index, clauses: &clauses, orderbys: &orderbys, loop_count };
    let Some(cost) = cost_estimate(p, root, &scanned)? else { return Ok(None) };
    let mut others = other_conditions(p.st, &index.indrestrictinfo, &clauses);
    let info = baserel_param_info(p, root, rel, outer)?;
    if let Some(info) = &info {
        others.extend(other_conditions(p.st, &info.clauses, &clauses));
    }
    let scan = IndexPath {
        index: index.clone(),
        only,
        clauses,
        orderbys,
        orderbycols,
        direction,
        total_cost: 0.0,
        selectivity: 0.0,
    };
    let target = p.st[rel].reltarget.clone();
    let mut path = path(p, rel, target, PathKind::Index(Box::new(scan)));
    path.pathkeys = pathkeys;
    path.param_info = info;
    cost_index(p, root, &mut path, (cost, index.pages), &others, loop_count)?;
    if index.disabled {
        path.disabled_nodes = 1;
    }
    Ok(Some(path))
}

/// `create_group_result_path`: one row without any table, if the conditions hold.
pub fn group_result(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    target: Rc<PathTarget>,
    quals: Vec<Node>,
) -> SqlResult<Path> {
    let qual = cost_qual_eval(p.s, Some(&mut p.st.view(root)), &quals)?;
    let once = target.cost.startup + qual.startup + qual.per_tuple;
    let per_tuple = target.cost.per_tuple;
    Ok(Path {
        rows: 1.0,
        startup_cost: once,
        total_cost: once + cpu_tuple_cost(p.s) + per_tuple,
        ..path(p, rel, target, PathKind::GroupResult { quals })
    })
}

/// `is_projection_capable_path`: whether the node of a path can work out other expressions than those of its input.
pub fn can_project(path: &Path) -> bool {
    match path.kind {
        PathKind::Material { .. }
        | PathKind::Memoize { .. }
        | PathKind::Sort { .. }
        | PathKind::IncrementalSort { .. }
        | PathKind::Unique { .. }
        | PathKind::SetOp { .. }
        | PathKind::LockRows { .. }
        | PathKind::Limit { .. }
        | PathKind::ModifyTable(_)
        | PathKind::MergeAppend { .. }
        | PathKind::RecursiveUnion { .. }
        | PathKind::ProjectSet { .. } => false,
        PathKind::Append { .. } => path.is_dummy_append(),
        _ => true,
    }
}

/// `create_projection_path`: the rows of a path with other expressions.
pub fn projection(
    p: &Planner<'_>,
    rel: RelId,
    mut subpath: PathId,
    target: Rc<PathTarget>,
) -> Path {
    if let PathKind::Projection { subpath: inner, .. } = p.st[subpath].kind {
        subpath = inner;
    }
    let sub = &p.st[subpath];
    let old = &sub.target;
    let dummy = can_project(sub) || old.exprs == target.exprs;
    let startup = target.cost.startup - if dummy { old.cost.startup } else { 0.0 };
    let per_tuple = if dummy {
        target.cost.per_tuple - old.cost.per_tuple
    } else {
        cpu_tuple_cost(p.s) + target.cost.per_tuple
    };
    let mut path = over(p, rel, subpath, target, PathKind::Projection { subpath, dummy });
    path.startup_cost += startup;
    path.total_cost += startup + per_tuple * path.rows;
    path
}

/// `apply_projection_to_path`: the same path with other expressions, without a node for them when it can be.
pub fn apply_projection(
    p: &Planner<'_>,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
) -> Path {
    let old = &p.st[subpath];
    if !can_project(old) {
        return projection(p, rel, subpath, target);
    }
    let startup = target.cost.startup - old.target.cost.startup;
    let per_tuple = target.cost.per_tuple - old.target.cost.per_tuple;
    let mut path = old.clone();
    path.target = target;
    path.startup_cost += startup;
    path.total_cost += startup + per_tuple * path.rows;
    path
}

/// `create_sort_path`. `limit_tuples` is how many rows are wanted, or -1 for all.
pub fn sort(
    p: &Planner<'_>,
    rel: RelId,
    subpath: PathId,
    pathkeys: Vec<PathKey>,
    limit_tuples: f64,
) -> Path {
    let target = p.st[subpath].target.clone();
    let width = target.width;
    let mut path = over(p, rel, subpath, target, PathKind::Sort { subpath });
    (path.startup_cost, path.total_cost) =
        cost_sort(p.s, path.total_cost, path.rows, width, limit_tuples);
    path.disabled_nodes += i32::from(!p.s.guc.on("enable_sort", true));
    path.pathkeys = pathkeys;
    path
}

/// `create_incremental_sort_path`: the sort of rows that come in order by the first of the keys.
pub fn incremental_sort(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subpath: PathId,
    (pathkeys, presorted): (Vec<PathKey>, usize),
    limit_tuples: f64,
) -> SqlResult<Path> {
    let target = p.st[subpath].target.clone();
    let width = target.width;
    let mut path = over(p, rel, subpath, target, PathKind::IncrementalSort { subpath, presorted });
    let input = (path.startup_cost, path.total_cost);
    (path.startup_cost, path.total_cost) = cost_incremental_sort(
        p,
        root,
        &pathkeys[..presorted],
        input,
        path.rows,
        width,
        limit_tuples,
    )?;
    path.rows = path.rows.max(2.0);
    path.pathkeys = pathkeys;
    Ok(path)
}

/// `create_material_path`: the rows of a path, kept to be read again.
pub fn material(p: &Planner<'_>, rel: RelId, subpath: PathId) -> Path {
    let target = p.st[rel].reltarget.clone();
    let mut path = over(p, rel, subpath, target, PathKind::Material { subpath });
    let width = p.st[subpath].target.width;
    let input = (path.startup_cost, path.total_cost);
    (path.startup_cost, path.total_cost) = cost_material(p.s, input, path.rows, width);
    path
}

/// `create_memoize_path`: a path that needs columns of others, with what it gave for the last values of them kept. Its cost
/// is worked out when it is read again.
pub fn memoize(
    p: &Planner<'_>,
    rel: RelId,
    subpath: PathId,
    (param_exprs, hash_operators): (Vec<Node>, Vec<Oid>),
    (singlerow, binary_mode): (bool, bool),
    est_calls: f64,
) -> Path {
    let kind = PathKind::Memoize {
        subpath,
        hash_operators,
        param_exprs,
        singlerow,
        binary_mode,
        est_entries: 0,
        est_calls: clamp_row_est(est_calls),
        est_unique_keys: 0.0,
        est_hit_ratio: 0.0,
    };
    let mut path = over(p, rel, subpath, p.st[rel].reltarget.clone(), kind);
    path.startup_cost += cpu_tuple_cost(p.s);
    path.total_cost += cpu_tuple_cost(p.s);
    path
}

/// `create_limit_path`. The estimates are 0 when there is no such clause and -1 when it is not known.
pub fn limit(
    p: &Planner<'_>,
    rel: RelId,
    subpath: PathId,
    clauses: (Option<Node>, Option<Node>, LimitOption),
    offset_est: i64,
    count_est: i64,
) -> Path {
    let (offset, count, option) = clauses;
    let target = p.st[subpath].target.clone();
    let mut path =
        over(p, rel, subpath, target, PathKind::Limit { subpath, offset, count, option });
    path.param_info = None;
    adjust_limit(&mut path, offset_est, count_est);
    path
}

/// `adjust_limit_rows_costs`.
pub fn adjust_limit(path: &mut Path, offset_est: i64, count_est: i64) {
    let (input, startup, total) = (path.rows, path.startup_cost, path.total_cost);
    // One that is not known is taken for a tenth.
    let wanted = |est: i64| if est > 0 { est as f64 } else { clamp_row_est(input * 0.10) };
    if offset_est != 0 {
        let rows = wanted(offset_est).min(path.rows);
        if input > 0.0 {
            path.startup_cost += (total - startup) * rows / input;
        }
        path.rows = (path.rows - rows).max(1.0);
    }
    if count_est != 0 {
        let rows = wanted(count_est).min(path.rows);
        if input > 0.0 {
            path.total_cost = path.startup_cost + (total - startup) * rows / input;
        }
        path.rows = rows.max(1.0);
    }
}

/// `create_lockrows_path`. The rows may change while they wait for the lock, and with them their order.
pub fn lock_rows(
    p: &Planner<'_>,
    rel: RelId,
    subpath: PathId,
    row_marks: Vec<PlanRowMark>,
    epq_param: i32,
) -> Path {
    let target = p.st[subpath].target.clone();
    let kind = PathKind::LockRows { subpath, row_marks, epq_param };
    let mut path = over(p, rel, subpath, target, kind);
    path.param_info = None;
    path.parallel_safe = false;
    path.parallel_workers = 0;
    path.pathkeys = Vec::new();
    path.total_cost += cpu_tuple_cost(p.s) * path.rows;
    path
}

/// `create_modifytable_path`.
pub fn modify_table(p: &Planner<'_>, rel: RelId, modify: ModifyTablePath) -> Path {
    let subpath = modify.subpath;
    let returning = !modify.returning_lists.is_empty();
    let width = if returning { p.st[subpath].target.width } else { 0 };
    let target = PathTarget { width, ..(*p.st[rel].reltarget).clone() };
    let mut path = over(p, rel, subpath, Rc::new(target), PathKind::ModifyTable(Box::new(modify)));
    path.param_info = None;
    path.parallel_safe = false;
    path.parallel_workers = 0;
    path.pathkeys = Vec::new();
    if !returning {
        path.rows = 0.0;
    }
    path
}
