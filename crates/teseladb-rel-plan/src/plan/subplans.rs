//! Translated from optimizer/plan/subselect.c of the reference (see NOTICE): the subqueries of the expressions, each with its own
//! plan. One that uses nothing of the query around is worked out once, and its value is a parameter.

use teseladb_rel_catalog::lsyscache::{get_promoted_array_type, op_hashjoinable};
use teseladb_rel_core::ids::pg_operator::{
    ARRAY_EQ_OP, MULTIRANGE_EQ_OP, OPRCANHASH, RANGE_EQ_OP, RECORD_EQ_OP,
};
use teseladb_rel_core::ids::pg_type::{BOOLOID, RECORDOID, VOIDOID};
use teseladb_rel_core::ids::{CacheId, pg_operator};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    AlternativeSubPlan, Bitmapset, BoolExpr, BoolExprType, Node, OpExpr, Plan, SubLink,
    SubLinkType, SubPlan,
};

use super::create::{base, create_plan, materialize_finished};
use super::exists_any::exists_to_any;
use super::params::new_exec_param;
use super::planner::{
    Level, cheapest_fractional, choose_plan_name, special_param, subquery_planner,
};
use crate::info::rel::UpperRel;
use crate::info::target::entry;
use crate::info::{PathId, Planner, PlannerParamItem, RelId, Relids, RootId};
use crate::path::group::{hash_memory_limit, tuple_table_size};
use crate::prep::sublinks::{convert_testexpr, query_of, simplify_exists};
use crate::selfuncs::clamp_row_est;
use crate::util::catalog::{format_type, func_strict};
use crate::util::clauses::contain_exec_param;
use crate::util::cost::{cost_qual_eval, cpu_operator_cost};
use crate::util::expr::{expr_collation, expr_type, expr_typmod};
use crate::util::make::constant;
use crate::util::relnode::fetch_upper_rel;
use crate::util::var::contain_var_clause;
use crate::util::walk::{Mutate, mutate, mutate_children};

/// `SS_process_sublinks`: gives each subquery of an expression its plan. `is_qual` says that it is a condition, where a null is
/// the same as false.
pub fn process_sublinks(
    p: &mut Planner<'_>,
    root: RootId,
    node: &mut Node,
    is_qual: bool,
) -> SqlResult<()> {
    mutate(node, &mut Sublinks { p, root, is_top: is_qual, skip_placeholders: false })
}

struct Sublinks<'a, 'p> {
    p: &'a mut Planner<'p>,
    root: RootId,
    is_top: bool,
    skip_placeholders: bool,
}

impl Mutate for Sublinks<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let is_outer = match node {
            Node::PlaceHolderVar(e) => e.phlevelsup > 0 || self.skip_placeholders,
            Node::Aggref(e) => e.agglevelsup > 0,
            Node::GroupingFunc(e) => e.agglevelsup > 0,
            Node::ReturningExpr(e) => e.retlevelsup > 0,
            _ => false,
        };
        if is_outer {
            // The query it is of gives it as a parameter, with its subqueries.
            return Ok(());
        }
        let is_top = self.is_top;
        if let Node::BoolExpr(e) = node
            && e.boolop != BoolExprType::NotExpr
        {
            let boolop = e.boolop;
            let mut args = Vec::with_capacity(e.args.len());
            for mut arg in std::mem::take(&mut e.args) {
                self.is_top = is_top;
                mutate(&mut arg, self)?;
                match arg {
                    Node::BoolExpr(inner) if inner.boolop == boolop => args.extend(inner.args),
                    arg => args.push(arg),
                }
            }
            self.is_top = is_top;
            *node = BoolExpr { boolop, args, location: -1 }.into();
            return Ok(());
        }
        self.is_top = false;
        if let Node::SubLink(link) = node {
            if let Some(test) = &mut link.testexpr {
                mutate(test, self)?;
            }
            let link = std::mem::take(link);
            *node = make_subplan(self.p, self.root, *link, is_top)?;
        } else {
            mutate_children(node, self)?;
        }
        self.is_top = is_top;
        Ok(())
    }
}

fn kind_name(kind: SubLinkType) -> &'static str {
    match kind {
        SubLinkType::ExistsSublink => "exists",
        SubLinkType::AllSublink => "all",
        SubLinkType::AnySublink => "any",
        SubLinkType::RowcompareSublink => "rowcompare",
        SubLinkType::ExprSublink => "expr",
        SubLinkType::MultiexprSublink => "multiexpr",
        SubLinkType::ArraySublink => "array",
        SubLinkType::CteSublink => "cte",
    }
}

