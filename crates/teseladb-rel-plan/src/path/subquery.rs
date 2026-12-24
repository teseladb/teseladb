//! Translated from the subqueries of optimizer/path/allpaths.c, `convert_subquery_pathkeys` of optimizer/path/pathkeys.c and
//! `set_subquery_size_estimates` of optimizer/path/costsize.c of the reference (see NOTICE): the paths of what is not a table.

use teseladb_rel_core::ids::pg_opfamily::INTEGER_BTREE_FAM_OID;
use teseladb_rel_core::ids::pg_type::INT8OID;
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, Node, Query, TargetEntry};

use super::all::{is_dummy, set_baserel_size, set_dummy};
use super::cost::{cost_ctescan, cost_functionscan, cost_subqueryscan};
use super::equivclass::{SortItem, canonical as canonical_expr, class_for_sort};
use super::keys::{SortInfo, canonical, is_redundant, pathkey_from_sortinfo};
use super::make::{offer, path};
use super::pushdown::push_quals;
use crate::distributed::partial;
use crate::info::clause::PathKey;
use crate::info::path::{Path, PathKind, PlainScan};
use crate::info::rel::UpperRel;
use crate::info::target::entry;
use crate::info::{PathId, Planner, RelId, Relids, RootId, State};
use crate::plan::ctes::{cte_plan, recursive_root};
use crate::plan::planner::{Level, choose_plan_name, subquery_planner};
use crate::selfuncs::clamp_row_est;
use crate::util::clauses::contain_volatile_functions;
use crate::util::expr::{expr_collation, expr_type, expr_typmod, returns_set};
use crate::util::joinrel::baserel_param_info;
use crate::util::make::constant;
use crate::util::relnode::fetch_upper_rel;
use crate::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

/// `set_subquery_pathlist`: plans a subquery of the `FROM`, with the conditions on what it gives that can go inside.
pub fn set_subquery_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let varno = p.st[rel].relid;
    let rte = p.st[root].rte(varno)?.clone();
    let query = rte.subquery.as_deref().cloned();
    let mut query = query.ok_or_else(|| SqlError::internal("a subquery that is not there"))?;
    let used = push_quals(p, rel, &rte, &mut query)?;
    remove_unused_outputs(p, rel, &mut query, used)?;
    // When all of its rows are read, there is no reason to look for a path that gives the first ones soon.
    let r = &p.st[root];
    let reads_all = r.parse.has_aggs
        || !r.parse.group_clause.is_empty()
        || !r.parse.grouping_sets.is_empty()
        || r.has_having_qual
        || !r.parse.distinct_clause.is_empty()
        || !r.parse.sort_clause.is_empty()
        || r.all_baserels.len() > 1;
    let fraction = if reads_all { 0.0 } else { r.tuple_fraction };
    let name = rte.eref.as_ref().and_then(|eref| eref.aliasname.as_deref()).unwrap_or("");
    let name = choose_plan_name(&mut p.st.glob, name, false);
    let columns = query.target_list.len();
    let level = Level { name: Some(name), parent: Some(root), fraction, ..Level::default() };
    let subroot = subquery_planner(p, query, level)?;
    p.st[rel].subroot = Some(subroot);
    p.st[rel].subplan_params = std::mem::take(&mut p.st[root].plan_params);
    let last = fetch_upper_rel(p.st, subroot, UpperRel::Final, &Relids::new());
    if is_dummy(p.st, last) {
        return set_dummy(p, rel);
    }
    set_subquery_size(p, root, rel, subroot)?;
    let exprs = &p.st[rel].reltarget.exprs;
    let in_place = |(i, expr): (usize, &Node)| matches!(expr, Node::Var(v) if v.varno == varno && v.varattno as usize == i + 1);
    let is_trivial = exprs.len() == columns && exprs.iter().enumerate().all(in_place);
    let outer = p.st[rel].lateral_relids.clone();
    let all = p.st[last].pathlist.clone().into_iter().map(|id| (id, false));
    let mut paths: Vec<_> = all.collect();
    if p.st[rel].consider_parallel && outer.is_empty() {
        paths.extend(p.st[last].partial_pathlist.iter().map(|id| (*id, true)));
    }
    for (subpath, is_partial) in paths {
        let tlist = p.st[subpath].target.to_tlist();
        let keys = p.st[subpath].pathkeys.clone();
        let pathkeys = subquery_pathkeys(p, root, rel, &keys, &tlist)?;
        let path = subquery_scan(p, root, rel, (subpath, is_trivial), pathkeys, &outer)?;
        if is_partial {
            partial::offer(p.st, path);
        } else {
            offer(p.st, path);
        }
    }
    Ok(())
}

