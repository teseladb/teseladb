//! Translated from `subquery_is_pushdown_safe` and `qual_is_pushdown_safe` of optimizer/path/allpaths.c of the reference (see
//! NOTICE): the conditions on what a subquery gives that can be looked at inside it.

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Bitmapset, Node, OpExpr, Query, RangeTblEntry, SetOperation, SetOperationStmt, TargetEntry,
    WindowFunc, WindowFuncRunCondition,
};

use super::keys::group_clause;
use crate::info::target::entry;
use crate::info::{Planner, RelId, RinfoId};
use crate::plan::group_conflicts::subquery_conflict;
use crate::util::catalog::{func_support, op_strict};
use crate::util::clauses::{
    contain_leaked_vars, contain_subplans, contain_volatile_functions, is_pseudo_constant,
};
use crate::util::expr::{expr_type, returns_set};
use crate::util::flatten::flatten_group_exprs;
use crate::util::make::and_clause;
use crate::util::manip::replace_rte_variables;
use crate::util::opfamily::{EQUAL, GREATER, GREATER_EQUAL, LESS, LESS_EQUAL};
use crate::util::predtest::meanings;
use crate::util::replace::{Target, from_target_list};
use crate::util::support::{Monotonic, monotonic};
use crate::util::typcache::opfamily_member;
use crate::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, Pull, PullFlags, pull_var_clause};

/// `pushdown_safety_info`: what keeps a condition out.
#[derive(Default)]
struct Safety {
    /// For each column by its number, whether a condition on it stays out.
    columns: Vec<bool>,
    /// And whether it stays because the windows are over more rows than those it would leave.
    windows: Vec<bool>,
    volatile: bool,
    leaky: bool,
}

/// The part of `set_subquery_pathlist` that moves the conditions. Gives the columns that only the conditions that stop a window
/// read, as `pull_varattnos` does.
pub(super) fn push_quals(
    p: &mut Planner<'_>,
    rel: RelId,
    rte: &RangeTblEntry,
    query: &mut Query,
) -> SqlResult<Bitmapset> {
    let mut used = Bitmapset::new();
    let quals = p.st[rel].baserestrictinfo.clone();
    let places = query.target_list.len() + 1;
    let mut safety = Safety {
        columns: vec![false; places],
        windows: vec![false; places],
        leaky: rte.security_barrier,
        ..Safety::default()
    };
    if quals.is_empty() || !is_safe(p, query, None, &mut safety)? {
        return Ok(used);
    }
    let varno = p.st[rel].relid;
    let mut kept = Vec::new();
    for qual in quals {
        if p.st[qual].pseudoconstant {
            kept.push(qual);
            continue;
        }
        let clause = p.st[qual].clause.clone();
        match place_of(p, query, varno, qual, &safety)? {
            Place::Inside => push(query, rte, varno, &clause)?,
            Place::Window => {
                let stays = !query.has_window_funcs || stop_window(p, query, &clause, &mut used)?;
                kept.extend(stays.then_some(qual));
            }
            Place::Outside => kept.push(qual),
        }
    }
    p.st[rel].baserestrictinfo = kept;
    Ok(used)
}

/// `subquery_is_pushdown_safe`. `top` is the operation a part of a `UNION` is of.
fn is_safe(
    p: &mut Planner<'_>,
    query: &Query,
    top: Option<&SetOperationStmt>,
    safety: &mut Safety,
) -> SqlResult<bool> {
    if query.limit_offset.is_some() || query.limit_count.is_some() {
        return Ok(false);
    }
    if !query.group_clause.is_empty() && !query.grouping_sets.is_empty() {
        return Ok(false);
    }
    safety.volatile |=
        !query.distinct_clause.is_empty() || query.has_window_funcs || query.has_target_sr_fs;
    if query.set_operations.is_none() {
        check_outputs(p, query, safety)?;
    }
    match top {
        None => query.set_operations.as_ref().map_or(Ok(true), |node| {
            let Node::SetOperationStmt(top) = node else { return Err(unknown(node)) };
            are_parts_safe(p, node, query, top, safety)
        }),
        Some(_) if query.set_operations.is_some() => Ok(false),
        Some(top) => {
            // `compare_tlist_datatypes`.
            let columns = query.target_list.iter().filter_map(entry).filter(|c| !c.resjunk);
            for (column, of) in columns.zip(&top.col_types) {
                let expr = column.expr.as_ref().unwrap_or(&Node::Null);
                let same = matches!(of, Node::OidItem(of) if *of == expr_type(p.s, expr)?);
                mark(&mut safety.columns, column, !same);
            }
            Ok(true)
        }
    }
}