/// `make_subplan`.
fn make_subplan(p: &mut Planner<'_>, root: RootId, link: SubLink, is_top: bool) -> SqlResult<Node> {
    let kind = link.sub_link_type;
    let mut query = query_of(&link)?.clone();
    let is_exists = kind == SubLinkType::ExistsSublink;
    let is_simple = is_exists && simplify_exists(p, root, &mut query)?;
    let original = is_simple.then(|| query.clone());
    // `EXISTS` wants a row, and `ALL` and `ANY` stop half way on average.
    let fraction = match kind {
        SubLinkType::ExistsSublink => 1.0,
        SubLinkType::AllSublink | SubLinkType::AnySublink => 0.5,
        _ => 0.0,
    };
    let name = choose_plan_name(&mut p.st.glob, kind_name(kind), true);
    let level = Level { name: Some(name), parent: Some(root), fraction, ..Level::default() };
    let subroot = subquery_planner(p, query, level)?;
    let params = std::mem::take(&mut p.st[root].plan_params);
    let last = fetch_upper_rel(p.st, subroot, UpperRel::Final, &Relids::new());
    let path = cheapest_fractional(p.st, last, fraction)?;
    let plan = create_plan(p, subroot, path)?;
    let made = Made { plan, path, subroot, params };
    let test = Test { expr: link.testexpr, params: None };
    let result = build_subplan(p, root, made, (kind, link.sub_link_id), test, is_top)?;
    let (Some(query), Node::SubPlan(_)) = (original, &result) else { return Ok(result) };
    // With many rows it can be better to work out all of them once, and to look for each one in a table.
    let Some((query, test, ids)) = exists_to_any(p, root, query)? else { return Ok(result) };
    let name = choose_plan_name(&mut p.st.glob, "exists_to_any", true);
    let level = Level { name: Some(name), parent: Some(root), ..Level::default() };
    let subroot = subquery_planner(p, query, level)?;
    let params = std::mem::take(&mut p.st[root].plan_params);
    let last = fetch_upper_rel(p.st, subroot, UpperRel::Final, &Relids::new());
    let path = cheapest_total(p, last)?;
    let (rows, width) = (p.st[path].rows, p.st[path].target.width);
    if hash_table_space(rows, width, true) >= hash_memory_limit(p.s) {
        return Ok(result);
    }
    let plan = create_plan(p, subroot, path)?;
    let made = Made { plan, path, subroot, params };
    let test = Test { expr: Some(test), params: Some(ids) };
    let hashed = build_subplan(p, root, made, (SubLinkType::AnySublink, 0), test, true)?;
    p.st[root].has_alternative_subplans = true;
    Ok(AlternativeSubPlan { subplans: vec![result, hashed] }.into())
}

pub(super) fn cheapest_total(p: &Planner<'_>, rel: RelId) -> SqlResult<PathId> {
    p.st[rel].cheapest_total_path.ok_or_else(|| SqlError::internal("a subquery without a path"))
}

/// The plan of a subquery, where it comes from and what it takes of the query around.
struct Made {
    plan: Node,
    path: PathId,
    subroot: RootId,
    params: Vec<PlannerParamItem>,
}

/// The comparison with the rows of a subquery, and the parameters it has already in the place of its columns.
struct Test {
    expr: Option<Node>,
    params: Option<Vec<i32>>,
}

fn ints(list: &[i32]) -> Vec<Node> {
    list.iter().map(|n| Node::IntItem(*n)).collect()
}

/// `generate_subquery_params`: a parameter for each column of a subquery.
fn subquery_params(p: &mut Planner<'_>, tlist: &[Node]) -> SqlResult<(Vec<Node>, Vec<i32>)> {
    let mut params = Vec::new();
    let mut ids = Vec::new();
    for column in tlist.iter().filter_map(entry).filter(|column| !column.resjunk) {
        let expr = column.expr.as_ref().unwrap_or(&Node::Null);
        let (of, typmod) = (expr_type(p.s, expr)?, expr_typmod(p.s, expr)?);
        let param = new_exec_param(p.st, of, typmod, expr_collation(expr)?);
        ids.push(param.paramid);
        params.push(param.into());
    }
    Ok((params, ids))
}

