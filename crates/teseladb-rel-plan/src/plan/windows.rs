//! Translated from the parts of optimizer/plan/planner.c and `find_window_functions` of optimizer/util/clauses.c of the
//! reference (see NOTICE) about windows.

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::{HashMap, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, OpExpr, WindowClause, WindowFunc};

use super::grouping::is_sortable;
use crate::distributed::partial;
use crate::foreign::{self, UpperExtra};
use crate::info::clause::PathKey;
use crate::info::rel::UpperRel;
use crate::info::target::PathTarget;
use crate::info::{PathId, Planner, RelId, Relids, RootId};
use crate::path::keys::{
    group_clause, is_redundant, pathkeys_count_contained_in, pathkeys_for_grouping,
    pathkeys_for_sortclauses,
};
use crate::path::make;
use crate::path::ordered::ordered;
use crate::path::window::{Work, windowagg};
use crate::util::helper;
use crate::util::relnode::fetch_upper_rel;
use crate::util::var::{Pull, PullFlags, pull_var_clauses};
use crate::util::walk::{Mutate, Walk, mutate_children, mutate_list, walk_children, walk_list};
use crate::util::width::{clamp_width_est, set_target_cost_width, type_average_width};

/// `WindowFuncLists`: the functions of each window, by its number.
#[derive(Clone, Debug, Default)]
pub struct Functions(Vec<Vec<WindowFunc>>);

impl Functions {
    /// Those of a window.
    pub fn of(&self, winref: u32) -> &[WindowFunc] {
        self.0.get(winref as usize).map_or(&[], Vec::as_slice)
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(Vec::is_empty)
    }
}

impl Walk for Functions {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        let Node::WindowFunc(function) = node else { return walk_children(node, self) };
        let Some(known) = self.0.get_mut(function.winref as usize) else {
            return Err(SqlError::internal(format!(
                "WindowFunc contains out-of-range winref {}",
                function.winref
            )));
        };
        known.push((**function).clone());
        Ok(false)
    }
}

fn clause_of(node: &Node) -> SqlResult<&WindowClause> {
    match node {
        Node::WindowClause(wc) => Ok(wc),
        other => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
    }
}

/// The windows of the query with some function, in the order they are worked out, and the functions of each one.
pub fn find_windows(p: &mut Planner<'_>, root: RootId) -> SqlResult<Functions> {
    let count = p.st[root].parse.window_clause.len();
    let mut functions = Functions(vec![Vec::new(); count + 1]);
    walk_list(&p.st[root].processed_tlist, &mut functions)?;
    if functions.is_empty() {
        p.st[root].parse.has_window_funcs = false;
        return Ok(functions);
    }
    optimize(p, root, &mut functions)?;
    let mut active = select_active(&p.st[root].parse.window_clause, &functions)?;
    name_active(&mut active);
    p.st[root].active_windows = active;
    Ok(functions)
}

/// The number of the window a function goes to.
struct Move(HashMap<u32, u32>);

impl Mutate for Move {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        if let Node::WindowFunc(function) = node
            && let Some(to) = self.0.get(&function.winref)
        {
            function.winref = *to;
        }
        mutate_children(node, self)
    }
}

/// `optimize_window_clauses`: a frame that gives the same and is cheaper, when all the functions of the window have one. If
/// that makes it the same as another window, its functions go to it.
fn optimize(p: &mut Planner<'_>, root: RootId, functions: &mut Functions) -> SqlResult<()> {
    let count = p.st[root].parse.window_clause.len();
    let mut moved = Vec::new();
    for i in 0..count {
        let wc = clause_of(&p.st[root].parse.window_clause[i])?.clone();
        let Some(frame) = common_frame(p, functions.of(wc.winref), &wc)? else { continue };
        if frame == wc.frame_options {
            continue;
        }
        if let Node::WindowClause(known) = &mut p.st[root].parse.window_clause[i] {
            known.frame_options = frame;
        }
        for (j, other) in p.st[root].parse.window_clause.iter().enumerate() {
            let other = clause_of(other)?;
            let same = i != j
                && other.partition_clause == wc.partition_clause
                && other.order_clause == wc.order_clause
                && other.frame_options == frame
                && other.start_offset == wc.start_offset
                && other.end_offset == wc.end_offset;
            if same {
                let mut gone = std::mem::take(&mut functions.0[wc.winref as usize]);
                gone.iter_mut().for_each(|f| f.winref = other.winref);
                functions.0[other.winref as usize].extend(gone);
                moved.push(Move([(wc.winref, other.winref)].into_iter().collect()));
                break;
            }
        }
    }
    for mut one in moved {
        mutate_list(&mut p.st[root].processed_tlist, &mut one)?;
    }
    Ok(())
}