fn unknown(node: &Node) -> SqlError {
    SqlError::internal(format!("unrecognized node type: {}", node.tag()))
}

fn mark(columns: &mut [bool], column: &TargetEntry, is_unsafe: bool) {
    let place = usize::try_from(column.resno).ok();
    if let Some(known) = place.and_then(|place| columns.get_mut(place)) {
        *known |= is_unsafe;
    }
}

/// `recurse_pushdown_safe`.
fn are_parts_safe(
    p: &mut Planner<'_>,
    node: &Node,
    query: &Query,
    top: &SetOperationStmt,
    safety: &mut Safety,
) -> SqlResult<bool> {
    match node {
        Node::RangeTblRef(part) => {
            let part = part_of(query, part.rtindex)?;
            is_safe(p, part, Some(top), safety)
        }
        Node::SetOperationStmt(op) => {
            if op.op == SetOperation::SetopExcept {
                return Ok(false);
            }
            for side in op.larg.iter().chain(&op.rarg) {
                if !are_parts_safe(p, side, query, top, safety)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        other => Err(unknown(other)),
    }
}

fn part_of(query: &Query, rtindex: i32) -> SqlResult<&Query> {
    let place = usize::try_from(rtindex - 1).ok();
    match place.and_then(|place| query.rtable.get(place)) {
        Some(Node::RangeTblEntry(rte)) => rte.subquery.as_deref(),
        _ => None,
    }
    .ok_or_else(|| SqlError::internal("a part of a UNION that is not a subquery"))
}

/// `targetIsInSortList`, without looking at how it is sorted.
fn is_in(column: &TargetEntry, clauses: &[Node]) -> SqlResult<bool> {
    for clause in clauses {
        if column.ressortgroupref != 0
            && group_clause(clause)?.tle_sort_group_ref == column.ressortgroupref
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `check_output_expressions`.
fn check_outputs(p: &mut Planner<'_>, query: &Query, safety: &mut Safety) -> SqlResult<()> {
    let mut targets = query.target_list.clone();
    if query.has_group_rte {
        for node in &mut targets {
            flatten_group_exprs(p.s, None, query, node)?;
        }
    }
    for column in targets.iter().filter_map(entry).filter(|column| !column.resjunk) {
        let expr = column.expr.as_ref().unwrap_or(&Node::Null);
        let is_unsafe = (query.has_target_sr_fs && returns_set(expr)?)
            || contain_volatile_functions(p.s, expr)?
            || (query.has_distinct_on && !is_in(column, &query.distinct_clause)?);
        mark(&mut safety.columns, column, is_unsafe);
        if is_unsafe || !query.has_window_funcs {
            continue;
        }
        for window in &query.window_clause {
            let Node::WindowClause(window) = window else { continue };
            mark(&mut safety.windows, column, !is_in(column, &window.partition_clause)?);
        }
    }
    Ok(())
}

/// `setop_has_grouping`.
fn has_grouping(node: &Node) -> bool {
    let Node::SetOperationStmt(op) = node else { return false };
    !op.group_clauses.is_empty() || op.larg.iter().chain(&op.rarg).any(has_grouping)
}

/// `pushdown_safe_type`: where a condition can go.
enum Place {
    /// Into the subquery.
    Inside,
    /// It can stop a window of the subquery.
    Window,
    /// It has to stay.
    Outside,
}

/// `qual_is_pushdown_safe`.
fn place_of(
    p: &mut Planner<'_>,
    query: &Query,
    varno: i32,
    qual: RinfoId,
    safety: &Safety,
) -> SqlResult<Place> {
    let clause = p.st[qual].clause.clone();
    if contain_subplans(&clause)?
        || (safety.volatile && contain_volatile_functions(p.s, &clause)?)
        || (safety.leaky && contain_leaked_vars(p.s, &clause)?)
    {
        return Ok(Place::Outside);
    }
    let flags = PullFlags { placeholders: Pull::Include, ..PullFlags::default() };
    let mut stops = false;
    for node in pull_var_clause(&clause, flags)? {
        let Node::Var(v) = node else { return Ok(Place::Outside) };
        let place = usize::try_from(v.varattno).unwrap_or(0);
        let is_marked = |columns: &[bool]| columns.get(place).copied().unwrap_or(true);
        if v.varno != varno || place == 0 || is_marked(&safety.columns) {
            return Ok(Place::Outside);
        }
        stops |= is_marked(&safety.windows);
    }
    if stops {
        return Ok(Place::Window);
    }
    let groups = query.has_window_funcs
        || !query.distinct_clause.is_empty()
        || query.set_operations.as_ref().is_some_and(has_grouping);
    let conflict = groups && subquery_conflict(p.s, query, &clause)?;
    Ok(if conflict { Place::Outside } else { Place::Inside })
}

/// `check_and_push_window_quals`: gives a window the condition on what its function gives, if after the first row that does not
/// meet it no other can. Says whether the condition has to stay.
fn stop_window(
    p: &mut Planner<'_>,
    query: &mut Query,
    clause: &Node,
    used: &mut Bitmapset,
) -> SqlResult<bool> {
    let Node::OpExpr(op) = clause else { return Ok(true) };
    let [left, right] = &op.args[..] else { return Ok(true) };
    if !op_strict(p.s, op.opno)? {
        return Ok(true);
    }
    for (side, other, is_left) in [(left, right, true), (right, left, false)] {
        let Node::Var(v) = side else { continue };
        let found = run_condition(p, query, v.varattno, (op, other, is_left))?;
        let Some((condition, stays)) = found else { continue };
        let place = usize::try_from(v.varattno - 1).ok();
        let column = place.and_then(|place| query.target_list.get_mut(place));
        if let Some(Node::TargetEntry(column)) = column
            && let Some(function) = column.expr.as_mut().and_then(window_function)
        {
            function.run_condition.push(condition.into());
        }
        used.insert(
            usize::try_from(i32::from(v.varattno) - FIRST_LOW_INVALID_ATTRIBUTE).unwrap_or(0),
        );
        return Ok(stays);
    }
    Ok(true)
}

/// The function of a window that a column is, under the changes of type that change nothing.
fn window_function(mut node: &mut Node) -> Option<&mut WindowFunc> {
    loop {
        match node {
            Node::RelabelType(relabel) => node = relabel.arg.as_mut()?,
            Node::WindowFunc(function) => return Some(function),
            _ => return None,
        }
    }
}

/// `find_window_run_conditions`: the condition that stops the window, and whether the one that was given has to stay.
fn run_condition(
    p: &mut Planner<'_>,
    query: &Query,
    attno: i16,
    (op, other, wfunc_left): (&OpExpr, &Node, bool),
) -> SqlResult<Option<(WindowFuncRunCondition, bool)>> {
    let place = usize::try_from(attno - 1).ok();
    let column = place.and_then(|place| query.target_list.get(place)).and_then(entry);
    let mut expr = column.and_then(|column| column.expr.clone());
    let Some(function) = expr.as_mut().and_then(window_function) else { return Ok(None) };
    if contain_subplans(&Node::from(function.clone()))? || !is_pseudo_constant(p.s, other)? {
        return Ok(None);
    }
    let window = usize::try_from(function.winref).ok().and_then(|n| n.checked_sub(1));
    let window = window.and_then(|place| query.window_clause.get(place));
    let Some(Node::WindowClause(window)) = window else { return Ok(None) };
    let goes = monotonic(func_support(p.s, function.winfnoid)?, function, window);
    if goes == Monotonic::default() {
        return Ok(None);
    }
    let condition = |opno: Oid| WindowFuncRunCondition {
        opno,
        inputcollid: op.inputcollid,
        wfunc_left,
        arg: Some(other.clone()),
    };
    for meaning in meanings(p.s, op.opno)? {
        let serves = match meaning.strategy {
            LESS | LESS_EQUAL if wfunc_left => goes.increasing,
            LESS | LESS_EQUAL => goes.decreasing,
            GREATER | GREATER_EQUAL if wfunc_left => goes.decreasing,
            GREATER | GREATER_EQUAL => goes.increasing,
            EQUAL if goes.increasing && goes.decreasing => true,
            EQUAL => {
                // It does not stop at the first row that is not equal, only at one that has gone past.
                let past = if goes.increasing == wfunc_left { LESS_EQUAL } else { GREATER_EQUAL };
                let (left, right) = (meaning.left, meaning.right);
                let opno = opfamily_member(p.s, meaning.family, left, right, past)?;
                return Ok(Some((condition(opno), true)));
            }
            _ => continue,
        };
        return Ok(serves.then(|| (condition(op.opno), false)));
    }
    Ok(None)
}

/// `subquery_push_qual` and `recurse_push_qual`.
fn push(query: &mut Query, rte: &RangeTblEntry, varno: i32, qual: &Node) -> SqlResult<()> {
    if let Some(operation) = query.set_operations.clone() {
        let mut parts = vec![operation];
        while let Some(node) = parts.pop() {
            match node {
                Node::RangeTblRef(part) => {
                    let place = usize::try_from(part.rtindex - 1).ok();
                    let part = match place.and_then(|place| query.rtable.get_mut(place)) {
                        Some(Node::RangeTblEntry(rte)) => rte.subquery.as_deref_mut(),
                        _ => None,
                    };
                    let missing = || SqlError::internal("a part of a UNION that is not there");
                    push(part.ok_or_else(missing)?, rte, varno, qual)?;
                }
                Node::SetOperationStmt(op) => parts.extend(op.rarg.into_iter().chain(op.larg)),
                other => return Err(unknown(&other)),
            }
        }
        return Ok(());
    }
    let target = Target {
        lateral: rte.lateral,
        targetlist: query.target_list.clone(),
        result_relation: query.result_relation,
        ..Target::default()
    };
    let mut qual = qual.clone();
    let mut replace = |v: &teseladb_rel_nodes::Var| from_target_list(v, &target);
    let links = Some(&mut query.has_sub_links);
    replace_rte_variables(&mut qual, varno, 0, &mut replace, links)?;
    let groups = query.has_aggs
        || !query.group_clause.is_empty()
        || !query.grouping_sets.is_empty()
        || query.having_qual.is_some();
    let place = if groups {
        &mut query.having_qual
    } else {
        &mut query.jointree.get_or_insert_default().quals
    };
    *place = Some(match place.take() {
        Some(known) => and_clause(vec![known, qual]),
        None => qual,
    });
    Ok(())
}

/// `subquery_column_grouping_eqop`: the equality that tells which rows are the same, of a column of a subquery.
pub fn column_equality(query: &Query, attno: i16) -> SqlResult<Oid> {
    let place = usize::try_from(attno - 1).ok();
    let column = place.and_then(|place| query.target_list.get(place)).and_then(entry);
    let Some(column) = column else { return Ok(Oid::INVALID) };
    let equality = |clauses: &[Node]| -> SqlResult<Option<Oid>> {
        for clause in clauses {
            let clause = group_clause(clause)?;
            if clause.tle_sort_group_ref == column.ressortgroupref {
                return Ok(Some(clause.eqop));
            }
        }
        Ok(None)
    };
    if let Some(found) = equality(&query.distinct_clause)? {
        return Ok(found);
    }
    let mut found = None;
    for window in &query.window_clause {
        let Node::WindowClause(window) = window else { continue };
        found = equality(&window.partition_clause)?;
        if found.is_none() {
            break;
        }
    }
    if let Some(found) = found.filter(|_| query.has_window_funcs) {
        return Ok(found);
    }
    query.set_operations.as_ref().map_or(Ok(Oid::INVALID), |node| setop_equality(node, attno))
}

/// `setop_column_grouping_eqop`.
fn setop_equality(node: &Node, attno: i16) -> SqlResult<Oid> {
    let Node::SetOperationStmt(op) = node else { return Ok(Oid::INVALID) };
    let place = usize::try_from(attno - 1).ok();
    if let Some(clause) = place.and_then(|place| op.group_clauses.get(place)) {
        return Ok(group_clause(clause)?.eqop);
    }
    for side in op.larg.iter().chain(&op.rarg) {
        let found = setop_equality(side, attno)?;
        if found.is_valid() {
            return Ok(found);
        }
    }
    Ok(Oid::INVALID)
}