/// `get_first_col_type`: the type of the first column.
pub(super) fn first_column(p: &mut Planner<'_>, plan: &Plan) -> SqlResult<(Oid, i32, Oid)> {
    match plan.targetlist.first().and_then(entry) {
        Some(column) if !column.resjunk => {
            let expr = column.expr.as_ref().unwrap_or(&Node::Null);
            Ok((expr_type(p.s, expr)?, expr_typmod(p.s, expr)?, expr_collation(expr)?))
        }
        _ => Ok((VOIDOID, -1, Oid::INVALID)),
    }
}

/// `build_subplan`: the node that runs a subquery, or the parameter with its value when it is worked out once.
fn build_subplan(
    p: &mut Planner<'_>,
    root: RootId,
    made: Made,
    (kind, link_id): (SubLinkType, i32),
    test: Test,
    unknown_eq_false: bool,
) -> SqlResult<Node> {
    let Made { mut plan, path, subroot, params } = made;
    let first = first_column(p, base(&mut plan)?)?;
    let mut sub = SubPlan {
        sub_link_type: kind,
        plan_name: p.st[subroot].plan_name.clone(),
        first_col_type: first.0,
        first_col_typmod: first.1,
        first_col_collation: first.2,
        unknown_eq_false,
        parallel_safe: base(&mut plan)?.parallel_safe,
        ..SubPlan::default()
    };
    for param in params {
        let mut arg = param.item;
        if matches!(arg, Node::Aggref(_) | Node::GroupingFunc(_) | Node::ReturningExpr(_)) {
            // It comes from here as it was, so its subqueries have no plan yet.
            let mut links = Sublinks { p, root, is_top: false, skip_placeholders: true };
            mutate(&mut arg, &mut links)?;
        }
        sub.par_param.push(Node::IntItem(param.param_id));
        sub.args.push(arg);
    }
    let is_once = sub.par_param.is_empty();
    let tlist = base(&mut plan)?.targetlist.clone();
    // What takes the place of the expression, when it is not the subplan itself.
    let mut value = None;
    match kind {
        SubLinkType::ExistsSublink if is_once => {
            value = Some(new_exec_param(p.st, BOOLOID, -1, Oid::INVALID).into());
        }
        SubLinkType::ExprSublink if is_once => {
            value = Some(new_exec_param(p.st, first.0, first.1, first.2).into());
        }
        SubLinkType::ArraySublink if is_once => {
            let array = get_promoted_array_type(p.s, first.0)?;
            if !array.is_valid() {
                let of = format_type(p.s, first.0)?;
                let message = format!("could not find array type for datatype {of}");
                return Err(SqlError::internal(message));
            }
            value = Some(new_exec_param(p.st, array, first.1, first.2).into());
        }
        SubLinkType::RowcompareSublink if is_once => {
            let (columns, ids) = subquery_params(p, &tlist)?;
            let mut test = test.expr.unwrap_or_default();
            convert_testexpr(&mut test, &columns)?;
            sub.param_ids = ints(&ids);
            sub.set_param = ints(&ids);
            sub.is_init_plan = true;
            value = Some(test);
        }
        SubLinkType::MultiexprSublink => {
            let (columns, ids) = subquery_params(p, &tlist)?;
            sub.set_param = ints(&ids);
            let known = &mut p.st[root].multiexpr_params;
            let place = usize::try_from(link_id - 1)
                .map_err(|_| SqlError::internal("a subquery of a SET without a number"))?;
            if known.len() <= place {
                known.resize(place + 1, Vec::new());
            }
            known[place] = columns;
            if is_once {
                value = Some(constant(p.s, RECORDOID, -1, Oid::INVALID, None)?.into());
            }
        }
        _ => {
            match (test.expr, test.params) {
                (Some(mut expr), None) => {
                    let (columns, ids) = subquery_params(p, &tlist)?;
                    convert_testexpr(&mut expr, &columns)?;
                    sub.testexpr = Some(expr);
                    sub.param_ids = ints(&ids);
                }
                (expr, ids) => {
                    sub.testexpr = expr;
                    sub.param_ids = ints(&ids.unwrap_or_default());
                }
            }
            if kind == SubLinkType::AnySublink && is_once && is_hashable(p, &mut plan, &sub)? {
                sub.use_hash_table = true;
            } else if is_once && p.s.guc.on("enable_material", true) && !keeps_rows(&plan) {
                plan = materialize_finished(p.s, plan)?;
            }
        }
    }
    if let Some(value) = &value {
        sub.is_init_plan = true;
        if let Node::Param(param) = value
            && sub.set_param.is_empty()
        {
            sub.set_param = vec![Node::IntItem(param.paramid)];
        }
    }
    let glob = &mut p.st.glob;
    glob.subpaths.push(Some(path));
    glob.subroots.push(subroot);
    sub.plan_id = glob.subroots.len() as i32;
    if is_once && !sub.is_init_plan && !sub.use_hash_table {
        glob.rewind_plan_ids.insert(sub.plan_id as usize);
    }
    cost_subplan(p, &mut sub, &mut plan)?;
    p.st.glob.subplans.push(plan);
    match value {
        Some(value) => {
            p.st[root].init_plans.push(sub.into());
            Ok(value)
        }
        None => Ok(sub.into()),
    }
}

