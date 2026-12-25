//! Translated from the parts of optimizer/path/allpaths.c, optimizer/util/pathnode.c and optimizer/path/pathkeys.c of the
//! reference (see NOTICE) about the relations whose rows are those of several others.
//!
//! The paths that several workers share are in `distributed/append.rs`.

use std::rc::Rc;

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::Node;

use super::all::{is_dummy, set_dummy, set_paths, set_size};
use super::bitmap::heap_path;
use super::cost::{cost_incremental_sort, cost_sort, cpu_tuple_cost, disabled, log2, pgs};
use super::equivclass::add_child_equivalences;
use super::keys::{
    SortInfo, is_redundant, pathkey_from_sortinfo, pathkeys_contained_in,
    pathkeys_count_contained_in,
};
use super::make::{
    ScanOrder, compare_costs, compare_fractional_costs, index_scan, material, memoize, offer, path,
    result_scan, seqscan,
};
use super::merge_keys::{cheapest_for_keys, has_useful_keys};
use super::sample::sample_scan;
use super::subquery::subquery_scan;
use crate::distributed::{append as parts, partial};
use crate::info::clause::PathKey;
use crate::info::path::{Path, PathKind, PlainScan};
use crate::info::rel::RelKind;
use crate::info::{PathId, Planner, RelId, Relids, RootId, State};
use crate::plan::planner::cheapest_fractional;
use crate::util::appendinfo::{adjust_all, adjust_rinfo, children_of};
use crate::util::cost::cpu_operator_cost;
use crate::util::exclude::is_excluded;
use crate::util::expr::{expr_type, expr_typmod};
use crate::util::joinrel::{appendrel_param_info, baserel_param_info};
use crate::util::partprune::{Boolean, match_boolean};
use crate::util::width::type_average_width;

/// `APPEND_CPU_COST_MULTIPLIER`: what to give a row costs, as a part of what it costs to read one.
pub(crate) const PART_OF_TUPLE: f64 = 0.5;

/// `set_append_rel_size`.
pub(super) fn set_append_size(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    p.s.check_stack()?;
    let relid = p.st[rel].relid;
    let r = &p.st[rel];
    // The whole row of a partition is not that of its table.
    let whole_row = r.attr(0).and_then(|at| r.attr_needed.get(at));
    if r.kind == RelKind::Base
        && r.part_keys.is_some()
        && whole_row.is_some_and(|needed| needed.is_empty())
        && p.s.guc.on("enable_partitionwise_join", false)
    {
        p.st[rel].consider_partitionwise_join = true;
    }
    let (mut tuples, mut rows, mut size) = (0.0, 0.0, 0.0);
    let mut widths = vec![0.0; p.st[rel].attr_widths.len()];
    for info in children_of(p.st, root, relid) {
        let child = p.st[root].base_rel(info.child_relid as i32)?;
        if is_dummy(p.st, child) {
            continue;
        }
        if is_excluded(p, root, child)? {
            set_dummy(p, child)?;
            continue;
        }
        let infos = [info];
        let mut joins = Vec::new();
        for rinfo in p.st[rel].joininfo.clone() {
            let relids = &p.st[rinfo].clause_relids;
            let of = &p.st[rel];
            if !relids.overlaps(&of.nulling_relids) && !relids.overlaps(&of.lateral_referencers) {
                joins.push(adjust_rinfo(p, root, &infos, rinfo)?);
            }
        }
        p.st[child].joininfo = joins;
        let ours = p.st[rel].reltarget.exprs.clone();
        let exprs = adjust_all(p, root, &infos, &ours)?;
        Rc::make_mut(&mut p.st[child].reltarget).exprs = exprs;
        if p.st[rel].has_eclass_joins || has_useful_keys(p.st, root, rel) {
            add_child_equivalences(p, root, &infos, rel, child)?;
        }
        p.st[child].has_eclass_joins = p.st[rel].has_eclass_joins;
        p.st[child].consider_partitionwise_join |= p.st[rel].consider_partitionwise_join;
        if p.st[rel].consider_parallel {
            partial::consider(p, root, child)?;
        }
        set_size(p, root, child)?;
        if is_dummy(p.st, child) {
            continue;
        }
        if !p.st[child].consider_parallel {
            p.st[rel].consider_parallel = false;
        }
        let of_child = p.st[child].rows;
        tuples += p.st[child].tuples;
        rows += of_child;
        size += f64::from(p.st[child].reltarget.width) * of_child;
        let theirs = p.st[child].reltarget.exprs.clone();
        for (our, their) in ours.iter().zip(&theirs) {
            let Node::Var(var) = our else { continue };
            let Some(at) = p.st[rel].attr(var.varattno).filter(|_| var.varno == relid) else {
                continue;
            };
            let known = match their {
                Node::Var(v) if v.varno == p.st[child].relid => {
                    let of = &p.st[child];
                    of.attr(v.varattno).and_then(|at| of.attr_widths.get(at)).copied()
                }
                _ => None,
            };
            let width = match known.filter(|w| *w > 0) {
                Some(width) => width,
                None => {
                    let (of, typmod) = (expr_type(p.s, their)?, expr_typmod(p.s, their)?);
                    type_average_width(p.s, of, typmod)?
                }
            };
            widths[at] += f64::from(width) * of_child;
        }
    }
    if rows <= 0.0 {
        return set_dummy(p, rel);
    }
    let mean = |all: f64| (all / rows).round_ties_even() as i32;
    let r = &mut p.st[rel];
    (r.tuples, r.rows) = (tuples, rows);
    Rc::make_mut(&mut r.reltarget).width = mean(size);
    r.attr_widths = widths.into_iter().map(mean).collect();
    Ok(())
}

