//! Translated from the parts about eager aggregation of optimizer/plan/initsplan.c, optimizer/util/relnode.c,
//! optimizer/path/allpaths.c and optimizer/path/joinrels.c of the reference (see NOTICE): the groups are worked out in part
//! before a join, which then reads fewer rows, and again above it.

use std::rc::Rc;

use teseladb_rel_catalog::relcache::constraints;
use teseladb_rel_core::ids::pg_constraint;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{AggSplit, AggStrategy, JoinType, Node, SortGroupClause, Var};

use super::all::is_dummy;
use super::equivclass::add_child_key_equivalences;
use super::group::{Grouping, aggregate_part};
use super::joinrels::{add_paths, mark_dummy};
use super::keys::{
    SortInfo, group_clause, pathkey_from_sortinfo, pathkeys_for_sortclauses, sortgroupref_expr,
};
use super::make::{offer, projection, set_cheapest};
use super::ordered::ordered;
use crate::distributed::{aggregate::mark_partial, partial};
use crate::info::clause::{PathKey, SpecialJoinInfo};
use crate::info::rel::RelOptInfo;
use crate::info::target::{PathTarget, entry};
use crate::info::{EcId, PathId, Planner, RelId, Relids, RinfoId, RootId, State};
use crate::path::cost_join::join_size;
use crate::plan::grouping::{is_hashable, is_sortable};
use crate::prep::agg::{AggCosts, agg_costs_of};
use crate::selfuncs::groups::estimate_num_groups;
use crate::util::appendinfo::adjust_attrs_multilevel;
use crate::util::catalog;
use crate::util::clauses::contain_volatile_functions;
use crate::util::expr::{expr_collation, expr_type};
use crate::util::opfamily::ordering_op;
use crate::util::typcache::{opfamily_proc, type_ops};
use crate::util::var::{Pull, PullFlags, pull_var_clause, pull_var_clauses, pull_varnos};
use crate::util::width::set_target_cost_width;

/// `BTEQUALIMAGE_PROC`.
const EQUAL_IMAGE_PROC: i16 = 4;
/// How many rows a group has to have for it to be worth it, unless `min_eager_agg_group_size` says another thing.
const LEAST_ROWS: f64 = 8.0;

/// `AggClauseInfo`.
#[derive(Clone, Debug)]
pub struct AggClause {
    /// The aggregate.
    pub aggref: Node,
    /// The relations it uses.
    pub relids: Relids,
}

/// `GroupingExprInfo`.
#[derive(Clone, Debug)]
pub struct GroupingExpr {
    /// The column.
    pub expr: Node,
    /// The clause of the `GROUP BY` it is of.
    pub sortref: u32,
    /// What it is equal to.
    pub ec: Option<EcId>,
}

/// What a query gives to work out its groups before its joins; without aggregates or columns it cannot be done.
#[derive(Clone, Debug, Default)]
pub struct Eager {
    /// `agg_clause_list`.
    pub aggs: Vec<AggClause>,
    /// `group_expr_list`.
    pub groups: Vec<GroupingExpr>,
    /// The columns that are outside the aggregates: `tlist_vars`.
    pub vars: Vec<Node>,
}

impl Eager {
    fn is_possible(&self) -> bool {
        !self.aggs.is_empty() && !self.groups.is_empty()
    }
}

/// `RelAggInfo`: how a relation is grouped.
#[derive(Clone, Debug)]
pub struct RelAggInfo {
    /// What the groups give.
    pub target: Rc<PathTarget>,
    /// What they read.
    pub input: Rc<PathTarget>,
    /// The clauses of the groups.
    pub clauses: Vec<Node>,
    /// The expression of each one.
    pub exprs: Vec<Node>,
    /// The relations whose join is grouped.
    pub apply_at: Relids,
    /// How many groups there are.
    pub rows: f64,
    /// Whether they are few enough.
    pub is_useful: bool,
}