/// The frame that is best for all the functions, if there is one.
fn common_frame(
    p: &mut Planner<'_>,
    functions: &[WindowFunc],
    wc: &WindowClause,
) -> SqlResult<Option<i32>> {
    let mut common = None;
    for function in functions {
        let Some(frame) = helper::frame(p, function, wc)? else { return Ok(None) };
        if *common.get_or_insert(frame) != frame {
            return Ok(None);
        }
    }
    Ok(common)
}

/// `select_active_windows`: the windows with functions. Those that need the same order go together, the longest first.
fn select_active(clauses: &[Node], functions: &Functions) -> SqlResult<Vec<WindowClause>> {
    let mut active = Vec::new();
    for wc in clauses {
        let wc = clause_of(wc)?;
        if functions.of(wc.winref).is_empty() {
            continue;
        }
        let mut order = wc.partition_clause.clone();
        for clause in &wc.order_clause {
            if !order.contains(clause) {
                order.push(clause.clone());
            }
        }
        let mut keys = Vec::new();
        for clause in &order {
            let clause = group_clause(clause)?;
            keys.push((clause.tle_sort_group_ref, clause.sortop, clause.nulls_first));
        }
        active.push((keys, wc.clone()));
    }
    // `common_prefix_cmp`.
    active.sort_by(|(a, _), (b, _)| {
        let first = b.iter().zip(a).map(|(b, a)| b.cmp(a)).find(|order| order.is_ne());
        first.unwrap_or(Ordering::Equal).then(b.len().cmp(&a.len()))
    });
    Ok(active.into_iter().map(|(_, wc)| wc).collect())
}

/// `name_active_windows`: a window without a name gets one that no other has.
fn name_active(active: &mut [WindowClause]) {
    let mut next = 1;
    for i in 0..active.len() {
        if active[i].name.is_some() {
            continue;
        }
        let name = loop {
            let name = format!("w{next}");
            next += 1;
            if !active.iter().any(|wc| wc.name.as_ref() == Some(&name)) {
                break name;
            }
        };
        active[i].name = Some(name);
    }
}

/// `make_window_input_target`: what the windows are worked out over: the columns that part and order them, and those that the
/// other expressions use.
pub fn window_input_target(
    p: &mut Planner<'_>,
    root: RootId,
    last: &PathTarget,
) -> SqlResult<Rc<PathTarget>> {
    let r = &p.st[root];
    let mut wanted = Relids::new();
    let windows = r.active_windows.iter();
    let windows = windows.flat_map(|wc| wc.partition_clause.iter().chain(&wc.order_clause));
    for clause in windows.chain(&r.processed_group_clause) {
        wanted.insert(group_clause(clause)?.tle_sort_group_ref as usize);
    }
    let mut input = PathTarget::default();
    let mut others = Vec::new();
    for (i, expr) in last.exprs.iter().enumerate() {
        let sortref = last.sortgroupref(i);
        if sortref != 0 && wanted.contains(sortref as usize) {
            input.add(expr.clone(), sortref);
        } else {
            others.push(expr.clone());
        }
    }
    let flags = PullFlags {
        aggregates: Pull::Include,
        windows: Pull::Recurse,
        placeholders: Pull::Include,
    };
    input.add_new_all(pull_var_clauses(&others, flags)?);
    set_target_cost_width(p, root, input)
}