/// `set_append_rel_pathlist`.
pub(super) fn set_append_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let mut live = Vec::new();
    for info in children_of(p.st, root, p.st[rel].relid) {
        let child = p.st[root].base_rel(info.child_relid as i32)?;
        if !p.st[rel].consider_parallel {
            p.st[child].consider_parallel = false;
        }
        set_paths(p, root, child)?;
        if !is_dummy(p.st, child) {
            live.push(child);
        }
    }
    add_append_paths(p, root, rel, &live)
}

/// The paths an `Append` is made of, and the relations of those that were taken into it: `AppendPathInput`.
#[derive(Clone, Debug, Default)]
pub struct Parts {
    paths: Vec<PathId>,
    sets: Vec<Relids>,
}

/// The paths below one that only puts them together.
fn below(kind: &PathKind) -> Option<(&[PathId], &[Relids])> {
    match kind {
        PathKind::Append { subpaths, sets, .. } | PathKind::MergeAppend { subpaths, sets, .. } => {
            Some((subpaths, sets))
        }
        _ => None,
    }
}

impl Parts {
    /// Some paths as they are.
    pub fn of(paths: Vec<PathId>) -> Parts {
        Parts { paths, sets: Vec::new() }
    }

    fn take(&mut self, st: &State, id: PathId, paths: &[PathId], sets: &[Relids]) {
        self.paths.extend(paths);
        self.sets.push(st[st[id].parent].relids.clone());
        self.sets.extend(sets.iter().cloned());
    }

    /// `accumulate_append_subpath`: adds a path, or those it puts together.
    fn add(&mut self, st: &State, id: PathId) {
        match below(&st[id].kind) {
            Some((paths, sets)) => self.take(st, id, paths, sets),
            None => self.paths.push(id),
        }
    }

    /// `get_singleton_append_subpath`: the same only when it is one, so that the order stays.
    fn add_in_order(&mut self, st: &State, id: PathId) {
        match below(&st[id].kind) {
            Some((paths @ [_], sets)) => self.take(st, id, paths, sets),
            _ => self.paths.push(id),
        }
    }
}