/// `setup_eager_aggregation`: whether the groups of a query can be worked out before its joins, and what is needed for it.
pub fn setup(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let r = &p.st[root];
    let is_risky = r.aggtransinfos.iter().any(|state| state.aggtransspace < 0);
    if !p.s.guc.on("enable_eager_aggregate", true)
        || r.processed_group_clause.is_empty()
        || !r.parse.grouping_sets.is_empty()
        || r.num_ordered_aggs > 0
        || r.has_non_partial_aggs
        || r.has_non_serial_aggs
        || r.parse.has_target_sr_fs
        || r.all_baserels.len() < 2
        || is_risky
    {
        return Ok(());
    }
    let Some(mut eager) = aggregates(p, root)? else { return Ok(()) };
    if !eager.aggs.is_empty() {
        eager.groups = columns(p, root)?.unwrap_or_default();
    }
    p.st[root].eager = Rc::new(eager);
    Ok(())
}

/// `create_agg_clause_infos`: the aggregates of the query; `None` when one of them has to see every row.
fn aggregates(p: &mut Planner<'_>, root: RootId) -> SqlResult<Option<Eager>> {
    let flags = PullFlags {
        aggregates: Pull::Include,
        windows: Pull::Recurse,
        placeholders: Pull::Recurse,
    };
    let r = &p.st[root];
    let all = r.all_baserels.clone();
    let mut exprs = pull_var_clauses(&r.processed_tlist, flags)?;
    exprs.extend(pull_var_clauses(&r.parse.having_qual, flags)?);
    let mut found = Eager::default();
    let mut used = Relids::new();
    for expr in exprs {
        let Node::Aggref(aggref) = &expr else {
            if !matches!(expr, Node::Var(_)) {
                return Ok(None);
            }
            if !found.vars.contains(&expr) {
                found.vars.push(expr);
            }
            continue;
        };
        if contain_volatile_functions(p.s, &expr)?
            || (p.st[root].qual_security_level > 0
                && !catalog::func_leakproof(p.s, aggref.aggfnoid)?)
        {
            return Ok(None);
        }
        let relids = pull_varnos(Some(&p.st.view(root)), &expr)?;
        used = used.union(&relids);
        if all.is_subset(&used) {
            return Ok(None);
        }
        if !found.aggs.iter().any(|agg| agg.aggref == expr) {
            found.aggs.push(AggClause { aggref: expr, relids });
        }
    }
    Ok(Some(found))
}

/// `create_grouping_expr_infos`: the columns of the `GROUP BY`; `None` when one of them does not serve.
fn columns(p: &mut Planner<'_>, root: RootId) -> SqlResult<Option<Vec<GroupingExpr>>> {
    let r = &p.st[root];
    let (clauses, tlist) = (r.processed_group_clause.clone(), r.processed_tlist.clone());
    let mut found = Vec::with_capacity(clauses.len());
    for clause in &clauses {
        let clause = group_clause(clause)?;
        let expr = sortgroupref_expr(clause.tle_sort_group_ref, &tlist)?;
        if !matches!(expr, Node::Var(_)) || !is_equal_when_alike(p.s, expr)? {
            return Ok(None);
        }
        let ec = class_of_clause(p, root, clause, expr)?;
        found.push(GroupingExpr { expr: expr.clone(), sortref: clause.tle_sort_group_ref, ec });
    }
    Ok(Some(found))
}

/// Whether two equal values of an expression are the same byte by byte. Otherwise a group would lose which of them it had.
fn is_equal_when_alike(s: &mut Session, expr: &Node) -> SqlResult<bool> {
    let of = expr_type(s, expr)?;
    let (family, on) = type_ops(s, of)?.btree;
    if !family.is_valid() || !on.is_valid() {
        return Ok(false);
    }
    let function = opfamily_proc(s, family, on, on, EQUAL_IMAGE_PROC)?;
    if !function.is_valid() {
        return Ok(false);
    }
    let answer = s.call(function, expr_collation(expr)?, &[Some(on.into())])?;
    answer.map_or(Ok(false), |yes| yes.as_bool())
}

