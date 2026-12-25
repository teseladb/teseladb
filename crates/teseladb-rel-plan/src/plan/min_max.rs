//! Translated from optimizer/plan/planagg.c of the reference (see NOTICE), with `create_minmaxagg_path`,
//! `create_minmaxagg_plan` and `SS_make_initplan_from_plan`: the least and the greatest value of a column are the first ones in
//! its order, which an index may have.

use teseladb_rel_catalog::lsyscache::{
    get_equality_op_for_ordering_op, get_func_signature, type_is_rowtype,
};
use teseladb_rel_core::ids::{pg_aggregate, pg_type::INT8OID};
use teseladb_rel_core::{CacheId, Datum, Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Aggref, Limit, LimitOption, Node, NullTest, NullTestType, Param, Plan, RTEKind, ResultType,
    SortGroupClause, SubLinkType, SubPlan,
};

use super::create::{base, create_plan, one_row, path_tlist, targetlist};
use super::deconstruct::quals_of;
use super::params::new_exec_param;
use super::planmain::query_planner;
use super::planner::{choose_plan_name, path_target};
use super::subplans::{charge_for_init_plans, cost_subplan, first_column, identify_outer_params};
use crate::distributed::gather::apply_projection;
use crate::distributed::partial::is_safe;
use crate::info::path::{Path, PathKind};
use crate::info::rel::UpperRel;
use crate::info::target::{entry, make_entry};
use crate::info::{PathId, Planner, Relids, RootId};
use crate::path::append::cheapest_fraction_for_keys;
use crate::path::cost::cpu_tuple_cost;
use crate::path::make::{offer_in, path};
use crate::util::clauses::contain_mutable_functions;
use crate::util::cost::cost_qual_eval;
use crate::util::expr::{expr_collation, expr_type};
use crate::util::make::constant;
use crate::util::manip::increment_levels;
use crate::util::relnode::fetch_upper_rel;

/// An aggregate that is the first value in an order: `MinMaxAggInfo`.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct MinMaxAgg {
    pub function: Oid,
    pub target: Node,
    /// The query that gives it.
    pub subroot: RootId,
    pub path: PathId,
    /// What its first row costs.
    pub cost: f64,
    /// Where its value is.
    pub param: Param,
}

/// `preprocess_minmax_aggregates`: when the query only wants such values of one table, offers to look for each one apart.
pub(super) fn offer_min_max(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let parse = &p.st[root].parse;
    let grouped = !parse.group_clause.is_empty() || parse.grouping_sets.len() > 1;
    if !parse.has_aggs || grouped || parse.has_window_funcs || !parse.cte_list.is_empty() {
        return Ok(());
    }
    let mut from = parse.jointree.as_deref().map_or(&[][..], |from| &from.fromlist);
    let rtindex = loop {
        match from {
            [Node::FromExpr(inside)] => from = &inside.fromlist,
            [Node::RangeTblRef(only)] => break only.rtindex,
            _ => return Ok(()),
        }
    };
    let rte = p.st[root].rte(rtindex)?;
    // A UNION ALL that was made one with the query is read as a table with children.
    let known = match rte.rtekind {
        RTEKind::RteRelation => true,
        RTEKind::RteSubquery => rte.inh,
        _ => false,
    };
    if !known {
        return Ok(());
    }
    let Some(wanted) = wanted(p, root)? else { return Ok(()) };
    let mut found = Vec::with_capacity(wanted.len());
    for (function, order, target) in wanted {
        let (equal, reverse) = get_equality_op_for_ordering_op(p.s, order)?;
        if !equal.is_valid() {
            let message = format!("could not find equality operator for ordering operator {order}");
            return Err(SqlError::internal(message));
        }
        // The nulls are left out, so it does not matter where an index has them.
        let mut first = None;
        for nulls_first in [reverse, !reverse] {
            let clause = SortGroupClause {
                eqop: equal,
                sortop: order,
                reverse_sort: reverse,
                nulls_first,
                ..SortGroupClause::default()
            };
            first = first_value(p, root, &target, clause)?;
            if first.is_some() {
                break;
            }
        }
        let Some((subroot, path, cost)) = first else { return Ok(()) };
        found.push((function, target, subroot, path, cost));
    }
    let mut aggs = Vec::with_capacity(found.len());
    for (function, target, subroot, path, cost) in found {
        let of = (expr_type(p.s, &target)?, expr_collation(&target)?);
        let param = new_exec_param(p.st, of.0, -1, of.1);
        aggs.push(MinMaxAgg { function, target, subroot, path, cost, param });
    }
    let made = min_max_path(p, root, aggs)?;
    let rel = made.parent;
    offer_in(p.st, rel, made);
    Ok(())
}