/// `create_subqueryscan_path`: the rows of a path of the subquery, which may come out as they are.
pub fn subquery_scan(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    (subpath, is_trivial): (PathId, bool),
    pathkeys: Vec<PathKey>,
    outer: &Relids,
) -> SqlResult<Path> {
    let kind = PathKind::SubqueryScan { subpath };
    let mut path = path(p, rel, p.st[rel].reltarget.clone(), kind);
    path.param_info = baserel_param_info(p, root, rel, outer)?;
    path.pathkeys = pathkeys;
    path.parallel_safe &= p.st[subpath].parallel_safe;
    path.parallel_workers = p.st[subpath].parallel_workers;
    cost_subqueryscan(p, root, &mut path, subpath, is_trivial)?;
    Ok(path)
}

/// `set_subquery_size_estimates`.
pub fn set_subquery_size(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subroot: RootId,
) -> SqlResult<()> {
    let last = fetch_upper_rel(p.st, subroot, UpperRel::Final, &Relids::new());
    let best = p.st[last].cheapest_total_path;
    let best = best.ok_or_else(|| SqlError::internal("a subquery without a path"))?;
    p.st[rel].tuples = p.st[best].rows;
    let (min, max) = (p.st[rel].min_attr, p.st[rel].max_attr);
    let mut widths = Vec::new();
    let parse = &p.st[subroot].parse;
    for column in parse.target_list.iter().filter_map(entry) {
        if column.resjunk || column.resno < min || column.resno > max {
            continue;
        }
        let width = match &column.expr {
            Some(Node::Var(v)) if parse.set_operations.is_none() => {
                let of = &p.st[p.st[subroot].base_rel(v.varno)?];
                let place = usize::try_from(v.varattno - of.min_attr).ok();
                place.and_then(|place| of.attr_widths.get(place)).copied().unwrap_or(0)
            }
            _ => 0,
        };
        widths.push(((column.resno - min) as usize, width));
    }
    for (place, width) in widths {
        if let Some(known) = p.st[rel].attr_widths.get_mut(place) {
            *known = width;
        }
    }
    set_baserel_size(p, root, rel)
}

/// `remove_unused_subquery_outputs`: a column nobody reads is a null. `used` are some that are read.
fn remove_unused_outputs(
    p: &mut Planner<'_>,
    rel: RelId,
    query: &mut Query,
    mut used: Bitmapset,
) -> SqlResult<()> {
    let is_plain_distinct = !query.distinct_clause.is_empty() && !query.has_distinct_on;
    if query.set_operations.is_some() || is_plain_distinct {
        return Ok(());
    }
    let relation = &p.st[rel];
    for expr in &relation.reltarget.exprs {
        pull_varattnos(expr, relation.relid, &mut used)?;
    }
    for rinfo in &relation.baserestrictinfo {
        pull_varattnos(&p.st[*rinfo].clause, relation.relid, &mut used)?;
    }
    let is_used = |attno: i16| {
        used.contains(usize::try_from(i32::from(attno) - FIRST_LOW_INVALID_ATTRIBUTE).unwrap_or(0))
    };
    if is_used(0) {
        // The row whole.
        return Ok(());
    }
    for node in &mut query.target_list {
        let Node::TargetEntry(column) = node else { continue };
        let is_needed = column.ressortgroupref != 0 || column.resjunk || is_used(column.resno);
        let Some(expr) = &mut column.expr else { continue };
        if is_needed
            || (query.has_target_sr_fs && returns_set(expr)?)
            || contain_volatile_functions(p.s, expr)?
        {
            continue;
        }
        let (of, typmod) = (expr_type(p.s, expr)?, expr_typmod(p.s, expr)?);
        *expr = constant(p.s, of, typmod, expr_collation(expr)?, None)?.into();
    }
    Ok(())
}

/// `find_var_for_subquery_tle`: the column of the query around that is one of the subquery.
fn outer_column(st: &State, rel: RelId, column: &TargetEntry) -> Option<Node> {
    if column.resjunk {
        return None;
    }
    let relation = &st[rel];
    let is_it = |expr: &&Node| matches!(expr, Node::Var(v) if v.varno == relation.relid && v.varattno == column.resno);
    relation.reltarget.exprs.iter().find(is_it).cloned()
}