/// `get_eclass_for_sortgroupclause`.
fn class_of_clause(
    p: &mut Planner<'_>,
    root: RootId,
    clause: &SortGroupClause,
    expr: &Node,
) -> SqlResult<Option<EcId>> {
    if !clause.sortop.is_valid() {
        return Ok(None);
    }
    let order = ordering_op(p.s, clause.sortop)?.ok_or_else(|| {
        SqlError::internal(format!("operator {} is not a valid ordering operator", clause.sortop))
    })?;
    let info = SortInfo {
        opfamily: order.family,
        opcintype: order.left,
        collation: expr_collation(expr)?,
        reverse: false,
        nulls_first: false,
        sortref: clause.tle_sort_group_ref,
    };
    let key = pathkey_from_sortinfo(p, root, expr, info, &Relids::new(), false)?;
    Ok(key.map(|key| key.ec))
}

/// `setup_simple_grouped_rels`: the groups of each relation of the `FROM`.
pub fn group_base_rels(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    if !p.st[root].eager.is_possible() {
        return Ok(());
    }
    // A table goes before its partitions, which take what is known of it.
    for rel in p.st[root].base_rels().collect::<Vec<_>>() {
        if is_dummy(p.st, rel) {
            continue;
        }
        let Some(mut info) = agg_info(p, root, rel, true)?.filter(|info| info.is_useful) else {
            continue;
        };
        info.apply_at = p.st[rel].relids.clone();
        let rows = info.rows;
        let grouped = grouped_rel(p.st, rel, info);
        p.st[grouped].rows = rows;
    }
    Ok(())
}

/// `build_grouped_rel`: a relation like another, for its groups.
fn grouped_rel(st: &mut State, rel: RelId, info: RelAggInfo) -> RelId {
    let grouped = RelOptInfo {
        pathlist: Vec::new(),
        ppilist: Vec::new(),
        partial_pathlist: Vec::new(),
        cheapest_startup_path: None,
        cheapest_total_path: None,
        cheapest_parameterized_paths: Vec::new(),
        part: None,
        part_keys: None,
        part_bounds: None,
        parts_merged: false,
        nparts: None,
        part_rels: Vec::new(),
        live_parts: Relids::new(),
        all_partrels: Relids::new(),
        consider_partitionwise_join: false,
        serverid: Oid::INVALID,
        wrapper: None,
        rows: 0.0,
        reltarget: info.target.clone(),
        agg_info: Some(info),
        ..st[rel].clone()
    };
    let grouped = st.add_rel(grouped);
    st[rel].grouped_rel = Some(grouped);
    grouped
}

/// `create_rel_agg_info`: how a relation is grouped, if it can be. `counts` asks for how many groups there are.
fn agg_info(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    counts: bool,
) -> SqlResult<Option<RelAggInfo>> {
    if let Some(top) = p.st[rel].top_parent {
        return child_info(p, root, (rel, top), counts);
    }
    if !is_possible_for(p, root, rel)? {
        return Ok(None);
    }
    let Some(mut made) = targets(p, root, rel)?.filter(|made| !made.clauses.is_empty()) else {
        return Ok(None);
    };
    for agg in &p.st[root].eager.clone().aggs {
        let mut aggref = agg.aggref.clone();
        if let Node::Aggref(aggref) = &mut aggref {
            mark_partial(aggref, AggSplit::AggsplitInitialSerial);
        }
        made.target.add(aggref, 0);
    }
    let mut info = RelAggInfo {
        target: set_target_cost_width(p, root, made.target)?,
        input: set_target_cost_width(p, root, made.input)?,
        clauses: made.clauses,
        exprs: made.exprs,
        apply_at: Relids::new(),
        rows: 0.0,
        is_useful: false,
    };
    if counts {
        count_groups(p, root, rel, &mut info)?;
    }
    Ok(Some(info))
}