/// `can_minmax_aggs`: the function, the operator of the order and the argument of each aggregate; `None` when some is not the
/// first value in an order.
fn wanted(p: &mut Planner<'_>, root: RootId) -> SqlResult<Option<Vec<(Oid, Oid, Node)>>> {
    let mut found = Vec::new();
    for info in p.st[root].agginfos.clone() {
        let Some(Node::Aggref(agg)) = info.aggrefs.first() else { return Ok(None) };
        let [arg] = &agg.args[..] else { return Ok(None) };
        if !agg.aggorder.is_empty() || agg.aggfilter.is_some() {
            return Ok(None);
        }
        let Some(order) = sort_operator(p, agg.aggfnoid)? else { return Ok(None) };
        let Some(expr) = entry(arg).and_then(|e| e.expr.clone()) else { return Ok(None) };
        let of = expr_type(p.s, &expr)?;
        if contain_mutable_functions(p.s, &expr)? || type_is_rowtype(p.s, of)? {
            return Ok(None);
        }
        found.push((agg.aggfnoid, order, expr));
    }
    Ok(Some(found))
}

/// `fetch_agg_sort_op`.
fn sort_operator(p: &mut Planner<'_>, function: Oid) -> SqlResult<Option<Oid>> {
    let Some(row) = p.s.lookup(CacheId::Aggfnoid, &[function.into()])? else { return Ok(None) };
    let order = row.oid(pg_aggregate::AGGSORTOP)?;
    if !order.is_valid() {
        return Ok(None);
    }
    // What it gives has to be of the type it reads.
    let (gives, args) = get_func_signature(p.s, function)?;
    Ok((args == [gives]).then_some(order))
}

/// `build_minmax_path`: plans `SELECT target FROM … WHERE target IS NOT NULL ORDER BY target LIMIT 1`. `None` when nothing
/// gives that order without a sort.
fn first_value(
    p: &mut Planner<'_>,
    root: RootId,
    target: &Node,
    mut clause: SortGroupClause,
) -> SqlResult<Option<(RootId, PathId, f64)>> {
    let mut sub = p.st[root].clone();
    sub.query_level += 1;
    sub.parent_root = Some(root);
    sub.plan_name = Some(choose_plan_name(&mut p.st.glob, "minmax", true));
    sub.plan_params = Vec::new();
    sub.outer_params = Relids::new();
    sub.init_plans = Vec::new();
    sub.agginfos = Vec::new();
    sub.aggtransinfos = Vec::new();
    sub.operation = None;
    let mut query = Node::Query(Box::new(std::mem::take(&mut sub.parse)));
    increment_levels(&mut query, 1, 1)?;
    let Node::Query(mut parse) = query else {
        return Err(SqlError::internal("a query that is another node"));
    };
    for info in &mut sub.append_rel_list {
        for var in &mut info.translated_vars {
            increment_levels(var, 1, 1)?;
        }
    }
    clause.tle_sort_group_ref = 1;
    let mut tle = make_entry(target.clone(), 1, Some("agg_target".into()), false);
    tle.ressortgroupref = clause.tle_sort_group_ref;
    parse.target_list = vec![tle.into()];
    sub.processed_tlist = parse.target_list.clone();
    parse.having_qual = None;
    sub.has_having_qual = false;
    parse.distinct_clause = Vec::new();
    parse.has_distinct_on = false;
    parse.has_aggs = false;
    let present: Node = NullTest {
        arg: Some(target.clone()),
        nulltesttype: NullTestType::IsNotNull,
        location: -1,
        ..NullTest::default()
    }
    .into();
    let from = parse.jointree.get_or_insert_default();
    let mut quals = quals_of(from.quals.take());
    if !quals.contains(&present) {
        quals.insert(0, present);
    }
    from.quals = Some(Node::List(quals));
    parse.sort_clause = vec![clause.into()];
    parse.limit_offset = None;
    let one = constant(p.s, INT8OID, -1, Oid::INVALID, Some(Datum::Int8(1)))?;
    parse.limit_count = Some(one.into());
    parse.limit_option = LimitOption::LimitOptionCount;
    sub.parse = *parse;
    sub.tuple_fraction = 1.0;
    sub.limit_tuples = 1.0;
    let sub = p.st.add_root(sub);
    let last = query_planner(p, sub)?;
    identify_outer_params(p, sub);
    charge_for_init_plans(p, sub, last);
    let rows = p.st[last].rows;
    let part = if rows > 1.0 { 1.0 / rows } else { 1.0 };
    let (paths, keys) = (&p.st[last].pathlist, &p.st[sub].query_pathkeys);
    let Some(best) = cheapest_fraction_for_keys(p.st, paths, keys, part) else { return Ok(None) };
    let tlist = p.st[sub].processed_tlist.clone();
    let target = path_target(p, sub, &tlist)?;
    let made = apply_projection(p, sub, last, best, target)?;
    let cost = made.startup_cost + part * (made.total_cost - made.startup_cost);
    Ok(Some((sub, p.st.add_path_node(made), cost)))
}