/// `ExecMaterializesOutput`: whether a node can give its rows again without working them out.
fn keeps_rows(node: &Node) -> bool {
    matches!(
        node,
        Node::Material(_)
            | Node::FunctionScan(_)
            | Node::TableFuncScan(_)
            | Node::CteScan(_)
            | Node::NamedTuplestoreScan(_)
            | Node::WorkTableScan(_)
            | Node::Sort(_)
    )
}

/// `EstimateSubplanHashTableSpace`: the bytes of the table with the rows of a subquery.
fn hash_table_space(rows: f64, width: i32, unknown_eq_false: bool) -> f64 {
    if unknown_eq_false {
        return tuple_table_size(rows, width, 0.0);
    }
    // The rows with nulls go in another.
    tuple_table_size(rows, width, 0.0) + tuple_table_size((rows / 16.0).max(1.0), width, 0.0)
}

/// `subplan_is_hashable` and `testexpr_is_hashable`.
fn is_hashable(p: &mut Planner<'_>, plan: &mut Node, sub: &SubPlan) -> SqlResult<bool> {
    let plan = base(plan)?;
    if hash_table_space(plan.plan_rows, plan.plan_width, sub.unknown_eq_false)
        >= hash_memory_limit(p.s)
    {
        return Ok(false);
    }
    let ids: Vec<_> = sub.param_ids.iter().filter_map(int).collect();
    let tests = match &sub.testexpr {
        Some(Node::BoolExpr(e)) if e.boolop == BoolExprType::AndExpr => &e.args[..],
        Some(test @ Node::OpExpr(_)) => std::slice::from_ref(test),
        _ => return Ok(false),
    };
    for test in tests {
        let Node::OpExpr(op) = test else { return Ok(false) };
        let [left, right] = &op.args[..] else { return Ok(false) };
        if !is_hash_operator(p, op)?
            || contain_exec_param(left, &ids)?
            || contain_var_clause(right)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn int(node: &Node) -> Option<i32> {
    match node {
        Node::IntItem(n) => Some(*n),
        _ => None,
    }
}

/// `hash_ok_operator`: whether an operator can look for a value in a table.
pub(super) fn is_hash_operator(p: &mut Planner<'_>, op: &OpExpr) -> SqlResult<bool> {
    let [left, _] = &op.args[..] else { return Ok(false) };
    if [ARRAY_EQ_OP, RECORD_EQ_OP, RANGE_EQ_OP, MULTIRANGE_EQ_OP].contains(&(op.opno.0 as i32)) {
        // It depends on the types inside.
        let of = expr_type(p.s, left)?;
        return op_hashjoinable(p.s, op.opno, of);
    }
    let row = p.s.need(CacheId::Operoid, &[op.opno.into()])?;
    if !row.need(OPRCANHASH)?.as_bool()? {
        return Ok(false);
    }
    func_strict(p.s, row.oid(pg_operator::OPRCODE)?)
}

/// `cost_subplan`: what a subquery costs, once and each time it is asked.
pub(super) fn cost_subplan(
    p: &mut Planner<'_>,
    sub: &mut SubPlan,
    plan: &mut Node,
) -> SqlResult<()> {
    let keeps_rows = keeps_rows(plan);
    let plan = base(plan)?;
    let mut cost = cost_qual_eval(p.s, None, &sub.testexpr)?;
    let operator = cpu_operator_cost(p.s);
    if sub.use_hash_table {
        cost.startup += plan.total_cost + operator * plan.plan_rows;
    } else {
        let run = plan.total_cost - plan.startup_cost;
        match sub.sub_link_type {
            SubLinkType::ExistsSublink => cost.per_tuple += run / clamp_row_est(plan.plan_rows),
            SubLinkType::AllSublink | SubLinkType::AnySublink => {
                cost.per_tuple += 0.50 * run;
                cost.per_tuple += 0.50 * plan.plan_rows * operator;
            }
            _ => cost.per_tuple += run,
        }
        if sub.par_param.is_empty() && keeps_rows {
            cost.startup += plan.startup_cost;
        } else {
            cost.per_tuple += plan.startup_cost;
        }
    }
    sub.disabled_nodes = plan.disabled_nodes;
    sub.startup_cost = cost.startup;
    sub.per_call_cost = cost.per_tuple;
    Ok(())
}

/// Keeps the plan of a query of `WITH`, that who reads it finds by a parameter. It gives the number of the plan.
pub(super) fn add_cte_plan(
    p: &mut Planner<'_>,
    root: RootId,
    subroot: RootId,
    path: PathId,
    mut plan: Node,
) -> SqlResult<i32> {
    let first = first_column(p, base(&mut plan)?)?;
    let mut sub = SubPlan {
        sub_link_type: SubLinkType::CteSublink,
        plan_name: p.st[subroot].plan_name.clone(),
        first_col_type: first.0,
        first_col_typmod: first.1,
        first_col_collation: first.2,
        set_param: vec![Node::IntItem(special_param(p.st))],
        ..SubPlan::default()
    };
    let glob = &mut p.st.glob;
    glob.subpaths.push(Some(path));
    glob.subroots.push(subroot);
    sub.plan_id = glob.subroots.len() as i32;
    cost_subplan(p, &mut sub, &mut plan)?;
    p.st.glob.subplans.push(plan);
    let id = sub.plan_id;
    p.st[root].init_plans.push(sub.into());
    Ok(id)
}

/// `SS_identify_outer_params`: the parameters the queries around give.
pub fn identify_outer_params(p: &mut Planner<'_>, root: RootId) {
    if p.st.glob.param_exec_types.is_empty() {
        return;
    }
    let mut found = Bitmapset::new();
    let mut up = p.st[root].parent_root;
    while let Some(outer) = up {
        let outer = &p.st[outer];
        let params = outer.plan_params.iter().map(|param| param.param_id);
        let sets = outer.init_plans.iter().filter_map(|node| match node {
            Node::SubPlan(sub) => Some(&sub.set_param),
            _ => None,
        });
        let all = params.chain(sets.flatten().filter_map(int)).chain([outer.wt_param_id]);
        for id in all.filter_map(|id| usize::try_from(id).ok()) {
            found.insert(id);
        }
        up = outer.parent_root;
    }
    p.st[root].outer_params = found;
}

/// `SS_compute_initplan_cost`.
pub fn init_plans_cost(plans: &[Node]) -> f64 {
    let cost = |node: &Node| match node {
        Node::SubPlan(sub) => sub.startup_cost + sub.per_call_cost,
        _ => 0.0,
    };
    plans.iter().map(cost).fold(0.0, |total, cost| total + cost)
}

/// Whether a worker can go on without the value of any of some initial plans.
pub fn are_safe(plans: &[Node]) -> bool {
    !plans.iter().any(|node| matches!(node, Node::SubPlan(sub) if !sub.parallel_safe))
}

/// `SS_charge_for_initplans`: the paths of the whole query pay for what is worked out once.
pub fn charge_for_init_plans(p: &mut Planner<'_>, root: RootId, last: RelId) {
    if p.st[root].init_plans.is_empty() {
        return;
    }
    let cost = init_plans_cost(&p.st[root].init_plans);
    let safe = are_safe(&p.st[root].init_plans);
    if !safe {
        // A worker that finds one of them without its value cannot work it out.
        p.st[last].partial_pathlist.clear();
        p.st[last].consider_parallel = false;
    }
    let lists = [&p.st[last].pathlist, &p.st[last].partial_pathlist];
    for path in lists.into_iter().flatten().copied().collect::<Vec<_>>() {
        p.st[path].startup_cost += cost;
        p.st[path].total_cost += cost;
        p.st[path].parallel_safe &= safe;
    }
}