/// How many groups there are, and whether there are few enough.
fn count_groups(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    info: &mut RelAggInfo,
) -> SqlResult<()> {
    let rows = p.st[rel].rows;
    info.rows = estimate_num_groups(p, root, &info.exprs, rows)?;
    info.is_useful = rows / info.rows >= p.s.guc.real("min_eager_agg_group_size", LEAST_ROWS);
    Ok(())
}

/// The same of a partition: that of the whole table with its columns.
fn child_info(
    p: &mut Planner<'_>,
    root: RootId,
    (rel, top): (RelId, RelId),
    counts: bool,
) -> SqlResult<Option<RelAggInfo>> {
    let Some(of_top) = p.st[top].grouped_rel.and_then(|g| p.st[g].agg_info.clone()) else {
        return Ok(None);
    };
    let mut info = RelAggInfo { apply_at: Relids::new(), ..of_top };
    for target in [&mut info.target, &mut info.input] {
        for expr in &mut Rc::make_mut(target).exprs {
            adjust_attrs_multilevel(p, root, expr, rel, top)?;
        }
    }
    for expr in &mut info.exprs {
        adjust_attrs_multilevel(p, root, expr, rel, top)?;
    }
    if counts {
        count_groups(p, root, rel, &mut info)?;
    }
    Ok(Some(info))
}