/// `add_paths_to_append_rel`: the paths of a relation from those of its children that have rows.
pub fn add_append_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    live: &[RelId],
) -> SqlResult<()> {
    let (mut total, mut startup) = (Some(Parts::default()), Some(Parts::default()));
    let mut orders: Vec<Vec<PathKey>> = Vec::new();
    let mut outers: Vec<Relids> = Vec::new();
    let fraction = p.st[root].tuple_fraction;
    for child in live.iter().copied() {
        let r = &p.st[child];
        let cheapest = r.cheapest_total_path.filter(|id| p.st[*id].param_info.is_none());
        total = total.zip(cheapest).map(|(mut parts, id)| {
            parts.add(p.st, id);
            parts
        });
        let first = r.cheapest_startup_path.filter(|_| p.st[rel].consider_startup);
        let first = match first {
            Some(_) if fraction > 0.0 => Some(cheapest_fractional(p.st, child, fraction)?),
            first => first,
        };
        startup = startup.zip(first).map(|(mut parts, id)| {
            parts.add(p.st, id);
            parts
        });
        for path in p.st[child].pathlist.iter().map(|id| &p.st[*id]) {
            if !path.pathkeys.is_empty() && !orders.contains(&path.pathkeys) {
                orders.push(path.pathkeys.clone());
            }
            let outer = path.req_outer();
            if !outer.is_empty() && !outers.contains(&outer) {
                outers.push(outer);
            }
        }
    }
    let none = Relids::new();
    let has_total = total.is_some();
    for parts in total.into_iter().chain(startup) {
        let made = append(p, root, rel, parts, Vec::new(), &none)?;
        offer(p.st, made);
    }
    if has_total {
        ordered(p, root, rel, live, &orders)?;
    }
    for outer in outers {
        let mut parts = Some(Parts::default());
        for child in live.iter().copied() {
            let found = parameterized(p, root, child, &outer)?;
            parts = parts.zip(found).map(|(mut parts, id)| {
                parts.add(p.st, id);
                parts
            });
            if parts.is_none() {
                break;
            }
        }
        if let Some(parts) = parts {
            let made = append(p, root, rel, parts, Vec::new(), &outer)?;
            offer(p.st, made);
        }
    }
    parts::offer_appends(p, root, rel, live)
}

/// `get_cheapest_parameterized_child_path`: the best path of a child with the columns of just these others.
fn parameterized(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    outer: &Relids,
) -> SqlResult<Option<PathId>> {
    let fits = |st: &State, id: PathId| st[id].req_outer().is_subset(outer);
    let better = |st: &State, new: PathId, old: Option<PathId>| {
        old.is_none_or(|old| compare_costs(&st[old], &st[new], false).is_gt())
    };
    let mut best = None;
    for id in p.st[rel].pathlist.iter().copied() {
        if fits(p.st, id) && better(p.st, id, best) {
            best = Some(id);
        }
    }
    if best.is_some_and(|id| p.st[id].req_outer() == *outer) {
        return Ok(best);
    }
    let mut best = None;
    for mut id in p.st[rel].pathlist.clone() {
        if !fits(p.st, id) || !better(p.st, id, best) {
            continue;
        }
        if p.st[id].req_outer() != *outer {
            let Some(made) = reparameterize(p, root, id, outer, 1.0)? else { continue };
            id = made;
            if !better(p.st, id, best) {
                continue;
            }
        }
        best = Some(id);
    }
    Ok(best)
}