/// `convert_subquery_pathkeys`: the order of a subquery as the query around sees it.
pub fn subquery_pathkeys(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    keys: &[PathKey],
    tlist: &[Node],
) -> SqlResult<Vec<PathKey>> {
    let mut found: Vec<PathKey> = Vec::new();
    for key in keys {
        let class = p.st[key.ec].clone();
        let mut best: Option<(usize, PathKey)> = None;
        for member in &class.members {
            let member = p.st[*member].clone();
            for column in tlist.iter().filter_map(entry) {
                if class.has_volatile && column.ressortgroupref != class.sortref {
                    continue;
                }
                let Some(outer) = outer_column(p.st, rel, column) else { continue };
                if !class.has_volatile {
                    let expr = column.expr.clone().unwrap_or_default();
                    let expr = canonical_expr(p, expr, member.datatype, class.collation)?;
                    if expr != member.expr {
                        continue;
                    }
                }
                let item = SortItem {
                    opfamilies: &class.opfamilies,
                    opcintype: member.datatype,
                    collation: class.collation,
                    sortref: 0,
                };
                let relids = p.st[rel].relids.clone();
                let Some(ec) = class_for_sort(p, root, &outer, item, &relids, false)? else {
                    continue;
                };
                let outer = canonical(p.st, root, PathKey { ec, ..*key })?;
                // One that others can use, or that is what the query asks for at this place, is better.
                let is_wanted = p.st[root].query_pathkeys.get(found.len()) == Some(&outer);
                let score = p.st[outer.ec].members.len() + usize::from(is_wanted);
                if best.as_ref().is_none_or(|(known, _)| score > *known) {
                    best = Some((score, outer));
                }
            }
        }
        let Some((_, best)) = best else { break };
        if !is_redundant(p.st, &best, &found) {
            found.push(best);
        }
    }
    Ok(found)
}

/// `set_cte_pathlist` and `set_worktable_pathlist`: the rows of a query of `WITH`, or those so far of a recursive one.
pub fn set_cte_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    /// How many rows a step of a recursive query works over, for each one of its start.
    const WORKTABLE_FACTOR: f64 = 10.0;
    let rte = p.st[root].rte(p.st[rel].relid)?.clone();
    let mut pathkeys = Vec::new();
    let scan = if rte.self_reference {
        let owner = recursive_root(p.st, root, &rte)?;
        let missing = || SqlError::internal("could not find path for a recursive query");
        let start = p.st[owner].non_recursive_path.ok_or_else(missing)?;
        let factor = p.s.guc.real("recursive_worktable_factor", WORKTABLE_FACTOR);
        p.st[rel].tuples = clamp_row_est(factor * p.st[start].rows);
        set_baserel_size(p, root, rel)?;
        PlainScan::WorkTable
    } else {
        let place = cte_plan(p.st, root, &rte)?;
        let missing = || SqlError::internal("could not find the plan of a query of WITH");
        let glob = &p.st.glob;
        let plan = glob.subplans.get(place).and_then(Node::plan).ok_or_else(missing)?;
        let (rows, tlist) = (plan.plan_rows, plan.targetlist.clone());
        let known = glob.subpaths.get(place).copied().flatten().ok_or_else(missing)?;
        p.st[rel].tuples = rows;
        set_baserel_size(p, root, rel)?;
        let keys = p.st[known].pathkeys.clone();
        pathkeys = subquery_pathkeys(p, root, rel, &keys, &tlist)?;
        PlainScan::Cte
    };
    let outer = p.st[rel].lateral_relids.clone();
    let mut path = path(p, rel, p.st[rel].reltarget.clone(), PathKind::Scan(scan));
    path.param_info = baserel_param_info(p, root, rel, &outer)?;
    path.pathkeys = pathkeys;
    cost_ctescan(p, root, &mut path)?;
    offer(p.st, path);
    Ok(())
}

/// `set_function_pathlist`.
pub fn set_function_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let relid = p.st[rel].relid;
    let mut pathkeys = Vec::new();
    if p.st[root].rte(relid)?.funcordinality {
        // The number of the row is in order.
        let last = p.st[rel].max_attr;
        let is_number = |expr: &&Node| {
            matches!(expr, Node::Var(v)
                if v.varattno == last && v.varno == relid && v.varlevelsup == 0)
        };
        if let Some(number) = p.st[rel].reltarget.exprs.iter().find(is_number).cloned() {
            let info = SortInfo {
                opfamily: INTEGER_BTREE_FAM_OID,
                opcintype: INT8OID,
                collation: Oid::INVALID,
                reverse: false,
                nulls_first: false,
                sortref: 0,
            };
            let relids = p.st[rel].relids.clone();
            pathkeys.extend(pathkey_from_sortinfo(p, root, &number, info, &relids, false)?);
        }
    }
    let outer = p.st[rel].lateral_relids.clone();
    let kind = PathKind::Scan(PlainScan::Function);
    let mut path = path(p, rel, p.st[rel].reltarget.clone(), kind);
    path.param_info = baserel_param_info(p, root, rel, &outer)?;
    path.pathkeys = pathkeys;
    cost_functionscan(p, root, &mut path)?;
    offer(p.st, path);
    Ok(())
}