/// `eager_aggregation_possible_for_relation`.
fn is_possible_for(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<bool> {
    let (r, of) = (&p.st[root], &p.st[rel]);
    let relids = &of.relids;
    // The rows an outer join adds are not there yet.
    let mut base = relids.iter().filter_map(|n| r.base_rel_opt(n as i32));
    if !base.all(|base| p.st[base].nulling_relids.is_subset(relids)) {
        return Ok(false);
    }
    // Nor does a semijoin give those of its right side.
    let hides = |sj: &SpecialJoinInfo| {
        matches!(sj.jointype, JoinType::JoinSemi | JoinType::JoinAnti)
            && relids.overlaps(&sj.min_righthand)
            && !sj.min_lefthand.is_subset(relids)
    };
    if r.join_info_list.iter().any(|sj| hides(&p.st[*sj]))
        || of.reltarget.exprs.iter().any(|expr| matches!(expr, Node::PlaceHolderVar(_)))
        || !r.eager.aggs.iter().all(|agg| agg.relids.is_subset(relids))
    {
        return Ok(false);
    }
    for rinfo in of.joininfo.clone() {
        let clause = p.st[rinfo].clause.clone();
        if contain_volatile_functions(p.s, &clause)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What the groups of a relation give and read.
#[derive(Default)]
struct Targets {
    target: PathTarget,
    input: PathTarget,
    clauses: Vec<Node>,
    exprs: Vec<Node>,
}

/// `init_grouping_targets`; `None` when some column is lost with the groups.
fn targets(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<Option<Targets>> {
    let r = &p.st[root];
    let clauses = r.processed_group_clause.clone();
    let sortrefs = r.processed_tlist.iter().filter_map(entry).map(|e| e.ressortgroupref);
    let mut last = sortrefs.max().unwrap_or(0);
    let mut made = Targets::default();
    let mut dependent = Vec::new();
    for expr in p.st[rel].reltarget.exprs.clone() {
        let Node::Var(var) = &expr else {
            let message = format!("unexpected node type in rel targetlist: {}", expr.tag());
            return Err(SqlError::internal(message));
        };
        let sortref = sortgroupref_of(p, root, &expr)?;
        if sortref > 0 {
            let of = |node: &&Node| {
                group_clause(node).is_ok_and(|clause| clause.tle_sort_group_ref == sortref)
            };
            let missing = || SqlError::internal("ORDER/GROUP BY expression not found in list");
            let clause = clauses.iter().find(of).ok_or_else(missing)?;
            made.target.add(expr.clone(), sortref);
            made.input.add(expr.clone(), sortref);
            if !made.clauses.contains(clause) {
                made.clauses.push(clause.clone());
                made.exprs.push(expr);
            }
        } else if is_needed_by_join(p, root, var, rel)? {
            // The rows of a group have to find the same rows on the other side.
            if !is_equal_when_alike(p.s, &expr)? {
                return Ok(None);
            }
            last += 1;
            let of = expr_type(p.s, &expr)?;
            let ops = type_ops(p.s, of)?;
            let clause = SortGroupClause {
                tle_sort_group_ref: last,
                eqop: ops.eq,
                sortop: ops.lt,
                hashable: ops.hash_proc.is_valid(),
                ..SortGroupClause::default()
            };
            made.target.add(expr.clone(), last);
            made.input.add(expr.clone(), last);
            made.clauses.push(clause.into());
            made.exprs.push(expr);
        } else if is_only_in_aggregates(p, root, &expr, var)? {
            made.input.add_new(expr);
        } else {
            dependent.push((var.varno, expr));
        }
    }
    for (varno, expr) in dependent {
        let relation = p.st[root].rte(varno)?.relid;
        if !depends_on(p.s, relation, varno, &made.target.exprs)? {
            return Ok(None);
        }
        made.target.add_new(expr.clone());
        made.input.add_new(expr);
    }
    Ok(Some(made))
}

/// `check_functional_grouping`: whether the primary key of a table is among the columns of the groups.
fn depends_on(s: &mut Session, relation: Oid, varno: i32, grouped: &[Node]) -> SqlResult<bool> {
    if !relation.is_valid() {
        return Ok(false);
    }
    let keys = constraints(s, relation)?;
    let Some(key) = keys.iter().find(|c| c.contype == pg_constraint::CONSTRAINT_PRIMARY) else {
        return Ok(false);
    };
    let has = |attno: &i16| {
        let is = |node: &Node| {
            matches!(node, Node::Var(v)
                if v.varno == varno && v.varlevelsup == 0 && v.varattno == *attno)
        };
        grouped.iter().any(is)
    };
    let columns = key.conkey.as_deref().unwrap_or_default();
    Ok(!key.condeferrable && !columns.is_empty() && columns.iter().all(has))
}

/// `is_var_in_aggref_only`.
fn is_only_in_aggregates(p: &Planner<'_>, root: RootId, expr: &Node, var: &Var) -> SqlResult<bool> {
    let eager = &p.st[root].eager;
    let flags = PullFlags {
        aggregates: Pull::Recurse,
        windows: Pull::Recurse,
        placeholders: Pull::Recurse,
    };
    for agg in &eager.aggs {
        if agg.relids.contains(var.varno as usize)
            && pull_var_clause(&agg.aggref, flags)?.contains(expr)
        {
            return Ok(!eager.vars.contains(expr));
        }
    }
    Ok(false)
}

/// `is_var_needed_by_join`: whether a join above a relation needs a column.
fn is_needed_by_join(p: &Planner<'_>, root: RootId, var: &Var, rel: RelId) -> SqlResult<bool> {
    let base = &p.st[p.st[root].base_rel(var.varno)?];
    let mut relids = p.st[rel].relids.clone();
    // The 0 is the result of the query.
    relids.insert(0);
    let needed = base.attr(var.varattno).and_then(|at| base.attr_needed.get(at));
    Ok(needed.is_some_and(|needed| !needed.is_subset(&relids)))
}

/// `get_expression_sortgroupref`: the clause of the `GROUP BY` a column is of, or is equal to one of; 0 if none.
fn sortgroupref_of(p: &mut Planner<'_>, root: RootId, expr: &Node) -> SqlResult<u32> {
    let Node::Var(var) = expr else { return Ok(0) };
    for group in &p.st[root].eager.clone().groups {
        if group.expr == *expr {
            return Ok(group.sortref);
        }
        let Some(ec) = group.ec else { continue };
        if !p.st[ec].relids.contains(var.varno as usize)
            || expr_type(p.s, expr)? != expr_type(p.s, &group.expr)?
        {
            continue;
        }
        if p.st[ec].members.iter().any(|em| p.st[*em].expr == *expr) {
            return Ok(group.sortref);
        }
    }
    Ok(0)
}

/// `set_grouped_rel_pathlist`, and what is done with the groups of a join: the paths of the groups of a relation, once it has
/// its own.
pub fn set_grouped_paths(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let Some(grouped) = p.st[rel].grouped_rel else { return Ok(()) };
    generate(p, root, (grouped, rel))?;
    set_cheapest(p.st, grouped)
}

/// `generate_grouped_paths`.
fn generate(p: &mut Planner<'_>, root: RootId, (grouped, rel): (RelId, RelId)) -> SqlResult<()> {
    if is_dummy(p.st, rel) {
        return mark_dummy(p, grouped);
    }
    let info = p.st[grouped].agg_info.clone();
    let info = info.ok_or_else(|| SqlError::internal("groups without their columns"))?;
    // The groups are worked out as low as they are worth it, and nowhere else.
    if info.apply_at != p.st[rel].relids || !info.is_useful {
        return Ok(());
    }
    let costs = agg_costs_of(p, root, AggSplit::AggsplitInitialSerial)?;
    let keys = if is_sortable(&info.clauses)? {
        // The orders are of the whole table.
        let top = p.st[rel].top_parent.and_then(|top| p.st[top].grouped_rel);
        let of_top = top.and_then(|top| p.st[top].agg_info.as_ref()).map(|info| &info.target);
        let tlist = of_top.unwrap_or(&info.target).to_tlist();
        let keys = pathkeys_for_sortclauses(p, root, &info.clauses, &tlist)?;
        add_child_key_equivalences(p, root, rel, &keys)?;
        Some(keys)
    } else {
        None
    };
    let whole = p.st[rel].cheapest_total_path.filter(|_| !p.st[rel].pathlist.is_empty());
    let shared = p.st[rel].partial_pathlist.first().copied();
    let shared = shared.filter(|_| p.st[grouped].consider_parallel);
    let sides = [(whole, false), (shared, true)];
    let mut made = Vec::new();
    for (cheapest, is_partial) in sides {
        let Some(cheapest) = cheapest else { continue };
        let rows = p.st[cheapest].rows;
        let groups = estimate_num_groups(p, root, &info.exprs, rows)?;
        made.push(Input { cheapest, is_partial, groups, info: &info, costs: &costs });
    }
    if let Some(keys) = &keys {
        for input in &made {
            sorted(p, root, (grouped, rel), input, keys)?;
        }
    }
    if is_hashable(&info.clauses)? {
        for input in &made {
            let path = with_input(p, grouped, input.cheapest, &info);
            add(p, root, (grouped, path), AggStrategy::AggHashed, input)?;
        }
    }
    Ok(())
}

/// The paths that are grouped: the whole ones or those of each worker.
struct Input<'a> {
    cheapest: PathId,
    is_partial: bool,
    groups: f64,
    info: &'a RelAggInfo,
    costs: &'a AggCosts,
}

/// A path with only what the groups read.
fn with_input(p: &mut Planner<'_>, grouped: RelId, path: PathId, info: &RelAggInfo) -> PathId {
    let path = projection(p, grouped, path, info.input.clone());
    p.st.add_path_node(path)
}

/// The groups of the paths in order, or that are worth sorting.
fn sorted(
    p: &mut Planner<'_>,
    root: RootId,
    (grouped, rel): (RelId, RelId),
    input: &Input<'_>,
    keys: &[PathKey],
) -> SqlResult<()> {
    let list = if input.is_partial { &p.st[rel].partial_pathlist } else { &p.st[rel].pathlist };
    for path in list.clone() {
        if path != input.cheapest && p.st[path].param_info.is_some() {
            continue;
        }
        let projected = with_input(p, grouped, path, input.info);
        let cheapest = (path == input.cheapest).then_some(projected);
        let Some(path) = ordered(p, root, grouped, (projected, cheapest), keys, -1.0)? else {
            continue;
        };
        add(p, root, (grouped, path), AggStrategy::AggSorted, input)?;
    }
    Ok(())
}

fn add(
    p: &mut Planner<'_>,
    root: RootId,
    (grouped, path): (RelId, PathId),
    strategy: AggStrategy,
    input: &Input<'_>,
) -> SqlResult<()> {
    let clause = input.info.clauses.clone();
    let grouping = Grouping { strategy, clause, qual: Vec::new(), groups: input.groups };
    let grouping = (grouping, AggSplit::AggsplitInitialSerial);
    let target = input.info.target.clone();
    let made = aggregate_part(p, root, (grouped, path), target, grouping, input.costs)?;
    if input.is_partial {
        partial::offer(p.st, made);
    } else {
        offer(p.st, made);
    }
    Ok(())
}

/// `make_grouped_join_rel`: the groups of a join, with the paths that join the groups of one of its sides.
pub fn group_join(
    p: &mut Planner<'_>,
    root: RootId,
    (rel1, rel2): (RelId, RelId),
    joinrel: RelId,
    sj: &SpecialJoinInfo,
    restrictlist: &[RinfoId],
) -> SqlResult<()> {
    if !p.st[root].eager.is_possible() {
        return Ok(());
    }
    let groups_of = |rel: RelId| p.st[rel].grouped_rel.filter(|g| !is_dummy(p.st, *g));
    // Two sides with groups cannot be joined.
    let sides = match (groups_of(rel1), groups_of(rel2)) {
        (Some(grouped), None) => Some((grouped, rel2, grouped)),
        (None, Some(grouped)) => Some((rel1, grouped, grouped)),
        _ => None,
    };
    let size = |p: &mut Planner<'_>, rel: RelId, (outer, inner): (RelId, RelId)| {
        let rows = (p.st[outer].rows, p.st[inner].rows);
        join_size(p, root, (rel, outer, inner), rows, sj, restrictlist)
    };
    let apply_at = |p: &Planner<'_>, grouped: RelId| {
        p.st[grouped].agg_info.as_ref().map(|info| info.apply_at.clone()).unwrap_or_default()
    };
    let grouped = match p.st[joinrel].grouped_rel {
        Some(grouped) => grouped,
        None => {
            let Some(mut info) = agg_info(p, root, joinrel, sides.is_none())? else {
                return Ok(());
            };
            if !info.is_useful && sides.is_none() {
                return Ok(());
            }
            info.apply_at = match sides {
                Some((_, _, of)) => apply_at(p, of),
                None => p.st[joinrel].relids.clone(),
            };
            let rows = info.rows;
            let grouped = grouped_rel(p.st, joinrel, info);
            p.st[grouped].rows = match sides {
                Some((outer, inner, _)) => size(p, grouped, (outer, inner))?,
                None => rows,
            };
            grouped
        }
    };
    let Some((outer, inner, of)) = sides.filter(|_| !is_dummy(p.st, grouped)) else {
        return Ok(());
    };
    let (new, old) = (apply_at(p, of), apply_at(p, grouped));
    if new != old {
        if !new.is_subset(&old) {
            return Ok(());
        }
        // They can be worked out lower than it was thought.
        p.st[grouped].rows = size(p, grouped, (outer, inner))?;
        if let Some(info) = &mut p.st[grouped].agg_info {
            info.apply_at = new;
        }
    }
    add_paths(p, root, (outer, inner), grouped, sj, restrictlist)
}