/// `reparameterize_path`: a path as one that has the columns of more relations. `None` when its kind cannot.
fn reparameterize(
    p: &mut Planner<'_>,
    root: RootId,
    id: PathId,
    outer: &Relids,
    loop_count: f64,
) -> SqlResult<Option<PathId>> {
    let old = p.st[id].clone();
    if !old.req_outer().is_subset(outer) {
        return Ok(None);
    }
    let rel = old.parent;
    let made = match &old.kind {
        PathKind::Scan(PlainScan::Seq | PlainScan::Remote) => seqscan(p, root, rel, outer)?,
        PathKind::Scan(PlainScan::Sample) => sample_scan(p, root, rel, outer)?,
        PathKind::Scan(PlainScan::Result) => result_scan(p, root, rel, outer)?,
        PathKind::Index(scan) => {
            let how = ScanOrder {
                pathkeys: old.pathkeys.clone(),
                orderbys: scan.orderbys.clone(),
                orderbycols: scan.orderbycols.clone(),
                direction: scan.direction,
                only: scan.only,
            };
            let of = (rel, scan.index.clone());
            let made = index_scan(p, root, of, scan.clauses.clone(), how, outer, loop_count)?;
            let Some(made) = made else { return Ok(None) };
            made
        }
        PathKind::BitmapHeap { qual } => heap_path(p, root, rel, *qual, outer, loop_count)?,
        PathKind::SubqueryScan { subpath } => {
            let is_trivial = p.st[*subpath].total_cost == old.total_cost;
            subquery_scan(p, root, rel, (*subpath, is_trivial), old.pathkeys.clone(), outer)?
        }
        PathKind::Append { subpaths, sets, .. } => {
            let mut parts = Parts { paths: Vec::new(), sets: sets.clone() };
            for sub in subpaths {
                let Some(sub) = reparameterize(p, root, *sub, outer, loop_count)? else {
                    return Ok(None);
                };
                parts.paths.push(sub);
            }
            append(p, root, rel, parts, old.pathkeys.clone(), outer)?
        }
        PathKind::Material { subpath } => {
            let Some(sub) = reparameterize(p, root, *subpath, outer, loop_count)? else {
                return Ok(None);
            };
            material(p, rel, sub)
        }
        PathKind::Memoize {
            subpath,
            hash_operators,
            param_exprs,
            singlerow,
            binary_mode,
            est_calls,
            ..
        } => {
            let Some(sub) = reparameterize(p, root, *subpath, outer, loop_count)? else {
                return Ok(None);
            };
            let by = (param_exprs.clone(), hash_operators.clone());
            memoize(p, rel, sub, by, (*singlerow, *binary_mode), *est_calls)
        }
        _ => return Ok(None),
    };
    Ok(Some(p.st.add_path_node(made)))
}

/// `get_cheapest_fractional_path_for_pathkeys`.
pub fn cheapest_fraction_for_keys(
    st: &State,
    paths: &[PathId],
    keys: &[PathKey],
    fraction: f64,
) -> Option<PathId> {
    let mut best: Option<PathId> = None;
    for id in paths.iter().copied() {
        let better =
            best.is_none_or(|b| compare_fractional_costs(&st[b], &st[id], fraction).is_gt());
        let path = &st[id];
        if better && pathkeys_contained_in(keys, &path.pathkeys) && !path.is_parameterized() {
            best = Some(id);
        }
    }
    best
}

