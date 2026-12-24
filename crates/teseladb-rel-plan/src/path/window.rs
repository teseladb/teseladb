//! Translated from `create_windowagg_path` of optimizer/util/pathnode.c and `cost_windowagg` of optimizer/path/costsize.c of
//! the reference (see NOTICE): the path of the functions of a window.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::{INT2OID, INT4OID, INT8OID};
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_OFFSET_FOLLOWING,
    FRAMEOPTION_END_OFFSET_PRECEDING, FRAMEOPTION_END_UNBOUNDED_FOLLOWING, FRAMEOPTION_ROWS, Node,
    WindowClause, WindowFunc,
};

use super::cost::cpu_tuple_cost;
use super::make::over;
use crate::info::path::{Path, PathKind};
use crate::info::target::PathTarget;
use crate::info::{PathId, Planner, RelId, RootId};
use crate::plan::grouping::exprs_of;
use crate::selfuncs::clamp_row_est;
use crate::selfuncs::groups::estimate_num_groups;
use crate::selfuncs::scalar::DEFAULT_INEQ_SEL;
use crate::util::cost::{QualCost, cost_qual_eval, cpu_operator_cost, function_cost};

/// What a window works out: its functions, the conditions that stop it and those that its rows have to meet.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct Work<'a> {
    pub functions: &'a [WindowFunc],
    pub run_condition: Vec<Node>,
    pub qual: Vec<Node>,
    pub topwindow: bool,
}

/// `create_windowagg_path`.
pub fn windowagg(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    subpath: PathId,
    target: Rc<PathTarget>,
    winclause: &WindowClause,
    work: Work<'_>,
) -> SqlResult<Path> {
    let Work { functions, run_condition, qual, topwindow } = work;
    let cost = target.cost;
    let winclause = Box::new(winclause.clone());
    let keys = winclause.partition_clause.len() + winclause.order_clause.len();
    let (mut startup, mut each) = (0.0, 0.0);
    for function in functions {
        each += function_cost(p.s, function.winfnoid)?;
        let QualCost { startup: once, per_tuple } = cost_qual_eval(
            p.s,
            Some(&mut p.st.view(root)),
            function.args.iter().chain(&function.aggfilter),
        )?;
        startup += once;
        each += per_tuple;
    }
    let first_after = startup_tuples(p, root, &winclause, p.st[subpath].rows)?;
    let kind = PathKind::WindowAgg { subpath, winclause, qual, run_condition, topwindow };
    let mut path = over(p, rel, subpath, target, kind);
    path.param_info = None;
    let rows = path.rows;
    path.startup_cost += startup;
    path.total_cost += each * rows;
    path.total_cost += cpu_operator_cost(p.s) * keys as f64 * rows;
    path.total_cost += cpu_tuple_cost(p.s) * rows;
    if first_after > 1.0 {
        path.startup_cost += (path.total_cost - path.startup_cost) / rows * (first_after - 1.0);
    }
    path.startup_cost += cost.startup;
    path.total_cost += cost.startup + cost.per_tuple * rows;
    Ok(path)
}

/// `get_windowclause_startup_tuples`: the rows that have to be read before the first one comes out.
fn startup_tuples(
    p: &mut Planner<'_>,
    root: RootId,
    wc: &WindowClause,
    input: f64,
) -> SqlResult<f64> {
    let has = |option: i32| wc.frame_options & option != 0;
    let tlist = p.st[root].parse.target_list.clone();
    let mut partition = input;
    if !wc.partition_clause.is_empty() {
        let exprs = exprs_of(&wc.partition_clause, &tlist)?;
        partition = input / estimate_num_groups(p, root, &exprs, input)?;
    }
    let mut peers = 1.0;
    if !wc.order_clause.is_empty() {
        let exprs = exprs_of(&wc.order_clause, &tlist)?;
        peers = partition / estimate_num_groups(p, root, &exprs, partition)?;
    }
    let rows = if has(FRAMEOPTION_END_UNBOUNDED_FOLLOWING) {
        partition
    } else if has(FRAMEOPTION_END_CURRENT_ROW) {
        match (has(FRAMEOPTION_ROWS), wc.order_clause.is_empty()) {
            (true, _) => 1.0,
            (false, true) => partition,
            (false, false) => peers,
        }
    } else if has(FRAMEOPTION_END_OFFSET_PRECEDING) {
        1.0
    } else if has(FRAMEOPTION_END_OFFSET_FOLLOWING) {
        let offset = match &wc.end_offset {
            Some(Node::Const(c)) => match (&c.constvalue, c.consttype) {
                (None, _) => Some(1.0),
                (Some(value), INT2OID) => Some(f64::from(value.as_i16()?)),
                (Some(value), INT4OID) => Some(f64::from(value.as_i32()?)),
                (Some(value), INT8OID) => Some(value.as_i64()? as f64),
                _ => None,
            },
            _ => None,
        };
        let offset = offset.unwrap_or(partition / peers * DEFAULT_INEQ_SEL);
        if has(FRAMEOPTION_ROWS) { offset + 1.0 } else { peers * (offset + 1.0) }
    } else {
        return Err(SqlError::internal("a window without an end"));
    };
    // To know that a partition or some peers ended, the row after them has to be read.
    let ends = !wc.partition_clause.is_empty() || !wc.order_clause.is_empty();
    let rows = if ends { rows + 1.0 } else { rows };
    Ok(clamp_row_est(rows.min(partition)))
}