/// `create_minmaxagg_path`.
fn min_max_path(p: &mut Planner<'_>, root: RootId, aggs: Vec<MinMaxAgg>) -> SqlResult<Path> {
    let rel = fetch_upper_rel(p.st, root, UpperRel::GroupAgg, &Relids::new());
    let tlist = p.st[root].processed_tlist.clone();
    let target = path_target(p, root, &tlist)?;
    let quals = quals_of(p.st[root].parse.having_qual.clone());
    let (mut startup, mut disabled, mut safe) = (0.0, 0, true);
    for agg in &aggs {
        startup += agg.cost;
        disabled += p.st[agg.path].disabled_nodes;
        safe &= p.st[agg.path].parallel_safe;
    }
    startup += target.cost.startup;
    let having = cost_qual_eval(p.s, Some(&mut p.st.view(root)), &quals)?;
    let total = startup + target.cost.per_tuple + cpu_tuple_cost(p.s);
    let safe = safe && is_safe(p, root, &target.exprs)? && is_safe(p, root, &quals)?;
    let mut made = path(p, rel, target, PathKind::MinMaxAgg { quals, aggs });
    made.rows = 1.0;
    made.disabled_nodes = disabled;
    made.startup_cost = startup + having.startup;
    made.total_cost = total + (having.startup + having.per_tuple);
    made.parallel_safe = safe;
    Ok(made)
}

/// `create_minmaxagg_plan`: a row with the values, that are each worked out once.
pub(super) fn min_max_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    quals: &[Node],
    aggs: &[MinMaxAgg],
) -> SqlResult<Node> {
    for agg in aggs {
        let below = create_plan(p, agg.subroot, agg.path)?;
        let first = &p.st[agg.path];
        let plan = Plan {
            disabled_nodes: first.disabled_nodes,
            startup_cost: first.startup_cost,
            total_cost: agg.cost,
            plan_rows: 1.0,
            plan_width: first.target.width,
            parallel_safe: first.parallel_safe,
            targetlist: targetlist(&below),
            lefttree: Some(below),
            ..Plan::default()
        };
        let parse = &p.st[agg.subroot].parse;
        let limit = Limit {
            plan,
            limit_offset: parse.limit_offset.clone(),
            limit_count: parse.limit_count.clone(),
            limit_option: parse.limit_option,
            ..Limit::default()
        };
        add_init_plan(p, root, agg, limit.into())?;
    }
    let tlist = path_tlist(p, root, path)?;
    let mut node = one_row(p.st, path, tlist, quals.to_vec());
    if let Node::ResultPlan(result) = &mut node {
        result.result_type = ResultType::ResultTypeMinmax;
    }
    p.st[root].minmax_aggs = aggs.to_vec();
    Ok(node)
}

/// `SS_make_initplan_from_plan`.
fn add_init_plan(
    p: &mut Planner<'_>,
    root: RootId,
    agg: &MinMaxAgg,
    mut plan: Node,
) -> SqlResult<()> {
    let first = first_column(p, base(&mut plan)?)?;
    let parallel_safe = base(&mut plan)?.parallel_safe;
    let glob = &mut p.st.glob;
    glob.subpaths.push(None);
    glob.subroots.push(agg.subroot);
    let mut sub = SubPlan {
        sub_link_type: SubLinkType::ExprSublink,
        plan_id: p.st.glob.subroots.len() as i32,
        plan_name: p.st[agg.subroot].plan_name.clone(),
        first_col_type: first.0,
        first_col_typmod: first.1,
        first_col_collation: first.2,
        is_init_plan: true,
        parallel_safe,
        set_param: vec![Node::IntItem(agg.param.paramid)],
        ..SubPlan::default()
    };
    cost_subplan(p, &mut sub, &mut plan)?;
    p.st.glob.subplans.push(plan);
    p.st[root].init_plans.push(sub.into());
    Ok(())
}

/// `find_minmax_agg_replacement_param`: where the value of an aggregate is, when it is looked for apart.
pub(super) fn replacement(known: &[MinMaxAgg], agg: &Aggref) -> Option<Node> {
    let [arg] = &agg.args[..] else { return None };
    let arg = entry(arg)?.expr.as_ref()?;
    let found = known.iter().find(|k| k.function == agg.aggfnoid && k.target == *arg)?;
    Some(found.param.clone().into())
}