/// `generate_orderedappend_paths`: the paths that keep some order of the children.
fn ordered(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    live: &[RelId],
    orders: &[Vec<PathKey>],
) -> SqlResult<()> {
    let (mut up, mut down) = ((Vec::new(), true), (Vec::new(), true));
    let is_simple = p.st[rel].is_simple();
    let part = p.st[rel].part.clone().filter(|_| is_simple);
    if let Some(bounds) = part.as_ref().and_then(|part| part.desc.bounds.as_ref())
        && bounds.are_ordered(&p.st[rel].live_parts)
    {
        up = partition_keys(p, root, rel, false)?;
        down = partition_keys(p, root, rel, true)?;
    }
    let goes = |keys: &[PathKey], (of, partial): &(Vec<PathKey>, bool)| {
        pathkeys_contained_in(keys, of) || (!partial && pathkeys_contained_in(of, keys))
    };
    let fraction = p.st[root].tuple_fraction;
    for keys in orders {
        let forward = goes(keys, &up);
        let backward = !forward && goes(keys, &down);
        // By the cost of the first row, by that of all and by that of a part of them.
        let mut parts = [Parts::default(), Parts::default(), Parts::default()];
        let (mut first_differs, mut part_differs) = (false, false);
        let mut children = live.to_vec();
        if backward {
            children.reverse();
        }
        for child in children {
            let list = &p.st[child].pathlist;
            let first = cheapest_for_keys(p.st, list, keys, true);
            let all = cheapest_for_keys(p.st, list, keys, false);
            let (first, all) = match (first, all, p.st[child].cheapest_total_path) {
                (Some(first), Some(all), _) => (first, all),
                (_, _, Some(best)) => (best, best),
                _ => return Ok(()),
            };
            let mut some = None;
            if fraction > 0.0 {
                let of = if fraction >= 1.0 { fraction / p.st[all].rows } else { fraction };
                some = cheapest_fraction_for_keys(p.st, list, keys, of);
                part_differs |= some.is_some_and(|id| id != all);
                some = some.or(Some(all));
            }
            first_differs |= first != all;
            for (parts, id) in parts.iter_mut().zip([Some(first), Some(all), some]) {
                let Some(id) = id else { continue };
                if forward || backward {
                    parts.add_in_order(p.st, id);
                } else {
                    parts.add(p.st, id);
                }
            }
        }
        let [first, all, some] = parts;
        let some = Some(some).filter(|some| part_differs && !some.paths.is_empty());
        let wanted = [Some(first), first_differs.then_some(all), some];
        for parts in wanted.into_iter().flatten() {
            let made = if forward || backward {
                append(p, root, rel, parts, keys.clone(), &Relids::new())?
            } else {
                merge_append(p, root, rel, parts, keys.clone())?
            };
            offer(p.st, made);
        }
    }
    Ok(())
}

/// `build_partition_pathkeys`: the order the partitions are in, and whether some column of their key is left out of it.
fn partition_keys(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    backward: bool,
) -> SqlResult<(Vec<PathKey>, bool)> {
    let Some(part) = p.st[rel].part.clone() else { return Ok((Vec::new(), true)) };
    let relids = p.st[rel].relids.clone();
    let mut keys = Vec::new();
    for (expr, column) in part.exprs.iter().zip(&part.key.columns) {
        let info = SortInfo {
            opfamily: column.family,
            opcintype: column.input_type,
            collation: column.collation,
            reverse: backward,
            nulls_first: backward,
            sortref: 0,
        };
        match pathkey_from_sortinfo(p, root, expr, info, &relids, false)? {
            Some(key) if is_redundant(p.st, &key, &keys) => {}
            Some(key) => keys.push(key),
            None if is_known_boolean(p, rel, column.family, expr)? => {}
            None => return Ok((keys, true)),
        }
    }
    Ok((keys, false))
}

