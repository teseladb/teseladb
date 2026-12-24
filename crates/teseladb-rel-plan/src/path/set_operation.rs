//! Translated from `create_setop_path` and `create_recursiveunion_path` of optimizer/util/pathnode.c, `cost_recursive_union` of
//! optimizer/path/costsize.c and `EstimateSetOpHashTableSpace` of executor/nodeSetOp.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_nodes::{Node, SetOpCmd, SetOpStrategy};

use super::cost::{cpu_tuple_cost, pgs};
use super::group::{hash_memory_limit, tuple_table_size};
use super::make::path;
use crate::info::path::{Path, PathKind};
use crate::info::{PathId, Planner, RelId, RootId};
use crate::util::cost::cpu_operator_cost;

/// `create_setop_path`: the rows of a side that are in the other one too, or that are not.
pub fn set_operation(
    p: &Planner<'_>,
    rel: RelId,
    (left, right): (PathId, PathId),
    (cmd, strategy): (SetOpCmd, SetOpStrategy),
    group_list: Vec<Node>,
    (num_groups, rows): (f64, f64),
) -> Path {
    /// The counts of a group: how many of its rows came from each side.
    const COUNTS: f64 = 16.0;
    let keys = group_list.len() as f64;
    let kind = PathKind::SetOp { left, right, cmd, strategy, group_list, num_groups };
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), kind);
    let (left, right) = (&p.st[left], &p.st[right]);
    made.parallel_safe = p.st[rel].consider_parallel && left.parallel_safe && right.parallel_safe;
    made.parallel_workers = left.parallel_workers + right.parallel_workers;
    made.disabled_nodes = left.disabled_nodes + right.disabled_nodes;
    let read = left.total_cost
        + right.total_cost
        + cpu_operator_cost(p.s) * (left.rows + right.rows) * keys;
    if strategy == SetOpStrategy::SetopSorted {
        made.pathkeys = left.pathkeys.clone();
        made.startup_cost = left.startup_cost + right.startup_cost;
    } else {
        made.startup_cost = read;
        made.disabled_nodes += i32::from(!p.s.guc.on("enable_hashagg", true));
        let size = tuple_table_size(num_groups, left.target.width, COUNTS);
        made.disabled_nodes += i32::from(size >= hash_memory_limit(p.s));
    }
    made.total_cost = read + cpu_operator_cost(p.s) * rows;
    made.rows = rows;
    made
}

/// `create_recursiveunion_path`: the rows of a start and those that come out of them again and again. It is taken as if it
/// went round ten times.
pub fn recursive_union(
    p: &Planner<'_>,
    root: RootId,
    rel: RelId,
    (left, right): (PathId, PathId),
    (distinct_list, num_groups): (Vec<Node>, f64),
) -> Path {
    const TIMES: f64 = 10.0;
    let wt_param = p.st[root].wt_param_id;
    let kind = PathKind::RecursiveUnion { left, right, distinct_list, wt_param, num_groups };
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), kind);
    let (left, right) = (&p.st[left], &p.st[right]);
    made.parallel_safe = p.st[rel].consider_parallel && left.parallel_safe && right.parallel_safe;
    made.parallel_workers = left.parallel_workers;
    made.rows = left.rows + TIMES * right.rows;
    made.startup_cost = left.startup_cost;
    made.total_cost = left.total_cost + TIMES * right.total_cost + cpu_tuple_cost(p.s) * made.rows;
    let needs = if made.parallel_workers == 0 { pgs::CONSIDER_NONPARTIAL } else { 0 };
    made.disabled_nodes = i32::from(p.st[rel].pgs_mask & needs != needs);
    Rc::make_mut(&mut made.target).width = left.target.width.max(right.target.width);
    made
}