/// `make_pathkeys_for_window`: the order the rows of a window come in. The columns to part by that say nothing new are taken
/// out of the window.
pub fn window_pathkeys(
    p: &mut Planner<'_>,
    root: RootId,
    wc: &mut WindowClause,
) -> SqlResult<Vec<PathKey>> {
    let refuse = |what: &str, columns: &str| {
        let message = format!("could not implement window {what}");
        let detail = format!("Window {columns} columns must be of sortable datatypes.");
        Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message).detail(detail))
    };
    if !is_sortable(&wc.partition_clause)? {
        return refuse("PARTITION BY", "partitioning");
    }
    if !is_sortable(&wc.order_clause)? {
        return refuse("ORDER BY", "ordering");
    }
    let tlist = p.st[root].processed_tlist.clone();
    let (keys, kept) = pathkeys_for_grouping(p, root, &wc.partition_clause, &tlist, false)?;
    let mut keys = keys.unwrap_or_default();
    wc.partition_clause = kept;
    let order = pathkeys_for_sortclauses(p, root, &wc.order_clause, &tlist)?;
    if keys.is_empty() {
        return Ok(order);
    }
    // `append_pathkeys`.
    for key in order {
        if !is_redundant(p.st, &key, &keys) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// `create_window_paths`: the windows over each path that has at least the start of the order of the first one.
pub fn window_paths(
    p: &mut Planner<'_>,
    root: RootId,
    input: RelId,
    (from, to, is_safe): (&Rc<PathTarget>, &Rc<PathTarget>, bool),
    functions: &Functions,
) -> SqlResult<RelId> {
    let rel = fetch_upper_rel(p.st, root, UpperRel::Window, &Relids::new());
    p.st[rel].pgs_mask = p.st[input].pgs_mask;
    let active = p.st[root].active_windows.iter();
    let offsets = active.flat_map(|wc| wc.start_offset.iter().chain(&wc.end_offset)).cloned();
    let offsets: Vec<Node> = offsets.collect();
    p.st[rel].consider_parallel =
        p.st[input].consider_parallel && is_safe && partial::is_safe(p, root, &offsets)?;
    let cheapest = p.st[input].cheapest_total_path;
    let wanted = p.st[root].window_pathkeys.clone();
    for path in p.st[input].pathlist.clone() {
        let presorted = pathkeys_count_contained_in(&wanted, &p.st[path].pathkeys);
        if Some(path) == cheapest || presorted == wanted.len() || presorted > 0 {
            one_path(p, root, rel, path, (from, to), functions)?;
        }
    }
    foreign::upper_paths(p, root, UpperRel::Window, (input, rel), &UpperExtra::None)?;
    make::set_cheapest(p.st, rel)?;
    Ok(rel)
}

/// `create_one_window_path`: a window over another, with a sort before the ones that need it.
fn one_path(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    mut path: PathId,
    (from, to): (&Rc<PathTarget>, &Rc<PathTarget>),
    functions: &Functions,
) -> SqlResult<()> {
    let mut target = from.clone();
    let mut top_qual = Vec::new();
    let mut active = p.st[root].active_windows.clone();
    let last = active.len().saturating_sub(1);
    for (i, wc) in active.iter_mut().enumerate() {
        let keys = window_pathkeys(p, root, wc)?;
        path = ordered(p, root, rel, (path, Some(path)), &keys, -1.0)?.unwrap_or(path);
        let own = functions.of(wc.winref);
        let topwindow = i == last;
        target = if topwindow { to.clone() } else { with_functions(p, &target, own)? };
        let mut run_condition = Vec::new();
        for function in own {
            for condition in &function.run_condition {
                run_condition.push(run_clause(function, condition)?);
            }
        }
        // A window below cannot drop the rows that the ones above still read, so the last one does.
        let mut qual = Vec::new();
        if topwindow {
            qual = std::mem::take(&mut top_qual);
        } else {
            top_qual.extend(run_condition.iter().cloned());
        }
        let work = Work { functions: own, run_condition, qual, topwindow };
        let made = windowagg(p, root, rel, path, target.clone(), wc, work)?;
        if topwindow {
            make::offer_in(p.st, rel, made);
            return Ok(());
        }
        path = p.st.add_path_node(made);
    }
    Ok(())
}

/// What comes out of a window that is not the last: what went in and its functions.
fn with_functions(
    p: &mut Planner<'_>,
    target: &Rc<PathTarget>,
    functions: &[WindowFunc],
) -> SqlResult<Rc<PathTarget>> {
    let mut wider = (**target).clone();
    let mut width = i64::from(target.width);
    for function in functions {
        wider.add(function.clone().into(), 0);
        width += i64::from(type_average_width(p.s, function.wintype, -1)?);
    }
    wider.width = clamp_width_est(width);
    Ok(Rc::new(wider))
}

/// A condition that stops a window, as an expression.
fn run_clause(function: &WindowFunc, condition: &Node) -> SqlResult<Node> {
    let Node::WindowFuncRunCondition(condition) = condition else {
        return Err(SqlError::internal(format!("unrecognized node type: {}", condition.tag())));
    };
    let own = Node::from(function.clone());
    let other = condition.arg.clone().unwrap_or_default();
    let args = if condition.wfunc_left { vec![own, other] } else { vec![other, own] };
    Ok(OpExpr {
        opno: condition.opno,
        opresulttype: BOOLOID,
        inputcollid: condition.inputcollid,
        args,
        location: -1,
        ..OpExpr::default()
    }
    .into())
}