/// `partkey_is_bool_constant_for_query`: whether the query wants only one value of a column that is a boolean.
fn is_known_boolean(
    p: &mut Planner<'_>,
    rel: RelId,
    family: teseladb_rel_core::Oid,
    key: &Node,
) -> SqlResult<bool> {
    for rinfo in p.st[rel].baserestrictinfo.clone() {
        if p.st[rinfo].pseudoconstant {
            continue;
        }
        let clause = p.st[rinfo].clause.clone();
        if matches!(match_boolean(p.s, family, &clause, key)?, Boolean::Is(_)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How many rows are wanted of a relation: all when others are joined to it later.
pub(crate) fn wanted_rows(st: &State, root: RootId, rel: RelId) -> f64 {
    if st[rel].relids == st[root].all_query_rels { st[root].limit_tuples } else { -1.0 }
}

/// What the rows of a path cost in an order, with a sort when it has another.
struct InOrder {
    rows: f64,
    disabled: i32,
    startup: f64,
    total: f64,
}

fn in_order(
    p: &mut Planner<'_>,
    root: RootId,
    id: PathId,
    keys: &[PathKey],
    limit: f64,
) -> SqlResult<InOrder> {
    let path = &p.st[id];
    let presorted = pathkeys_count_contained_in(keys, &path.pathkeys);
    let (mut rows, width) = (path.rows, path.target.width);
    let (mut disabled, mut startup, mut total) =
        (path.disabled_nodes, path.startup_cost, path.total_cost);
    if presorted < keys.len() {
        if presorted > 0 && p.s.guc.on("enable_incremental_sort", true) {
            let input = (startup, total);
            (startup, total) =
                cost_incremental_sort(p, root, &keys[..presorted], input, rows, width, limit)?;
            rows = rows.max(2.0);
        } else {
            (startup, total) = cost_sort(p.s, total, rows, width, limit);
            disabled += i32::from(!p.s.guc.on("enable_sort", true));
        }
    }
    Ok(InOrder { rows, disabled, startup, total })
}

/// `create_append_path`, with `cost_append`.
pub fn append(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    parts: Parts,
    pathkeys: Vec<PathKey>,
    outer: &Relids,
) -> SqlResult<Path> {
    let limit_tuples = wanted_rows(p.st, root, rel);
    let subpaths = parts.paths.clone();
    let kind = PathKind::Append {
        first_partial: subpaths.len(),
        subpaths: parts.paths,
        limit_tuples,
        sets: parts.sets,
    };
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), kind);
    made.param_info = if p.st[rel].kind == RelKind::Base && !subpaths.is_empty() {
        baserel_param_info(p, root, rel, outer)?
    } else {
        appendrel_param_info(p.st, rel, outer)
    };
    made.parallel_safe &= subpaths.iter().all(|id| p.st[*id].parallel_safe);
    if let [only] = subpaths[..] {
        // There will be no node for it.
        let only = &p.st[only];
        made.rows = only.rows;
        made.disabled_nodes = only.disabled_nodes;
        (made.startup_cost, made.total_cost) = (only.startup_cost, only.total_cost);
        made.pathkeys = only.pathkeys.clone();
        return Ok(made);
    }
    made.disabled_nodes = disabled(p.st, rel, pgs::APPEND | pgs::CONSIDER_NONPARTIAL);
    for (i, id) in subpaths.iter().enumerate() {
        let sub = in_order(p, root, *id, &pathkeys, limit_tuples)?;
        made.rows += sub.rows;
        made.disabled_nodes += sub.disabled;
        // In an order each one may have to be read whole before the next one gives its first row.
        if i == 0 || !pathkeys.is_empty() {
            made.startup_cost += sub.startup;
        }
        made.total_cost += sub.total;
    }
    made.total_cost += cpu_tuple_cost(p.s) * PART_OF_TUPLE * made.rows;
    made.pathkeys = pathkeys;
    Ok(made)
}

/// `create_merge_append_path`, with `cost_merge_append`.
pub fn merge_append(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    parts: Parts,
    pathkeys: Vec<PathKey>,
) -> SqlResult<Path> {
    let limit_tuples = wanted_rows(p.st, root, rel);
    let subpaths = parts.paths.clone();
    let kind = PathKind::MergeAppend { subpaths: parts.paths, limit_tuples, sets: parts.sets };
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), kind);
    for id in &subpaths {
        let sub = in_order(p, root, *id, &pathkeys, limit_tuples)?;
        made.rows += p.st[*id].rows;
        made.parallel_safe &= p.st[*id].parallel_safe;
        made.disabled_nodes += sub.disabled;
        made.startup_cost += sub.startup;
        made.total_cost += sub.total;
    }
    made.pathkeys = pathkeys;
    if subpaths.len() == 1 {
        return Ok(made);
    }
    // The next row is found in a heap with one of each.
    let streams = subpaths.len().max(2) as f64;
    let compare = 2.0 * cpu_operator_cost(p.s);
    let startup = compare * streams * log2(streams);
    let run = made.rows * compare * log2(streams);
    let run = run + cpu_tuple_cost(p.s) * PART_OF_TUPLE * made.rows;
    made.disabled_nodes += disabled(p.st, rel, pgs::MERGE_APPEND | pgs::CONSIDER_NONPARTIAL);
    made.startup_cost += startup;
    made.total_cost += startup + run;
    Ok(made)
}
